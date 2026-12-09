//! Ed25519 over exact bytes, and the one-line `.sig` file (`hosting.md` sections 2 and 3).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer};

use crate::error::{Error, Result};
use crate::keys::{KeyList, PrivateKey, valid_key_id};

/// A parsed `.sig` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigFile {
    pub key_id: String,
    pub signature: [u8; 64],
}

impl SigFile {
    /// Parse `<keyId>:<base64>` with at most one trailing LF. Nothing else is tolerated:
    /// no spaces, no CR, no second line, no empty key id.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let bad = |m: &str| Error::MalformedSignature(m.to_string());
        let text = std::str::from_utf8(bytes).map_err(|_| bad("not UTF-8"))?;
        let line = text.strip_suffix('\n').unwrap_or(text);
        if line.is_empty() {
            return Err(bad("empty"));
        }
        if !line.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(bad("contains whitespace, a control character or non-ASCII"));
        }
        let (id, b64) = line.split_once(':').ok_or_else(|| bad("missing `:`"))?;
        if !valid_key_id(id) {
            return Err(bad("invalid key id"));
        }
        if b64.len() != 88 {
            return Err(bad("signature must be 88 base64 characters"));
        }
        let raw = B64.decode(b64).map_err(|_| bad("signature is not standard base64"))?;
        let signature: [u8; 64] = raw.try_into().map_err(|_| bad("signature must be 64 bytes"))?;
        Ok(SigFile { key_id: id.to_string(), signature })
    }

    pub fn to_file_string(&self) -> String {
        format!("{}:{}\n", self.key_id, B64.encode(self.signature))
    }
}

/// Sign the exact bytes and return the `.sig` file contents.
pub fn sign(bytes: &[u8], key: &PrivateKey) -> String {
    let sig: Signature = key.signing().sign(bytes);
    SigFile { key_id: key.id.clone(), signature: sig.to_bytes() }.to_file_string()
}

/// Verify `bytes` against a `.sig` file using the key list. Looks the id up first, so an
/// unlisted id is refused even if some other listed key would have verified. Returns the
/// key id that signed.
pub fn verify(bytes: &[u8], sig_file: &[u8], keys: &KeyList) -> Result<String> {
    let sig = SigFile::parse(sig_file)?;
    let key = keys.get(&sig.key_id)?;
    let signature = Signature::from_bytes(&sig.signature);
    key.verify_strict(bytes, &signature).map_err(|_| Error::BadSignature)?;
    Ok(sig.key_id)
}
