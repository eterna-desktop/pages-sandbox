//! `build` and `verify-build`: turn catalog submissions into store paths and a build record,
//! and later re-check every recorded path against the closure that was uploaded.
//!
//! The build job and the publish job are different jobs. The build record and an
//! uncompressed `file://` binary cache of the closures cross between them as an artifact;
//! `verify-build` is what the publish job runs before it signs anything.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::narinfo::NarInfo;
use crate::submission::{CatalogRepo, Manifest};
use crate::types::{Catalog, CatalogEntry, FORMAT, Tier};
use crate::{nix32, util};

pub const RECORD: &str = "record.json";
pub const CLOSURES: &str = "closures";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildRecord {
    pub format: u64,
    pub channel: String,
    /// Catalog entries, exactly as `gen-catalog` will publish them.
    pub entries: Vec<CatalogEntry>,
}

impl BuildRecord {
    pub fn read(dir: &Path) -> Result<BuildRecord> {
        let bytes = std::fs::read(dir.join(RECORD))?;
        let rec: BuildRecord = serde_json::from_slice(&bytes).map_err(|e| Error::Parse(format!("{RECORD}: {e}")))?;
        if rec.format != FORMAT {
            return Err(Error::UnsupportedFormat(rec.format));
        }
        Ok(rec)
    }

    pub fn write(&self, dir: &Path) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(self).expect("record serialises");
        bytes.push(b'\n');
        util::write_file(&dir.join(RECORD), &bytes)
    }
}

