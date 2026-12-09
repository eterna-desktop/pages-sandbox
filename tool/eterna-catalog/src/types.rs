//! The catalog and app-index types, exactly per `docs/plugins/hosting.md` sections 5 and 7.
//!
//! Parsing is strict about the fields the format pins and tolerant of fields it does not
//! (clients ignore unknown fields within `format` 1). Listing fields of an entry (name,
//! summary, category, ...) are kept verbatim in `listing`.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::timefmt;

pub const FORMAT: u64 = 1;
pub const MAX_SEQUENCE: u64 = (1 << 53) - 1;
const NIX_BASE32: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Core,
    Official,
    Community,
}

impl Tier {
    pub fn parse(s: &str) -> Option<Tier> {
        match s {
            "core" => Some(Tier::Core),
            "official" => Some(Tier::Official),
            "community" => Some(Tier::Community),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shelf {
    pub title: String,
    pub ids: Vec<String>,
}

/// `{ "hero": <plugin id or null>, "shelves": [...] }`. Both may be empty.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Featured {
    pub hero: Option<String>,
    pub shelves: Vec<Shelf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub version: String,
    pub rev: String,
    #[serde(rename = "storePath")]
    pub store_path: String,
    #[serde(rename = "narHash")]
    pub nar_hash: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
    pub tier: Tier,
    pub permissions: Vec<String>,
    #[serde(rename = "minimumEterna")]
    pub minimum_eterna: String,
    #[serde(rename = "apiVersion")]
    pub api_version: u64,
    #[serde(rename = "reviewedAt", default, skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// Store listing fields (name, summary, category, keywords, ...), kept as written.
    #[serde(flatten)]
    pub listing: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub format: u64,
    pub sequence: u64,
    pub generated: String,
    pub expires: String,
    pub plugins: Vec<CatalogEntry>,
    pub featured: Featured,
}

pub fn valid_rev(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// `^/nix/store/[0-9a-df-np-sv-z]{32}-[A-Za-z0-9+._?=-]+$`
pub fn valid_store_path(p: &str) -> bool {
    let Some(rest) = p.strip_prefix("/nix/store/") else { return false };
    let b = rest.as_bytes();
    if b.len() < 34 || b[32] != b'-' {
        return false;
    }
    b[..32].iter().all(|c| NIX_BASE32.contains(c))
        && b[33..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'_' | b'?' | b'=' | b'-'))
}

/// `sha256-` and the standard padded base64 of 32 bytes (51 characters).
pub fn valid_nar_hash(h: &str) -> bool {
    let Some(b64) = h.strip_prefix("sha256-") else { return false };
    b64.len() == 44 && B64.decode(b64).map(|v| v.len() == 32).unwrap_or(false)
}

pub fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn check_format_and_sequence(value: &Value) -> Result<()> {
    match value.get("format").and_then(Value::as_u64) {
        Some(FORMAT) => Ok(()),
        Some(n) => Err(Error::UnsupportedFormat(n)),
        None => Err(Error::field("format", "missing or not an integer")),
    }
}

impl Catalog {
    /// Deserialise after the format check. No semantic rules yet (see [`Catalog::validate`]).
    /// Only call this on bytes whose signature already verified.
    pub fn deserialize(bytes: &[u8]) -> Result<Catalog> {
        let value: Value = serde_json::from_slice(bytes).map_err(|e| Error::Parse(e.to_string()))?;
        check_format_and_sequence(&value)?;
        serde_json::from_value(value).map_err(|e| Error::Parse(e.to_string()))
    }

    /// `deserialize` then `validate`.
    pub fn parse(bytes: &[u8]) -> Result<Catalog> {
        let c = Self::deserialize(bytes)?;
        c.validate()?;
        Ok(c)
    }

    pub fn generated_unix(&self) -> Result<i64> {
        timefmt::parse("generated", &self.generated)
    }

    pub fn expires_unix(&self) -> Result<i64> {
        timefmt::parse("expires", &self.expires)
    }

    /// Every rule of section 5 that does not depend on a cache or a clock.
    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT {
            return Err(Error::UnsupportedFormat(self.format));
        }
        if self.sequence < 1 || self.sequence > MAX_SEQUENCE {
            return Err(Error::field("sequence", "must be between 1 and 2^53 - 1"));
        }
        let generated = self.generated_unix()?;
        let expires = self.expires_unix()?;
        if expires <= generated {
            return Err(Error::field("expires", "must be after `generated`"));
        }
        let mut seen = BTreeSet::new();
        for e in &self.plugins {
            e.validate()?;
            if !seen.insert(e.id.as_str()) {
                return Err(Error::DuplicateId(e.id.clone()));
            }
        }
        if let Some(h) = &self.featured.hero {
            if !seen.contains(h.as_str()) {
                return Err(Error::field("featured.hero", format!("`{h}` is not in the catalog")));
            }
        }
        for s in &self.featured.shelves {
            for id in &s.ids {
                if !seen.contains(id.as_str()) {
                    return Err(Error::field("featured.shelves", format!("`{id}` is not in the catalog")));
                }
            }
        }
        Ok(())
    }

    /// True when `expires` is not after `now` (Unix seconds).
    pub fn is_expired(&self, now: i64) -> Result<bool> {
        Ok(self.expires_unix()? <= now)
    }

    /// The publisher's canonical bytes: UTF-8, LF, 2-space indent, one trailing LF.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = serde_json::to_vec_pretty(self).expect("catalog serialises");
        v.push(b'\n');
        v
    }
}

