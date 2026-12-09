//! Catalog key material: public key lists (client side) and private key files (publisher).
//!
//! Formats are pinned in `docs/plugins/hosting.md` section 4.

use std::collections::BTreeSet;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

pub fn valid_key_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEntry {
    pub id: String,
    #[serde(rename = "publicKey")]
    pub public_key: String,
}

/// The public keys a client trusts. A list so rotation works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyList {
    pub format: u64,
    pub keys: Vec<KeyEntry>,
}

impl KeyList {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let list: KeyList = serde_json::from_slice(bytes).map_err(|e| Error::BadKey(e.to_string()))?;
        list.validate()?;
        Ok(list)
    }

    pub fn from_entries(keys: Vec<KeyEntry>) -> Result<Self> {
        let list = KeyList { format: 1, keys };
        list.validate()?;
        Ok(list)
    }

    pub fn validate(&self) -> Result<()> {
        if self.format != 1 {
            return Err(Error::UnsupportedFormat(self.format));
        }
        let mut seen = BTreeSet::new();
        for k in &self.keys {
            if !valid_key_id(&k.id) {
                return Err(Error::BadKey(format!("invalid key id `{}`", k.id)));
            }
            if !seen.insert(k.id.as_str()) {
                return Err(Error::BadKey(format!("duplicate key id `{}`", k.id)));
            }
            decode_public(&k.public_key)?;
        }
        Ok(())
    }

    /// Look a key up by id. An id that is not listed is `UnknownKeyId`.
    pub fn get(&self, id: &str) -> Result<VerifyingKey> {
        let entry = self.keys.iter().find(|k| k.id == id).ok_or_else(|| Error::UnknownKeyId(id.to_string()))?;
        decode_public(&entry.public_key)
    }
}

pub fn decode_public(b64: &str) -> Result<VerifyingKey> {
    let raw = B64.decode(b64).map_err(|e| Error::BadKey(format!("public key is not base64: {e}")))?;
    let arr: [u8; 32] = raw.try_into().map_err(|_| Error::BadKey("public key must be 32 bytes".into()))?;
    VerifyingKey::from_bytes(&arr).map_err(|e| Error::BadKey(format!("public key rejected: {e}")))
}

/// A private key file: `<keyId>:<base64 of the 32-byte seed>` and one LF.
pub struct PrivateKey {
    pub id: String,
    signing: SigningKey,
}

impl PrivateKey {
    pub fn from_seed(id: &str, seed: [u8; 32]) -> Result<Self> {
        if !valid_key_id(id) {
            return Err(Error::BadKey(format!("invalid key id `{id}`")));
        }
        Ok(PrivateKey { id: id.to_string(), signing: SigningKey::from_bytes(&seed) })
    }

    pub fn parse(text: &str) -> Result<Self> {
        let line = text.strip_suffix('\n').unwrap_or(text);
        let (id, b64) = line.split_once(':').ok_or_else(|| Error::BadKey("expected `<keyId>:<base64 seed>`".into()))?;
        let raw = B64.decode(b64.trim()).map_err(|_| Error::BadKey("seed is not base64".into()))?;
        let seed: [u8; 32] = raw.try_into().map_err(|_| Error::BadKey("seed must be 32 bytes".into()))?;
        Self::from_seed(id, seed)
    }

    pub fn read(path: &Path) -> Result<Self> {
        Self::parse(&std::fs::read_to_string(path)?)
    }

    /// Generate a fresh key from the operating system's randomness.
    pub fn generate(id: &str) -> Result<Self> {
        use rand_core::{OsRng, RngCore};
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self::from_seed(id, seed)
    }

    /// The file contents, never to be logged.
    pub fn to_file_string(&self) -> String {
        format!("{}:{}\n", self.id, B64.encode(self.signing.to_bytes()))
    }

    /// Write the private key with mode 600, refusing to overwrite.
    pub fn write_new(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        f.write_all(self.to_file_string().as_bytes())?;
        Ok(())
    }

    pub fn public_entry(&self) -> KeyEntry {
        KeyEntry { id: self.id.clone(), public_key: B64.encode(self.signing.verifying_key().to_bytes()) }
    }

    pub(crate) fn signing(&self) -> &SigningKey {
        &self.signing
    }
}

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PrivateKey({}, <redacted>)", self.id)
    }
}