fn run(cmd: &mut Command) -> Result<String> {
    let shown = format!("{:?}", cmd.get_program());
    let out = cmd.output().map_err(|e| Error::Command(format!("{shown}: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = err.lines().rev().take(20).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        return Err(Error::Command(format!("{shown} failed:\n{}", tail.join("\n"))));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `path:<relative>` is taken from the catalog repository's root; anything else is kept.
fn resolve_input(repo: &Path, url: &str) -> Result<String> {
    match url.strip_prefix("path:") {
        Some(rel) if !rel.starts_with('/') => {
            let abs = std::fs::canonicalize(repo.join(rel)).map_err(|e| Error::Submission(format!("input `{url}`: {e}")))?;
            Ok(format!("path:{}", abs.display()))
        }
        _ => Ok(url.to_string()),
    }
}

fn listing_for(manifest: &Manifest, plugin_dir: &Path) -> Result<Map<String, Value>> {
    let mut listing = Map::new();
    // What each permission is for, as the manifest says it: the store shows these.
    if let Some(Value::Object(p)) = manifest.raw.get("permissions") {
        listing.insert("permissionReasons".into(), Value::Object(p.clone()));
    }
    for k in ["name", "summary", "description", "category", "keywords", "icon", "author", "license", "repository"] {
        if let Some(v) = manifest.raw.get(k) {
            listing.insert(k.to_string(), v.clone());
        }
    }
    let store = plugin_dir.join("store/listing.json");
    if store.is_file() {
        let v: Value = serde_json::from_slice(&std::fs::read(&store)?)
            .map_err(|e| Error::Submission(format!("{}: {e}", store.display())))?;
        if let Value::Object(o) = v {
            for (k, v) in o {
                listing.insert(k, v);
            }
        }
    }
    Ok(listing)
}

/// Build every submission that lists `channel`, with Nix's own sandbox, and copy the results
/// into `<out>/closures` (an uncompressed `file://` binary cache). Writes `<out>/record.json`.
///
/// `previous` is the live catalog: a changed `rev` with an unchanged `version` is refused.
pub fn build(repo: &Path, channel: &str, out: &Path, previous: Option<&Catalog>) -> Result<BuildRecord> {
    let cat = CatalogRepo::load(repo)?;
    let ch = cat.channel(channel).ok_or_else(|| Error::Submission(format!("no channels/{channel}.toml")))?;
    std::fs::create_dir_all(out.join(CLOSURES))?;
    let out_abs = std::fs::canonicalize(out)?;
    let closures: PathBuf = out_abs.join(CLOSURES);

    let mut entries = Vec::new();
    for sub in cat.submissions.iter().filter(|s| s.channels.iter().any(|c| c == channel)) {
        let flake = match &sub.flake {
            Some(f) => f.clone(),
            None => format!("github:{}/{}#packages.x86_64-linux.default", sub.repo, sub.rev),
        };
        let mut cmd = Command::new("nix");
        cmd.args(["--extra-experimental-features", "nix-command flakes", "build", "--no-link", "--print-out-paths"]);
        if sub.flake.is_none() {
            if let Some(np) = &ch.nixpkgs {
                cmd.args(["--override-input", "nixpkgs", np]);
            }
            for (name, url) in &ch.inputs {
                cmd.args(["--override-input", name, &resolve_input(repo, url)?]);
            }
        }
        cmd.arg(&flake);
        let printed = run(&mut cmd)?;
        let store_path = printed
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .ok_or_else(|| Error::Command(format!("nix build {flake} printed no path")))?
            .to_string();

        let plugin_dir = Path::new(&store_path).join("share/eterna/plugins").join(&sub.id);
        let manifest_bytes = std::fs::read(plugin_dir.join("eterna-plugin.json"))
            .map_err(|e| Error::Submission(format!("{}: no eterna-plugin.json in the build ({e})", sub.id)))?;
        let manifest = Manifest::parse(&manifest_bytes)?;
        manifest.check_against(sub)?;

        if let Some(prev) = previous {
            if let Some(old) = prev.plugins.iter().find(|e| e.id == sub.id) {
                if old.rev != sub.rev && old.version == manifest.version {
                    return Err(Error::Submission(format!(
                        "{}: rev changed ({} to {}) but version is still {}",
                        sub.id, old.rev, sub.rev, old.version
                    )));
                }
            }
        }

        run(Command::new("nix").args([
            "--extra-experimental-features",
            "nix-command",
            "copy",
            "--to",
            &format!("file://{}?compression=none", closures.display()),
            &store_path,
        ]))?;

        let hash_part = store_path.strip_prefix("/nix/store/").and_then(|r| r.get(..32)).unwrap_or("");
        let info = NarInfo::parse(&std::fs::read_to_string(closures.join(format!("{hash_part}.narinfo")))?)?;

        let tier: Tier = sub.tier()?;
        entries.push(CatalogEntry {
            id: sub.id.clone(),
            version: manifest.version.clone(),
            rev: sub.rev.clone(),
            store_path,
            nar_hash: nix32::to_sri(&info.nar_hash)?,
            size_bytes: info.nar_size,
            tier,
            permissions: manifest.permissions.clone(),
            minimum_eterna: manifest.minimum_eterna.clone(),
            api_version: manifest.api_version,
            reviewed_at: sub.reviewed_at.clone(),
            reviewer: sub.reviewer.clone(),
            listing: listing_for(&manifest, &plugin_dir)?.into_iter().collect(),
        });
        entries.last().expect("just pushed").validate()?;
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    let record = BuildRecord { format: FORMAT, channel: channel.to_string(), entries };
    record.write(out)?;
    Ok(record)
}

/// Re-check a build directory without running Nix: every narinfo's nar file must hash to its
/// `NarHash` and have its `NarSize`, and every recorded entry must match its narinfo.
/// Returns the number of store paths checked.
pub fn verify_build(dir: &Path) -> Result<usize> {
    let record = BuildRecord::read(dir)?;
    let closures = dir.join(CLOSURES);
    let mut checked = 0;
    for entry in std::fs::read_dir(&closures)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("narinfo") {
            continue;
        }
        let info = NarInfo::parse(&std::fs::read_to_string(&path)?)?;
        match info.compression.as_deref() {
            Some("none") => {}
            other => return Err(Error::Mismatch(format!("{}: closures must be uncompressed, found {other:?}", info.store_path))),
        }
        let nar = closures.join(util::safe_relative(&info.url)?);
        let (digest, len) = util::sha256_file(&nar).map_err(|e| Error::Mismatch(format!("{}: nar unreadable: {e}", info.store_path)))?;
        if nix32::narinfo_sha256(&digest) != info.nar_hash || len != info.nar_size {
            return Err(Error::Mismatch(format!("{}: nar does not match its narinfo", info.store_path)));
        }
        checked += 1;
    }
    for e in &record.entries {
        let hash_part = e.store_path.strip_prefix("/nix/store/").and_then(|r| r.get(..32)).unwrap_or("");
        let text = std::fs::read_to_string(closures.join(format!("{hash_part}.narinfo")))
            .map_err(|_| Error::Mismatch(format!("{}: no narinfo for `{}`", e.id, e.store_path)))?;
        let info = NarInfo::parse(&text)?;
        if info.store_path != e.store_path
            || nix32::to_sri(&info.nar_hash)? != e.nar_hash
            || info.nar_size != e.size_bytes
        {
            return Err(Error::Mismatch(format!("{}: closure does not match the build record", e.id)));
        }
    }
    Ok(checked)
}
