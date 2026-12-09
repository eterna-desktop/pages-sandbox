//! The store client: fetch the signed catalog, keep a verified cache, install from it.
//!
//! This is the logic `eternad`'s store service and plugin installer call (07-plugins/08 and
//! 06). The daemon is not in the tree yet, so `eterna-store` (the binary next to this module)
//! drives it directly and the VM tests exercise it end to end. Verification is not here: it is
//! `verify::verify_catalog`, the same function the publisher's `verify` uses.
//!
//! Rules (docs/plugins/hosting.md section 8): the signature is checked over the exact bytes
//! that were downloaded, before anything is parsed; a refused download never replaces the
//! cache; an expired catalog may be shown but never installed from; the installer adds no trust
//! of its own, so Nix's configured substituters and keys decide whether a path can be fetched.

use std::path::{Path, PathBuf};
use std::process::Command;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::keys::KeyList;
use crate::timefmt;
use crate::types::{AppEntry, AppsIndex, Catalog, CatalogEntry};
use crate::verify::{self, Cached, Options};

/// `/etc/eterna/store.json`, written by `modules/system/store.nix`.
#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    pub format: u64,
    pub profile: String,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(rename = "fallbackUrl", default)]
    pub fallback_url: Option<String>,
    pub channel: String,
    #[serde(rename = "catalogKeys")]
    pub catalog_keys: KeyList,
}

impl Settings {
    pub fn parse(bytes: &[u8]) -> Result<Settings> {
        let s: Settings = serde_json::from_slice(bytes).map_err(|e| Error::Parse(format!("store settings: {e}")))?;
        if s.format != 1 {
            return Err(Error::UnsupportedFormat(s.format));
        }
        s.catalog_keys.validate()?;
        if s.catalog_keys.keys.is_empty() {
            return Err(Error::BadKey("the store settings hold no catalog keys, nothing can be verified".into()));
        }
        if s.channel.is_empty() || s.channel.contains('/') || s.channel.contains("..") {
            return Err(Error::field("channel", "must be a plain name"));
        }
        Ok(s)
    }

    pub fn read(path: &Path) -> Result<Settings> {
        Settings::parse(&std::fs::read(path)?)
    }

    fn bases(&self) -> Vec<&str> {
        let mut v = vec![self.base_url.trim_end_matches('/')];
        if let Some(f) = &self.fallback_url {
            v.push(f.trim_end_matches('/'));
        }
        v
    }
}

/// How bytes are fetched. The reference implementation shells out to `curl`; tests use a map.
pub trait Fetch {
    fn get(&self, url: &str) -> Result<Vec<u8>>;
}

pub struct CurlFetch;

