//! The plugin manifest (`eterna-plugin.json`, v3) as the builder and the dev tools check it.
//!
//! One implementation for `mkEternaPlugin` (at build time), `eterna-plugin check|link|dev` and
//! the catalog's `build`. The shell's own reader (`apps/shell/components/plugin-manifest.lua`)
//! accepts a subset of what passes here, so a manifest that passes here loads in the shell.
//! Until `eterna-plugin-api` exists (07-plugins/02), this is the validator it will replace.
//!
//! Every problem names the field and the rule; all of them are reported at once.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

/// Top-level keys a v3 manifest may carry (PLG-2, plus `service` and `minimumEterna`).
const KNOWN: &[&str] = &[
    "id", "name", "version", "apiVersion", "runtime", "author", "license", "repository", "icon", "summary",
    "description", "category", "keywords", "requires", "permissions", "app", "surfaces", "shortcuts", "handles",
    "roles", "background", "service", "minimumEterna", "settings",
];

/// The permissions a plugin may ask for (PLG-12, with the later additions of 02).
pub const PERMISSIONS: &[&str] =
    &["network", "files", "agent", "clipboard", "notifications", "tray", "location", "workspace", "desktop"];

/// The surfaces the shell knows (PLG-2).
const SURFACES: &[&str] = &["companion", "island", "launcher", "dashboard", "settings", "tray"];

/// The API versions this release of the shell and store can run.
pub const SUPPORTED_API: &[u64] = &[3];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub field: String,
    pub rule: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.rule)
    }
}

/// What the tools need from a manifest that passed.
#[derive(Debug, Clone)]
pub struct Checked {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: u64,
    /// The service executable, relative to the plugin directory.
    pub service: Option<String>,
    /// Permission name to the sentence saying what it is for.
    pub permissions: BTreeMap<String, String>,
    pub raw: Value,
}

/// `^[a-z0-9-]+\.[a-z0-9.-]+$`, no trailing dot, no `..` (the shell's rule).
pub fn valid_id(id: &str) -> bool {
    let Some((head, tail)) = id.split_once('.') else { return false };
    let lower = |s: &str, dot: bool| !s.is_empty() && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || (dot && c == b'.'));
    lower(head, false) && lower(tail, true) && !id.ends_with('.') && !id.contains("..") && id.len() <= 128
}

/// `<major>.<minor>.<patch>` with an optional `-pre` or `+build` suffix.
pub fn valid_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
}

/// A relative path inside the plugin: no leading `/`, no `.` or `..` parts, no empty parts.
pub fn valid_inner_path(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('/') && !p.ends_with('/') && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

fn blank(v: Option<&Value>) -> bool {
    !matches!(v, Some(Value::String(s)) if !s.trim().is_empty())
}

/// Check the manifest bytes. With `dir`, also check that every file it names exists there
/// (and that the service is executable).
pub fn check(bytes: &[u8], dir: Option<&Path>) -> Result<Checked, Vec<Problem>> {
    let mut p: Vec<Problem> = Vec::new();
    let mut bad = |field: &str, rule: &str| p.push(Problem { field: field.into(), rule: rule.into() });
    let raw: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(e) => return Err(vec![Problem { field: "(file)".into(), rule: format!("not valid JSON: {e}") }]),
    };
    let Some(obj) = raw.as_object() else {
        return Err(vec![Problem { field: "(file)".into(), rule: "must be a JSON object".into() }]);
    };
    for k in obj.keys() {
        if !KNOWN.contains(&k.as_str()) {
            bad(k, "unknown field");
        }
    }
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    if !valid_id(&id) {
        bad("id", "must be lower-case and dotted, like `author.plugin`");
    }
    if blank(obj.get("name")) {
        bad("name", "missing");
    }
    let version = obj.get("version").and_then(Value::as_str).unwrap_or("").to_string();
    if !valid_version(&version) {
        bad("version", "must be <major>.<minor>.<patch>");
    }
    let api_version = obj.get("apiVersion").and_then(Value::as_u64).unwrap_or(0);
    if !SUPPORTED_API.contains(&api_version) {
        bad("apiVersion", "must be 3");
    }
    match obj.get("runtime") {
        None => {}
        Some(Value::String(r)) if r == "qml" || r == "rust" => {}
        Some(_) => bad("runtime", "must be \"qml\" or \"rust\""),
    }
    match obj.get("requires").and_then(|r| r.get("eterna")).and_then(Value::as_str) {
        Some(req) if crate::submission::minimum_from_requirement(req).is_some() => {}
        Some(_) => bad("requires.eterna", "must look like \">=1.0\""),
        None => {
            if obj.get("minimumEterna").and_then(Value::as_str).is_none() {
                bad("requires.eterna", "missing; say which Eterna it needs, like \">=0.1\"");
            }
        }
    }
    let mut permissions = BTreeMap::new();
    match obj.get("permissions") {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                if !PERMISSIONS.contains(&k.as_str()) {
                    bad(&format!("permissions.{k}"), "unknown permission");
                } else if blank(Some(v)) {
                    bad(&format!("permissions.{k}"), "needs a sentence saying what it is for");
                } else {
                    permissions.insert(k.clone(), v.as_str().unwrap_or("").to_string());
                }
            }
        }
        Some(_) => bad("permissions", "must be an object of permission to sentence"),
    }
    let mut files: Vec<(String, String, bool)> = Vec::new();
    let service = match obj.get("service") {
        None => None,
        Some(s) => match s.get("command").and_then(Value::as_str) {
            Some(c) if valid_inner_path(c) => {
                files.push(("service.command".into(), c.to_string(), true));
                Some(c.to_string())
            }
            _ => {
                bad("service.command", "must be a path inside the plugin");
                None
            }
        },
    };
    match obj.get("surfaces") {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                if !SURFACES.contains(&k.as_str()) {
                    bad(&format!("surfaces.{k}"), "unknown surface");
                }
                if k == "tray" && !permissions.contains_key("tray") {
                    bad("surfaces.tray", "needs the `tray` permission");
                }
                if k == "companion" && !v.is_null() && v != &Value::Bool(false) {
                    if blank(v.get("label")) {
                        bad("surfaces.companion.label", "missing");
                    }
                    match v.get("entry").and_then(Value::as_str) {
                        Some(e) if valid_inner_path(e) => files.push(("surfaces.companion.entry".into(), e.to_string(), false)),
                        _ => bad("surfaces.companion.entry", "must be a path inside the plugin"),
                    }
                    if v.get("position").is_some_and(|x| !x.is_number()) {
                        bad("surfaces.companion.position", "must be a number");
                    }
                }
            }
        }
        Some(_) => bad("surfaces", "must be an object"),
    }
    if let Some(dir) = dir {
        for (field, rel, exec) in &files {
            let path = dir.join(rel);
            match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => {
                    use std::os::unix::fs::PermissionsExt;
                    if *exec && m.permissions().mode() & 0o111 == 0 {
                        bad(field, &format!("`{rel}` is not executable"));
                    }
                }
                _ => bad(field, &format!("`{rel}` does not exist in the plugin")),
            }
        }
    }
    if !p.is_empty() {
        return Err(p);
    }
    let name = obj.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(Checked { id, name, version, api_version, service, permissions, raw })
}