impl CatalogEntry {
    pub fn tier_name(&self) -> &'static str {
        match self.tier {
            Tier::Core => "core",
            Tier::Official => "official",
            Tier::Community => "community",
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !valid_plugin_id(&self.id) {
            return Err(Error::field("id", format!("`{}` is not a valid plugin id", self.id)));
        }
        if self.version.is_empty() {
            return Err(Error::field("version", format!("empty for `{}`", self.id)));
        }
        if !valid_rev(&self.rev) {
            return Err(Error::field("rev", format!("`{}` is not 40 lowercase hex characters", self.id)));
        }
        if !valid_store_path(&self.store_path) {
            return Err(Error::field("storePath", format!("`{}` is not a valid /nix/store path", self.store_path)));
        }
        if !valid_nar_hash(&self.nar_hash) {
            return Err(Error::field("narHash", format!("`{}` is not sha256-<base64 of 32 bytes>", self.nar_hash)));
        }
        if self.minimum_eterna.is_empty() {
            return Err(Error::field("minimumEterna", format!("empty for `{}`", self.id)));
        }
        if self.tier == Tier::Community {
            let (Some(at), Some(who)) = (&self.reviewed_at, &self.reviewer) else {
                return Err(Error::field("reviewedAt", format!("community entry `{}` needs reviewedAt and reviewer", self.id)));
            };
            timefmt::parse("reviewedAt", at)?;
            if who.is_empty() {
                return Err(Error::field("reviewer", "empty"));
            }
        }
        Ok(())
    }
}

/// One nixpkgs application in the app index (section 7). Every key is always present;
/// text fields are empty strings when nixpkgs has no value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    pub attr: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub license: String,
    pub homepage: String,
    pub unfree: bool,
    pub insecure: bool,
    pub platforms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppsIndex {
    pub format: u64,
    pub sequence: u64,
    pub generated: String,
    #[serde(rename = "nixpkgsRev")]
    pub nixpkgs_rev: String,
    pub apps: Vec<AppEntry>,
}

impl AppsIndex {
    pub fn deserialize(bytes: &[u8]) -> Result<AppsIndex> {
        let value: Value = serde_json::from_slice(bytes).map_err(|e| Error::Parse(e.to_string()))?;
        check_format_and_sequence(&value)?;
        serde_json::from_value(value).map_err(|e| Error::Parse(e.to_string()))
    }

    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT {
            return Err(Error::UnsupportedFormat(self.format));
        }
        if self.sequence < 1 || self.sequence > MAX_SEQUENCE {
            return Err(Error::field("sequence", "must be between 1 and 2^53 - 1"));
        }
        timefmt::parse("generated", &self.generated)?;
        if !valid_rev(&self.nixpkgs_rev) {
            return Err(Error::field("nixpkgsRev", "must be 40 lowercase hex characters"));
        }
        let mut seen = BTreeSet::new();
        for a in &self.apps {
            if a.attr.is_empty() || !seen.insert(a.attr.as_str()) {
                return Err(Error::field("apps.attr", format!("empty or duplicate `{}`", a.attr)));
            }
        }
        Ok(())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = serde_json::to_vec_pretty(self).expect("index serialises");
        v.push(b'\n');
        v
    }
}