impl Fetch for CurlFetch {
    fn get(&self, url: &str) -> Result<Vec<u8>> {
        let out = Command::new("curl")
            .args(["--fail", "--silent", "--show-error", "--location", "--max-time", "60", "--"])
            .arg(url)
            .output()
            .map_err(|e| Error::Network(format!("curl: {e}")))?;
        if !out.status.success() {
            return Err(Error::Network(format!("{url}: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(out.stdout)
    }
}

/// What the last refresh attempt did (`store.status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    NeverRefreshed,
    Ok { sequence: u64, source: String, at: String },
    Failed { error: String, at: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refreshed {
    pub sequence: u64,
    pub source: String,
    pub changed: bool,
}

pub struct Store<F: Fetch> {
    pub settings: Settings,
    pub cache_dir: PathBuf,
    pub fetch: F,
}

impl<F: Fetch> Store<F> {
    pub fn new(settings: Settings, cache_dir: PathBuf, fetch: F) -> Self {
        Store { settings, cache_dir, fetch }
    }

    fn catalog_path(&self) -> PathBuf {
        self.cache_dir.join("catalog").join(format!("{}.json", self.settings.channel))
    }

    fn sig_path(&self) -> PathBuf {
        let mut p = self.catalog_path().into_os_string();
        p.push(".sig");
        PathBuf::from(p)
    }

    fn status_path(&self) -> PathBuf {
        self.cache_dir.join("status")
    }

    /// The cached catalog's bytes and sequence, when it still verifies against the key list.
    /// A cache that no longer verifies is treated as absent, never trusted.
    fn cached(&self) -> Option<(Vec<u8>, u64)> {
        let bytes = std::fs::read(self.catalog_path()).ok()?;
        let sig = std::fs::read(self.sig_path()).ok()?;
        let v = verify::verify_catalog(&bytes, &sig, &self.settings.catalog_keys, None, Options { now: 0, allow_expired: true }).ok()?;
        Some((bytes, v.value.sequence))
    }

    fn note(&self, line: String) {
        let _ = std::fs::create_dir_all(&self.cache_dir);
        let _ = std::fs::write(self.status_path(), line);
    }

    pub fn status(&self) -> Status {
        let Ok(text) = std::fs::read_to_string(self.status_path()) else {
            return Status::NeverRefreshed;
        };
        let mut f = text.trim_end().splitn(4, '\t');
        match (f.next(), f.next(), f.next(), f.next()) {
            (Some("ok"), Some(at), Some(seq), Some(src)) => match seq.parse() {
                Ok(sequence) => Status::Ok { sequence, source: src.to_string(), at: at.to_string() },
                Err(_) => Status::NeverRefreshed,
            },
            (Some("failed"), Some(at), Some(err), _) => Status::Failed { error: err.to_string(), at: at.to_string() },
            _ => Status::NeverRefreshed,
        }
    }

    /// Fetch, verify, and only then replace the cache. The previous cache survives any failure.
    pub fn refresh(&self, now: i64) -> Result<Refreshed> {
        let result = self.refresh_inner(now);
        let at = timefmt::format(now);
        match &result {
            Ok(r) => self.note(format!("ok\t{at}\t{}\t{}", r.sequence, r.source)),
            Err(e) => self.note(format!("failed\t{at}\t{}", e.to_string().replace(['\t', '\n'], " "))),
        }
        result
    }

    fn refresh_inner(&self, now: i64) -> Result<Refreshed> {
        let cached = self.cached();
        let ch = &self.settings.channel;
        let mut last_net: Option<Error> = None;
        for base in self.settings.bases() {
            let fetched = self
                .fetch
                .get(&format!("{base}/catalog/{ch}.json"))
                .and_then(|b| self.fetch.get(&format!("{base}/catalog/{ch}.json.sig")).map(|s| (b, s)));
            let (bytes, sig) = match fetched {
                Ok(x) => x,
                // A mirror that cannot be reached is tried past; a mirror that answers with a
                // bad file is not (below): that is an attack or a broken publish, not an outage.
                Err(e) => {
                    last_net = Some(e);
                    continue;
                }
            };
            let c = cached.as_ref().map(|(b, s)| Cached { sequence: *s, bytes: b });
            let v = verify::verify_catalog(&bytes, &sig, &self.settings.catalog_keys, c, Options::at(now))?;
            let changed = cached.as_ref().map(|(b, _)| b != &bytes).unwrap_or(true);
            if changed {
                let dir = self.cache_dir.join("catalog");
                std::fs::create_dir_all(&dir)?;
                // The signature first and the catalog last: a reader sees the old pair or the new
                // pair, and an old catalog next to a new signature fails verification and is ignored.
                let (cp, sp) = (self.catalog_path(), self.sig_path());
                let (ct, st) = (with_ext(&cp, "new"), with_ext(&sp, "new"));
                std::fs::write(&ct, &bytes)?;
                std::fs::write(&st, &sig)?;
                std::fs::rename(&ct, &cp)?;
                std::fs::rename(&st, &sp)?;
            }
            return Ok(Refreshed { sequence: v.value.sequence, source: base.to_string(), changed });
        }
        Err(last_net.unwrap_or_else(|| Error::Network("no base URL configured".into())))
    }

    /// The cached catalog and whether it has expired (shown stale, never installed from).
    pub fn catalog(&self, now: i64) -> Result<(Catalog, bool)> {
        let bytes = std::fs::read(self.catalog_path()).map_err(|_| Error::Network("no catalog cached: refresh first".into()))?;
        let sig = std::fs::read(self.sig_path()).map_err(|_| Error::Network("no catalog signature cached".into()))?;
        let v = verify::verify_catalog(&bytes, &sig, &self.settings.catalog_keys, None, Options { now, allow_expired: true })?;
        let stale = v.value.is_expired(now)?;
        Ok((v.value, stale))
    }

    /// The entry an install would use. Refuses an expired catalog.
    pub fn resolve(&self, id: &str, now: i64) -> Result<CatalogEntry> {
        let (cat, stale) = self.catalog(now)?;
        if stale {
            return Err(Error::Expired { expires: cat.expires });
        }
        cat.plugins.into_iter().find(|e| e.id == id).ok_or_else(|| Error::Submission(format!("`{id}` is not in the catalog")))
    }
}

fn with_ext(p: &Path, ext: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}


// ------------------------------------------------------------------------------------------
// The app index (hosting.md section 7): fetched next to the catalog, verified over the
// compressed bytes before anything is decompressed, cached only after it verified.

/// The largest decompressed index the client accepts.
pub const APPS_MAX_BYTES: usize = 512 * 1024 * 1024;

impl<F: Fetch> Store<F> {
    fn apps_path(&self) -> PathBuf {
        self.cache_dir.join("apps").join("index.json.zst")
    }

    /// The cached index's compressed bytes and sequence, when it still verifies.
    fn cached_apps(&self) -> Option<(Vec<u8>, u64)> {
        let bytes = std::fs::read(self.apps_path()).ok()?;
        let sig = std::fs::read(with_ext(&self.apps_path(), "sig")).ok()?;
        let v = verify::verify_apps_index(&bytes, &sig, &self.settings.catalog_keys, None, APPS_MAX_BYTES).ok()?;
        Some((bytes, v.value.sequence))
    }

    /// Fetch and verify the app index. `Ok(None)`: the site publishes none.
    pub fn refresh_apps(&self) -> Result<Option<Refreshed>> {
        let cached = self.cached_apps();
        let mut last_net: Option<Error> = None;
        for base in self.settings.bases() {
            let fetched = self
                .fetch
                .get(&format!("{base}/apps/index.json.zst"))
                .and_then(|b| self.fetch.get(&format!("{base}/apps/index.json.zst.sig")).map(|s| (b, s)));
            let (bytes, sig) = match fetched {
                Ok(x) => x,
                Err(e) => {
                    last_net = Some(e);
                    continue;
                }
            };
            let c = cached.as_ref().map(|(b, s)| Cached { sequence: *s, bytes: b });
            let v = verify::verify_apps_index(&bytes, &sig, &self.settings.catalog_keys, c, APPS_MAX_BYTES)?;
            let changed = cached.as_ref().map(|(b, _)| b != &bytes).unwrap_or(true);
            if changed {
                let p = self.apps_path();
                std::fs::create_dir_all(p.parent().expect("has a parent"))?;
                let sp = with_ext(&p, "sig");
                std::fs::write(with_ext(&p, "new"), &bytes)?;
                std::fs::write(with_ext(&sp, "new"), &sig)?;
                std::fs::rename(with_ext(&p, "new"), &p)?;
                std::fs::rename(with_ext(&sp, "new"), &sp)?;
            }
            return Ok(Some(Refreshed { sequence: v.value.sequence, source: base.to_string(), changed }));
        }
        match last_net {
            // No index on the site is not an error of the catalog; the Apps page says so.
            Some(_) if cached.is_none() => Ok(None),
            Some(e) => Err(e),
            None => Err(Error::Network("no base URL configured".into())),
        }
    }

    /// The cached, verified index (decompressed and parsed), if any.
    pub fn apps_index(&self) -> Result<Option<AppsIndex>> {
        let Ok(bytes) = std::fs::read(self.apps_path()) else { return Ok(None) };
        let sig = std::fs::read(with_ext(&self.apps_path(), "sig")).map_err(|_| Error::Network("no app index signature cached".into()))?;
        Ok(Some(verify::verify_apps_index(&bytes, &sig, &self.settings.catalog_keys, None, APPS_MAX_BYTES)?.value))
    }

    /// Seconds since the last successful refresh, from the status file.
    pub fn age_seconds(&self, now: i64) -> Option<i64> {
        match self.status() {
            Status::Ok { at, .. } => timefmt::parse("at", &at).ok().map(|t| (now - t).max(0)),
            _ => None,
        }
    }
}

/// Case-insensitive search over attr, name and description; best matches first.
pub fn search_apps<'a>(index: &'a AppsIndex, query: &str, limit: usize) -> Vec<&'a AppEntry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, &AppEntry)> = index
        .apps
        .iter()
        .filter_map(|a| {
            let attr = a.attr.to_lowercase();
            let name = a.name.to_lowercase();
            let rank = if attr == q || name == q {
                0
            } else if attr.starts_with(&q) || name.starts_with(&q) {
                1
            } else if attr.contains(&q) || name.contains(&q) {
                2
            } else if a.description.to_lowercase().contains(&q) {
                3
            } else {
                return None;
            };
            Some((rank, a))
        })
        .collect();
    hits.sort_by(|x, y| x.0.cmp(&y.0).then(x.1.attr.len().cmp(&y.1.attr.len())).then(x.1.attr.cmp(&y.1.attr)));
    hits.into_iter().take(limit).map(|(_, a)| a).collect()
}

// ------------------------------------------------------------------------------------------
// The installer (06-packaging). Plugins go into one Nix profile; every change is a profile
// generation. Nothing here adds a substituter or a key: nix-daemon decides what it trusts.

/// What an install reports while it runs (`plugins.progress`).
#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

/// The `nix profile install` command line, as an argument list. It carries no `--option`, no
/// substituter or key of its own, no `--no-check-sigs` and no flake config: what Nix will
/// trust is what the system configured. `--max-jobs 0` means nothing is ever built.
/// `--log-format internal-json` only changes how Nix reports progress.
pub fn install_command(profile: &Path, store_path: &str) -> Vec<String> {
    ["nix", "profile", "install", "--profile"]
        .iter()
        .map(|s| s.to_string())
        .chain([
            profile.display().to_string(),
            "--max-jobs".into(),
            "0".into(),
            "--log-format".into(),
            "internal-json".into(),
            store_path.to_string(),
        ])
        .collect()
}

fn run(args: &[String]) -> Result<std::process::Output> {
    Command::new(&args[0]).args(&args[1..]).output().map_err(|e| Error::Command(format!("{}: {e}", args[0])))
}

fn last_lines(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let v: Vec<&str> = s.lines().rev().take(8).collect();
    v.into_iter().rev().collect::<Vec<_>>().join("\n")
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Run a Nix command with `--log-format internal-json`, reporting copied bytes as they move.
/// Returns whether it succeeded and the last messages Nix printed (for a refusal's reason).
fn run_logged(args: &[String], env: &[(&str, &str)], on_bytes: &mut dyn FnMut(u64, u64)) -> Result<(bool, String)> {
    use std::io::BufRead;
    let mut child = Command::new(&args[0])
        .args(&args[1..])
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| Error::Command(format!("{}: {e}", args[0])))?;
    let stderr = child.stderr.take().expect("piped");
    let mut kinds: std::collections::HashMap<u64, u64> = Default::default();
    let mut copied: std::collections::HashMap<u64, (u64, u64)> = Default::default();
    let mut messages: std::collections::VecDeque<String> = Default::default();
    for line in std::io::BufReader::new(stderr).lines() {
        let line = line?;
        let text = match line.strip_prefix("@nix ") {
            Some(json) => {
                let Ok(v) = serde_json::from_str::<Value>(json) else { continue };
                let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
                match v.get("action").and_then(Value::as_str) {
                    Some("start") => {
                        kinds.insert(id, v.get("type").and_then(Value::as_u64).unwrap_or(0));
                        continue;
                    }
                    // 105 is a progress result; 100 is copying one store path (bytes).
                    Some("result") if v.get("type").and_then(Value::as_u64) == Some(105) && kinds.get(&id) == Some(&100) => {
                        let f = v.get("fields").and_then(Value::as_array);
                        let n = |i: usize| f.and_then(|f| f.get(i)).and_then(Value::as_u64).unwrap_or(0);
                        copied.insert(id, (n(0), n(1)));
                        let (done, total) = copied.values().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
                        on_bytes(done, total);
                        continue;
                    }
                    Some("msg") => v.get("msg").and_then(Value::as_str).unwrap_or("").to_string(),
                    _ => continue,
                }
            }
            None => line,
        };
        let text = strip_ansi(&text);
        if !text.trim().is_empty() {
            if messages.len() == 8 {
                messages.pop_front();
            }
            messages.push_back(text);
        }
    }
    let status = child.wait()?;
    Ok((status.success(), messages.into_iter().collect::<Vec<_>>().join("\n")))
}

/// The profile's current generation number, from the `<profile>-<n>-link` symlink Nix keeps.
pub fn generation(profile: &Path) -> Option<u64> {
    let target = std::fs::read_link(profile).ok()?;
    let name = target.file_name()?.to_str()?;
    name.strip_prefix(profile.file_name()?.to_str()?)?.strip_prefix('-')?.strip_suffix("-link")?.parse().ok()
}

fn state_path(profile: &Path) -> PathBuf {
    with_ext(profile, "eterna-prev")
}

fn history_path(profile: &Path) -> PathBuf {
    with_ext(profile, "eterna-history.json")
}

/// One version of a plugin that was installed before the current one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Previous {
    pub version: String,
    #[serde(rename = "storePath")]
    pub store_path: String,
    #[serde(rename = "narHash")]
    pub nar_hash: String,
}

/// Per plugin, the versions it was updated from, oldest first (at most three are kept).
pub fn history(profile: &Path) -> BTreeMap<String, Vec<Previous>> {
    std::fs::read(history_path(profile)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_history(profile: &Path, h: &BTreeMap<String, Vec<Previous>>) -> Result<()> {
    let p = history_path(profile);
    let mut bytes = serde_json::to_vec_pretty(h).expect("history serialises");
    bytes.push(b'\n');
    std::fs::write(with_ext(&p, "new"), bytes)?;
    std::fs::rename(with_ext(&p, "new"), &p)?;
    Ok(())
}

/// The file the shell watches to know the installed plugins changed. The first word says
/// why: `installed` (re-read the plugin list) or `dev` (a linked plugin's files changed:
/// reload the shell so its QML is read again).
pub fn changed_stamp() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("eterna/plugins.changed")
}

pub fn touch_stamp(why: &str) {
    let p = changed_stamp();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let _ = std::fs::write(p, format!("{why} {now}\n"));
}

/// `$VAR`, or `$HOME/<fallback>`.
pub fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback),
    }
}

