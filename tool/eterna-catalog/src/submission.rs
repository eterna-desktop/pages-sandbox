//! The catalog repository's own files: `plugins/<id>.toml` (a submission) and
//! `channels/<name>.toml`, and the check of a built manifest against a submission.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::types::{Tier, valid_plugin_id, valid_rev};
use crate::timefmt;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub id: String,
    /// GitHub `owner/name`.
    pub repo: String,
    /// A full 40-character commit. Never a branch or a tag.
    pub rev: String,
    pub tier: String,
    pub channels: Vec<String>,
    /// Optional claim by the author; if present it must equal the manifest's permissions.
    #[serde(default)]
    pub permissions: Option<Vec<String>>,
    #[serde(default, rename = "reviewedAt")]
    pub reviewed_at: Option<String>,
    #[serde(default)]
    pub reviewer: Option<String>,
    /// An installable that replaces `github:<repo>/<rev>#packages.x86_64-linux.default`, for
    /// local sites and tests (a store path or `git+file://...#attr`). Never set in a real catalog.
    #[serde(default)]
    pub flake: Option<String>,
}

impl Submission {
    pub fn tier(&self) -> Result<Tier> {
        Tier::parse(&self.tier).ok_or_else(|| sub_err(&self.id, format!("unknown tier `{}`", self.tier)))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChannelFile {
    pub name: String,
    /// Flake reference of the nixpkgs the channel builds against, for example
    /// `github:NixOS/nixpkgs/<40 hex>`. Passed as `--override-input nixpkgs`.
    #[serde(default)]
    pub nixpkgs: Option<String>,
    /// The nixpkgs release channel the app index is trimmed from, for example `nixos-25.11`.
    #[serde(default, rename = "appsChannel")]
    pub apps_channel: Option<String>,
    /// Flake inputs replaced in every plugin built for this channel (`--override-input`), for
    /// example the plugin SDK: `eterna-sdk = "path:tool/eterna-catalog"`. A `path:` that is not
    /// absolute is taken from the catalog repository's root.
    #[serde(default)]
    pub inputs: std::collections::BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct CatalogRepo {
    pub submissions: Vec<Submission>,
    pub channels: Vec<ChannelFile>,
}

fn sub_err(id: &str, why: impl std::fmt::Display) -> Error {
    Error::Submission(format!("{id}: {why}"))
}

fn valid_repo(repo: &str) -> bool {
    let ok = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    matches!(repo.split_once('/'), Some((o, n)) if ok(o) && ok(n) && !n.contains('/'))
}

fn read_dir_toml(dir: &Path) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for entry in rd {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        out.push((stem, std::fs::read_to_string(&path)?));
    }
    out.sort();
    Ok(out)
}

impl CatalogRepo {
    /// Load and validate `plugins/*.toml` and `channels/*.toml` under `root`.
    pub fn load(root: &Path) -> Result<CatalogRepo> {
        let mut channels = Vec::new();
        for (stem, text) in read_dir_toml(&root.join("channels"))? {
            let c: ChannelFile = toml::from_str(&text).map_err(|e| Error::Submission(format!("channels/{stem}.toml: {e}")))?;
            if c.name != stem {
                return Err(Error::Submission(format!("channels/{stem}.toml: name `{}` must equal the file name", c.name)));
            }
            channels.push(c);
        }
        let known: BTreeSet<&str> = channels.iter().map(|c| c.name.as_str()).collect();

        let mut submissions = Vec::new();
        let mut ids = BTreeSet::new();
        for (stem, text) in read_dir_toml(&root.join("plugins"))? {
            let s: Submission = toml::from_str(&text).map_err(|e| Error::Submission(format!("plugins/{stem}.toml: {e}")))?;
            s.check(&stem, &known)?;
            if !ids.insert(s.id.clone()) {
                return Err(Error::DuplicateId(s.id));
            }
            submissions.push(s);
        }
        Ok(CatalogRepo { submissions, channels })
    }

    /// A real catalog (anything a workflow publishes) builds every plugin from its repository
    /// at its commit. `flake` is for local sites and tests only, so it is refused here.
    pub fn check_real(&self) -> Result<()> {
        for s in &self.submissions {
            if s.flake.is_some() {
                return Err(sub_err(&s.id, "`flake` is for local sites and tests only; a published catalog builds `repo` at `rev`"));
            }
        }
        Ok(())
    }

    pub fn channel(&self, name: &str) -> Option<&ChannelFile> {
        self.channels.iter().find(|c| c.name == name)
    }
}

impl Submission {
    fn check(&self, stem: &str, channels: &BTreeSet<&str>) -> Result<()> {
        if !valid_plugin_id(&self.id) {
            return Err(sub_err(&self.id, "not a valid plugin id"));
        }
        if self.id != stem {
            return Err(sub_err(&self.id, format!("file is plugins/{stem}.toml, the name must be the id")));
        }
        if !valid_repo(&self.repo) {
            return Err(sub_err(&self.id, format!("repo `{}` is not `owner/name`", self.repo)));
        }
        if !valid_rev(&self.rev) {
            return Err(sub_err(
                &self.id,
                format!("rev `{}` must be a full 40-character commit, not a branch or tag", self.rev),
            ));
        }
        let tier = self.tier()?;
        if self.channels.is_empty() {
            return Err(sub_err(&self.id, "no channels"));
        }
        for c in &self.channels {
            if !channels.contains(c.as_str()) {
                return Err(sub_err(&self.id, format!("channel `{c}` has no channels/{c}.toml")));
            }
        }
        if tier == Tier::Community {
            match (&self.reviewed_at, &self.reviewer) {
                (Some(at), Some(who)) if !who.is_empty() => {
                    timefmt::parse("reviewedAt", at)?;
                }
                _ => return Err(sub_err(&self.id, "community entries need reviewedAt and reviewer")),
            }
        }
        Ok(())
    }
}

/// What the catalog needs from a built `eterna-plugin.json`.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub api_version: u64,
    /// Sorted names of the declared permissions.
    pub permissions: Vec<String>,
    pub minimum_eterna: String,
    pub raw: Value,
}

/// `>=1.0` becomes `1.0.0`; `>=1.2.3` stays.
pub fn minimum_from_requirement(req: &str) -> Option<String> {
    let v = req.trim().strip_prefix(">=")?.trim();
    let parts: Vec<&str> = v.split('.').collect();
    if parts.is_empty() || parts.len() > 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let mut p: Vec<String> = parts.iter().map(|s| s.to_string()).collect();
    while p.len() < 3 {
        p.push("0".into());
    }
    Some(p.join("."))
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Manifest> {
        let raw: Value = serde_json::from_slice(bytes).map_err(|e| Error::Submission(format!("manifest is not JSON: {e}")))?;
        let s = |k: &str| raw.get(k).and_then(Value::as_str).map(str::to_string);
        let id = s("id").ok_or_else(|| Error::Submission("manifest has no `id`".into()))?;
        let version = s("version").ok_or_else(|| Error::Submission(format!("{id}: manifest has no `version`")))?;
        let api_version = raw
            .get("apiVersion")
            .and_then(Value::as_u64)
            .ok_or_else(|| Error::Submission(format!("{id}: manifest has no integer `apiVersion`")))?;
        let mut permissions: Vec<String> = match raw.get("permissions") {
            Some(Value::Object(o)) => o.keys().cloned().collect(),
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            None => Vec::new(),
            _ => return Err(Error::Submission(format!("{id}: manifest `permissions` must be an object"))),
        };
        permissions.sort();
        permissions.dedup();
        let minimum_eterna = raw
            .get("minimumEterna")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| raw.pointer("/requires/eterna").and_then(Value::as_str).and_then(minimum_from_requirement))
            .ok_or_else(|| Error::Submission(format!("{id}: manifest has no `requires.eterna` like \">=1.0\"")))?;
        Ok(Manifest { id, version, api_version, permissions, minimum_eterna, raw })
    }

    /// The submission and the built manifest must agree.
    pub fn check_against(&self, sub: &Submission) -> Result<()> {
        if self.id != sub.id {
            return Err(sub_err(&sub.id, format!("manifest id is `{}`", self.id)));
        }
        if self.version.is_empty() {
            return Err(sub_err(&sub.id, "manifest version is empty"));
        }
        if let Some(claimed) = &sub.permissions {
            let mut c = claimed.clone();
            c.sort();
            c.dedup();
            if c != self.permissions {
                return Err(sub_err(
                    &sub.id,
                    format!("permissions {c:?} in the submission do not match the manifest's {:?}", self.permissions),
                ));
            }
        }
        Ok(())
    }
}
