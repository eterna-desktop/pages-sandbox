//! The nixpkgs app index (`hosting.md` section 7): trim `packages.json`, record the rev,
//! compress with zstd, sign the compressed bytes.

use std::io::Read;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::timefmt;
use crate::types::{AppEntry, AppsIndex, FORMAT};

pub const ZSTD_LEVEL: i32 = 19;

pub fn compress(json: &[u8]) -> Result<Vec<u8>> {
    Ok(zstd::stream::encode_all(json, ZSTD_LEVEL)?)
}

/// Decompress with a cap, so a hostile file cannot exhaust memory. Callers verify the
/// signature over the compressed bytes before calling this.
pub fn decompress(compressed: &[u8], max: usize) -> Result<Vec<u8>> {
    let decoder = zstd::stream::Decoder::new(compressed)?;
    let mut out = Vec::new();
    decoder.take(max as u64 + 1).read_to_end(&mut out)?;
    if out.len() > max {
        return Err(Error::TooLarge { bytes: out.len() as u64, max: max as u64 });
    }
    Ok(out)
}

/// Read a channel's `packages.json` or `packages.json.br` into JSON bytes.
pub fn read_packages(bytes: &[u8], brotli_compressed: bool) -> Result<Vec<u8>> {
    if !brotli_compressed {
        return Ok(bytes.to_vec());
    }
    let mut out = Vec::new();
    brotli::Decompressor::new(bytes, 4096)
        .read_to_end(&mut out)
        .map_err(|e| Error::Parse(format!("packages.json.br: {e}")))?;
    Ok(out)
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.first().map(|x| text(Some(x))).unwrap_or_default(),
        _ => String::new(),
    }
}

fn license(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(o)) => ["spdxId", "fullName", "shortName"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .to_string(),
        Some(Value::Array(a)) => a.iter().map(|x| license(Some(x))).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" AND "),
        _ => String::new(),
    }
}

fn platforms(v: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = match v {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    };
    out.sort();
    out.dedup();
    out
}

/// Trim `packages.json` (`{ "packages": { attr: { name, version, meta: {...} } } }`, or the
/// bare attr map) to the specified fields, sorted by attr.
pub fn trim(packages_json: &[u8], nixpkgs_rev: &str, sequence: u64, generated_unix: i64) -> Result<AppsIndex> {
    let root: Value = serde_json::from_slice(packages_json).map_err(|e| Error::Parse(format!("packages.json: {e}")))?;
    let map = root
        .get("packages")
        .and_then(Value::as_object)
        .or_else(|| root.as_object())
        .ok_or_else(|| Error::Parse("packages.json has no package map".into()))?;
    let mut apps: Vec<AppEntry> = Vec::with_capacity(map.len());
    for (attr, p) in map {
        let Some(p) = p.as_object() else { continue };
        let meta = p.get("meta");
        let m = |k: &str| meta.and_then(|m| m.get(k));
        apps.push(AppEntry {
            attr: attr.clone(),
            name: text(p.get("name")),
            version: text(p.get("version")),
            description: text(m("description")),
            license: license(m("license")),
            homepage: text(m("homepage")),
            unfree: m("unfree").and_then(Value::as_bool).unwrap_or(false),
            insecure: m("insecure").and_then(Value::as_bool).unwrap_or(false),
            platforms: platforms(m("platforms")),
        });
    }
    apps.sort_by(|a, b| a.attr.cmp(&b.attr));
    let index = AppsIndex {
        format: FORMAT,
        sequence,
        generated: timefmt::format(generated_unix),
        nixpkgs_rev: nixpkgs_rev.to_string(),
        apps,
    };
    index.validate()?;
    Ok(index)
}