/// The default plugin profile: `$XDG_STATE_HOME/eterna/eterna-plugins`.
pub fn default_profile() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("eterna/eterna-plugins")
}

/// The default app profile (nixpkgs apps): `$XDG_STATE_HOME/eterna/eterna-apps`.
pub fn default_apps_profile() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("eterna/eterna-apps")
}

/// Where `eterna-plugin link` puts working directories: `$XDG_DATA_HOME/eterna/plugins`.
pub fn dev_links_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("eterna/plugins")
}

/// One plugin in the profile, read from its own manifest.
#[derive(Debug, Clone, Serialize)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The plugin's directory, resolved into the store (it changes on every update).
    pub dir: String,
    #[serde(rename = "storePath")]
    pub store_path: String,
    /// Versions a rollback can return to, newest first.
    pub previous: Vec<String>,
}

fn store_root(p: &Path) -> Option<String> {
    let s = p.to_str()?;
    let rest = s.strip_prefix("/nix/store/")?;
    Some(format!("/nix/store/{}", rest.split('/').next()?))
}

/// The plugins in `profile`, from `<profile>/share/eterna/plugins/<id>/eterna-plugin.json`.
pub fn installed(profile: &Path) -> Vec<Installed> {
    let hist = history(profile);
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(profile.join("share/eterna/plugins")) else { return out };
    for entry in rd.flatten() {
        let Ok(dir) = std::fs::canonicalize(entry.path()) else { continue };
        let Ok(bytes) = std::fs::read(dir.join("eterna-plugin.json")) else { continue };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { continue };
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let id = s("id");
        if id.is_empty() {
            continue;
        }
        let previous = hist.get(&id).map(|h| h.iter().rev().map(|p| p.version.clone()).collect()).unwrap_or_default();
        out.push(Installed {
            name: s("name"),
            version: s("version"),
            store_path: store_root(&dir).unwrap_or_default(),
            dir: dir.display().to_string(),
            id,
            previous,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The profile element that holds plugin `id`, found by the builder's store-path naming
/// (`<hash>-eterna-plugin-<id>-<version>`), with the store paths it holds.
pub fn installed_element(profile: &Path, id: &str) -> Result<Option<(String, Vec<String>)>> {
    if !profile.exists() {
        return Ok(None);
    }
    let args: Vec<String> =
        ["nix", "profile", "list", "--json", "--profile"].iter().map(|s| s.to_string()).chain([profile.display().to_string()]).collect();
    let out = run(&args)?;
    if !out.status.success() {
        return Err(Error::Command(format!("nix profile list failed:\n{}", last_lines(&out.stderr))));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| Error::Parse(format!("nix profile list: {e}")))?;
    let marker = format!("-eterna-plugin-{id}-");
    let Some(elements) = v.get("elements").and_then(|e| e.as_object()) else {
        return Ok(None);
    };
    for (name, el) in elements {
        let paths: Vec<String> =
            el.get("storePaths").and_then(|p| p.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if paths.iter().any(|p| p.contains(&marker)) {
            return Ok(Some((name.clone(), paths)));
        }
    }
    Ok(None)
}

fn remove_element(profile: &Path, name: &str) -> Result<()> {
    let args: Vec<String> = ["nix", "profile", "remove", "--profile"].iter().map(|s| s.to_string()).chain([profile.display().to_string(), name.to_string()]).collect();
    let out = run(&args)?;
    if out.status.success() { Ok(()) } else { Err(Error::Command(format!("nix profile remove failed:\n{}", last_lines(&out.stderr)))) }
}

/// The running Eterna release, from `/etc/eterna/release.json` (`version`), if the system has one.
pub fn running_eterna(path: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    v.get("version").and_then(Value::as_str).map(str::to_string)
}

/// Why this system cannot run `entry`, if it cannot. Without a release file (a development
/// system) only the API version is checked.
pub fn incompatible(entry: &CatalogEntry, running: Option<&str>) -> Option<String> {
    if !crate::manifest::SUPPORTED_API.contains(&entry.api_version) {
        return Some(format!("Needs plugin API {}, this system runs {:?}", entry.api_version, crate::manifest::SUPPORTED_API));
    }
    if let Some(r) = running {
        if crate::manifest::compare_versions(r, &entry.minimum_eterna) == std::cmp::Ordering::Less {
            return Some(format!("Needs Eterna {} or later", entry.minimum_eterna));
        }
    }
    None
}

/// Install `entry` into `profile` (an update when another version of the same plugin is there),
/// then check the installed path against the catalog entry. A mismatch, or a failed install,
/// puts the profile back as it was. The replaced version is remembered for `rollback_plugin`.
pub fn install(entry: &CatalogEntry, profile: &Path) -> Result<()> {
    install_with(entry, profile, &mut |_| {})
}

pub fn install_with(entry: &CatalogEntry, profile: &Path, progress: &mut dyn FnMut(Progress)) -> Result<()> {
    let target = Previous { version: entry.version.clone(), store_path: entry.store_path.clone(), nar_hash: entry.nar_hash.clone() };
    put(&entry.id, &target, profile, true, progress)
}

/// Put `target` in the profile in place of whatever version of `id` is there.
fn put(id: &str, target: &Previous, profile: &Path, remember: bool, progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if let Some(parent) = profile.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let before = generation(profile);
    let old = installed_element(profile, id)?;
    if let Some((_, paths)) = &old {
        if paths.iter().any(|p| p == &target.store_path) {
            return Ok(()); // already there
        }
    }
    // What is being replaced, read before it leaves the profile.
    let replaced = installed(profile).into_iter().find(|i| i.id == id);
    let replaced_hash = replaced.as_ref().and_then(|r| installed_nar_hash(&r.store_path).ok());
    if let Some(n) = before {
        std::fs::write(state_path(profile), format!("{n}\n"))?;
    }
    if let Some((name, _)) = &old {
        remove_element(profile, name)?;
    }
    let restore = |profile: &Path| {
        let _ = match before {
            Some(n) => rollback_to(profile, n),
            None => installed_element(profile, id).ok().flatten().map(|(n, _)| remove_element(profile, &n)).unwrap_or(Ok(())),
        };
    };
    progress(Progress { status: "downloading", bytes: None, total: None });
    let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let (ok, messages) = run_logged(&install_command(profile, &target.store_path), &[], &mut |done, total| {
        if last.elapsed().as_millis() >= 150 || done == total {
            last = std::time::Instant::now();
            progress(Progress { status: "downloading", bytes: Some(done), total: Some(total) });
        }
    })?;
    if !ok {
        restore(profile);
        let why = if messages.contains("is not available") || messages.contains("don't know how to build") || messages.contains("--max-jobs") {
            format!("This plugin isn't available for your system yet (the cache does not have it).\n{messages}")
        } else {
            messages
        };
        return Err(Error::Command(format!("nix profile install refused `{id}`:\n{why}")));
    }
    progress(Progress { status: "installing", bytes: None, total: None });
    match installed_nar_hash(&target.store_path) {
        Ok(h) if h == target.nar_hash => {}
        other => {
            restore(profile);
            return Err(Error::Mismatch(match other {
                Ok(h) => format!("{id}: installed narHash {h} is not the catalog's {}; rolled back", target.nar_hash),
                Err(e) => format!("{id}: could not check the installed path ({e}); rolled back"),
            }));
        }
    }
    if remember {
        if let (Some(r), Some(h)) = (replaced, replaced_hash) {
            let mut hist = history(profile);
            let list = hist.entry(id.to_string()).or_default();
            list.retain(|p| p.store_path != r.store_path && p.store_path != target.store_path);
            list.push(Previous { version: r.version, store_path: r.store_path, nar_hash: h });
            let excess = list.len().saturating_sub(3);
            list.drain(..excess);
            write_history(profile, &hist)?;
        }
    }
    touch_stamp("installed");
    Ok(())
}

/// Put plugin `id` back to the version it was updated from. The old store path is still in
/// the store while an older profile generation holds it; otherwise Nix substitutes it, never
/// builds it, and its `narHash` is checked against what was recorded when it was installed.
pub fn rollback_plugin(id: &str, profile: &Path, progress: &mut dyn FnMut(Progress)) -> Result<Previous> {
    let mut hist = history(profile);
    let prev = hist
        .get(id)
        .and_then(|l| l.last().cloned())
        .ok_or_else(|| Error::Submission(format!("`{id}` has no earlier version to go back to")))?;
    put(id, &prev, profile, false, progress)?;
    if let Some(l) = hist.get_mut(id) {
        l.pop();
        if l.is_empty() {
            hist.remove(id);
        }
    }
    write_history(profile, &hist)?;
    Ok(prev)
}

/// Remove plugin `id` from the profile. Core plugins are not in this profile and cannot be.
pub fn uninstall(id: &str, profile: &Path) -> Result<()> {
    let Some((name, _)) = installed_element(profile, id)? else {
        return Err(Error::Submission(format!("`{id}` is not installed")));
    };
    remove_element(profile, &name)?;
    let mut hist = history(profile);
    if hist.remove(id).is_some() {
        write_history(profile, &hist)?;
    }
    touch_stamp("installed");
    Ok(())
}

fn rollback_to(profile: &Path, generation: u64) -> Result<()> {
    let args: Vec<String> = ["nix", "profile", "rollback", "--profile"]
        .iter()
        .map(|s| s.to_string())
        .chain([profile.display().to_string(), "--to".into(), generation.to_string()])
        .collect();
    let out = run(&args)?;
    if out.status.success() { Ok(()) } else { Err(Error::Command(format!("nix profile rollback failed:\n{}", last_lines(&out.stderr)))) }
}

/// Go back to the generation that was current before the last install or update.
pub fn rollback(profile: &Path) -> Result<()> {
    let prev = std::fs::read_to_string(state_path(profile)).ok().and_then(|t| t.trim().parse::<u64>().ok());
    let r = match prev {
        Some(n) => rollback_to(profile, n),
        None => {
            let args: Vec<String> =
                ["nix", "profile", "rollback", "--profile"].iter().map(|s| s.to_string()).chain([profile.display().to_string()]).collect();
            let out = run(&args)?;
            if out.status.success() { Ok(()) } else { Err(Error::Command(format!("nix profile rollback failed:\n{}", last_lines(&out.stderr)))) }
        }
    };
    if r.is_ok() {
        touch_stamp("installed");
    }
    r
}

/// The `narHash` Nix has recorded for a store path, as `sha256-<base64>`.
pub fn installed_nar_hash(store_path: &str) -> Result<String> {
    let args: Vec<String> =
        ["nix", "path-info", "--json", "--json-format", "1", store_path].iter().map(|s| s.to_string()).collect();
    let out = run(&args)?;
    if !out.status.success() {
        return Err(Error::Command(format!("nix path-info failed:\n{}", last_lines(&out.stderr))));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| Error::Parse(format!("nix path-info: {e}")))?;
    v.get(store_path)
        .and_then(|i| i.get("narHash"))
        .and_then(|h| h.as_str())
        .map(str::to_string)
        .ok_or_else(|| Error::Parse(format!("nix path-info has no narHash for {store_path}")))
}

// ------------------------------------------------------------------------------------------
// nixpkgs apps (06-packaging, Apps): only attrs of the verified index, at the index's rev,
// into their own profile, substitute-only.

/// `[A-Za-z0-9_+.-]`, no leading dot: an attr that cannot change a flake reference.
pub fn valid_attr(attr: &str) -> bool {
    !attr.is_empty() && !attr.starts_with('.') && attr.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+' | b'.' | b'-'))
}

/// The app install command: `github:NixOS/nixpkgs/<rev>#<attr>`, building nothing.
/// `allow` is `Some((unfree, insecure))` only after the user confirmed; it sets nixpkgs'
/// own environment switches, which need `--impure` to be read. No trust is added.
pub fn app_install_command(profile: &Path, rev: &str, attr: &str, impure: bool) -> Vec<String> {
    let mut v: Vec<String> = ["nix", "profile", "install", "--profile"].iter().map(|s| s.to_string()).collect();
    v.extend([profile.display().to_string(), "--max-jobs".into(), "0".into(), "--log-format".into(), "internal-json".into()]);
    if impure {
        v.push("--impure".into());
    }
    v.push(format!("github:NixOS/nixpkgs/{rev}#{attr}"));
    v
}

/// Install `attr` from the verified index. Unfree or insecure packages need `confirmed`.
pub fn install_app(index: &AppsIndex, attr: &str, confirmed: bool, profile: &Path, progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if !valid_attr(attr) {
        return Err(Error::Submission(format!("`{attr}` is not a package name")));
    }
    let app = index.apps.iter().find(|a| a.attr == attr).ok_or_else(|| Error::Submission(format!("`{attr}` is not in the app index")))?;
    if (app.unfree || app.insecure) && !confirmed {
        return Err(Error::Submission(format!(
            "`{attr}` {}; confirm to install it",
            if app.unfree { "is not free software" } else { "has known security problems" }
        )));
    }
    if let Some(parent) = profile.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let args = app_install_command(profile, &index.nixpkgs_rev, attr, app.unfree || app.insecure);
    progress(Progress { status: "downloading", bytes: None, total: None });
    let mut env: Vec<(&str, &str)> = Vec::new();
    if app.unfree {
        env.push(("NIXPKGS_ALLOW_UNFREE", "1"));
    }
    if app.insecure {
        env.push(("NIXPKGS_ALLOW_INSECURE", "1"));
    }
    let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let result = run_logged(&args, &env, &mut |done, total| {
        if last.elapsed().as_millis() >= 150 {
            last = std::time::Instant::now();
            progress(Progress { status: "downloading", bytes: Some(done), total: Some(total) });
        }
    });
    let (ok, messages) = result?;
    if !ok {
        return Err(Error::Command(format!("nix profile install refused `{attr}`:\n{messages}")));
    }
    Ok(())
}

/// The installed apps: `[{ attr, storePaths, url }]` from `nix profile list --json`.
pub fn installed_apps(profile: &Path) -> Result<Vec<Value>> {
    if !profile.exists() {
        return Ok(Vec::new());
    }
    let args: Vec<String> =
        ["nix", "profile", "list", "--json", "--profile"].iter().map(|s| s.to_string()).chain([profile.display().to_string()]).collect();
    let out = run(&args)?;
    if !out.status.success() {
        return Err(Error::Command(format!("nix profile list failed:\n{}", last_lines(&out.stderr))));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| Error::Parse(format!("nix profile list: {e}")))?;
    let mut apps = Vec::new();
    if let Some(m) = v.get("elements").and_then(Value::as_object) {
        for (name, el) in m {
            let attr = el.get("attrPath").and_then(Value::as_str).map(|a| a.rsplit('.').next().unwrap_or(a).to_string()).unwrap_or_else(|| name.clone());
            apps.push(serde_json::json!({
                "attr": attr, "element": name,
                "storePaths": el.get("storePaths").cloned().unwrap_or(Value::Null),
                "url": el.get("url").or_else(|| el.get("originalUrl")).cloned().unwrap_or(Value::Null),
            }));
        }
    }
    Ok(apps)
}

pub fn uninstall_app(attr: &str, profile: &Path) -> Result<()> {
    let el = installed_apps(profile)?
        .into_iter()
        .find(|a| a.get("attr").and_then(Value::as_str) == Some(attr))
        .and_then(|a| a.get("element").and_then(Value::as_str).map(str::to_string))
        .ok_or_else(|| Error::Submission(format!("`{attr}` is not installed")))?;
    remove_element(profile, &el)
}
