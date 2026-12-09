//! `.narinfo` files and the Nix cache key: enough to check a site without running Nix.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, VerifyingKey};

use crate::error::{Error, Result};

pub const STORE_DIR: &str = "/nix/store";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NarInfo {
    pub store_path: String,
    pub url: String,
    pub compression: Option<String>,
    pub file_hash: Option<String>,
    pub file_size: Option<u64>,
    pub nar_hash: String,
    pub nar_size: u64,
    /// Base names, as narinfo files write them.
    pub references: Vec<String>,
    pub sigs: Vec<String>,
}

impl NarInfo {
    pub fn parse(text: &str) -> Result<NarInfo> {
        let mut n = NarInfo::default();
        let mut have = (false, false, false, false);
        for line in text.lines() {
            let Some((k, v)) = line.split_once(": ") else {
                if line.ends_with(':') {
                    continue; // `References:` with no value
                }
                return Err(Error::Parse(format!("narinfo line `{line}`")));
            };
            match k {
                "StorePath" => {
                    n.store_path = v.to_string();
                    have.0 = true;
                }
                "URL" => {
                    n.url = v.to_string();
                    have.1 = true;
                }
                "Compression" => n.compression = Some(v.to_string()),
                "FileHash" => n.file_hash = Some(v.to_string()),
                "FileSize" => n.file_size = v.parse().ok(),
                "NarHash" => {
                    n.nar_hash = v.to_string();
                    have.2 = true;
                }
                "NarSize" => {
                    n.nar_size = v.parse().map_err(|_| Error::Parse("NarSize".into()))?;
                    have.3 = true;
                }
                "References" => n.references = v.split_whitespace().map(str::to_string).collect(),
                "Sig" => n.sigs.push(v.to_string()),
                _ => {}
            }
        }
        if !(have.0 && have.1 && have.2 && have.3) {
            return Err(Error::Parse("narinfo lacks StorePath, URL, NarHash or NarSize".into()));
        }
        Ok(n)
    }

    /// The text Nix signs: `1;<path>;<narHash>;<narSize>;<refs as full paths, comma-joined>`.
    pub fn fingerprint(&self) -> String {
        let refs: Vec<String> = self.references.iter().map(|r| format!("{STORE_DIR}/{r}")).collect();
        format!("1;{};{};{};{}", self.store_path, self.nar_hash, self.nar_size, refs.join(","))
    }

    /// The 32-character hash part of the store path.
    pub fn hash_part(&self) -> Option<&str> {
        self.store_path.strip_prefix("/nix/store/").and_then(|r| r.get(..32))
    }
}

/// A Nix public key, `<name>:<base64 of 32 bytes>`.
#[derive(Debug, Clone)]
pub struct NixPublicKey {
    pub name: String,
    key: VerifyingKey,
}

impl NixPublicKey {
    pub fn parse(text: &str) -> Result<Self> {
        let line = text.trim();
        let (name, b64) = line.split_once(':').ok_or_else(|| Error::BadKey("Nix key must be `<name>:<base64>`".into()))?;
        let raw = B64.decode(b64).map_err(|_| Error::BadKey("Nix key is not base64".into()))?;
        let arr: [u8; 32] = raw.try_into().map_err(|_| Error::BadKey("Nix public key must be 32 bytes".into()))?;
        let key = VerifyingKey::from_bytes(&arr).map_err(|e| Error::BadKey(e.to_string()))?;
        Ok(NixPublicKey { name: name.to_string(), key })
    }

    /// True when one of the narinfo's `Sig:` lines is by this key and verifies.
    pub fn verifies(&self, info: &NarInfo) -> bool {
        let fp = info.fingerprint();
        info.sigs.iter().any(|s| {
            let Some((name, b64)) = s.split_once(':') else { return false };
            if name != self.name {
                return false;
            }
            let Ok(raw) = B64.decode(b64) else { return false };
            let Ok(arr) = <[u8; 64]>::try_from(raw) else { return false };
            self.key.verify_strict(fp.as_bytes(), &Signature::from_bytes(&arr)).is_ok()
        })
    }
}