/// Read `<dir>/eterna-plugin.json` and check it with the files in `dir`.
pub fn check_dir(dir: &Path) -> Result<Checked, Vec<Problem>> {
    match std::fs::read(dir.join("eterna-plugin.json")) {
        Ok(bytes) => check(&bytes, Some(dir)),
        Err(e) => Err(vec![Problem { field: "eterna-plugin.json".into(), rule: format!("cannot read: {e}") }]),
    }
}

/// Order two `<major>.<minor>.<patch>[-pre]` versions. A pre-release sorts before its release.
/// Unparseable parts compare as text, so the order is always total.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn split(v: &str) -> (Vec<u64>, Option<&str>) {
        let v = v.split('+').next().unwrap_or(v);
        let (core, pre) = match v.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (v, None),
        };
        (core.split('.').map(|x| x.parse().unwrap_or(0)).collect(), pre)
    }
    let (ca, pa) = split(a);
    let (cb, pb) = split(b);
    let n = ca.len().max(cb.len());
    for i in 0..n {
        let (x, y) = (ca.get(i).copied().unwrap_or(0), cb.get(i).copied().unwrap_or(0));
        if x != y {
            return x.cmp(&y);
        }
    }
    match (pa, pb) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{ "id": "eterna.hello", "name": "Hello", "version": "0.1.0", "apiVersion": 3,
        "requires": { "eterna": ">=0.1" }, "permissions": { "network": "Fetches the weather" },
        "surfaces": { "companion": { "label": "Hello", "entry": "ui/Companion.qml" } } }"#;

    #[test]
    fn good_manifest_passes() {
        let c = check(GOOD.as_bytes(), None).unwrap();
        assert_eq!(c.id, "eterna.hello");
        assert_eq!(c.permissions.get("network").map(String::as_str), Some("Fetches the weather"));
    }

    #[test]
    fn errors_name_the_field() {
        let bad = r#"{ "id": "Hello", "name": " ", "version": "1", "apiVersion": 2, "extra": 1,
            "permissions": { "network": "", "root": "x" }, "surfaces": { "tray": {}, "companion": { "entry": "../x" } },
            "service": { "command": "/bin/sh" } }"#;
        let p = check(bad.as_bytes(), None).unwrap_err();
        let fields: Vec<&str> = p.iter().map(|x| x.field.as_str()).collect();
        for f in ["extra", "id", "name", "version", "apiVersion", "requires.eterna", "permissions.network", "permissions.root",
            "service.command", "surfaces.tray", "surfaces.companion.label", "surfaces.companion.entry"] {
            assert!(fields.contains(&f), "{f} not reported in {p:?}");
        }
    }

    #[test]
    fn files_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let p = check(GOOD.as_bytes(), Some(dir.path())).unwrap_err();
        assert_eq!(p[0].field, "surfaces.companion.entry");
    }

    #[test]
    fn versions_order() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("0.2.0", "0.10.0"), Less);
        assert_eq!(compare_versions("1.0.0", "1.0.0-rc1"), Greater);
        assert_eq!(compare_versions("1.2.3", "1.2.3"), Equal);
    }
}
