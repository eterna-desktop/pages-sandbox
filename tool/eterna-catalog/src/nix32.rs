//! Nix's base32 (alphabet without `e`, `o`, `t`, `u`, least significant group first) and the
//! SRI form (`sha256-<base64>`) the catalog uses.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::error::{Error, Result};

const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

pub fn encode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let len = (bytes.len() * 8 - 1) / 5 + 1;
    let mut out = String::with_capacity(len);
    for n in (0..len).rev() {
        let b = n * 5;
        let (i, j) = (b / 8, b % 8);
        let lo = (bytes[i] as u16) >> j;
        let hi = if i + 1 < bytes.len() { (bytes[i + 1] as u16) << (8 - j) } else { 0 };
        out.push(ALPHABET[((lo | hi) & 0x1f) as usize] as char);
    }
    out
}

pub fn decode(s: &str, bytes_len: usize) -> Result<Vec<u8>> {
    let expect = if bytes_len == 0 { 0 } else { (bytes_len * 8 - 1) / 5 + 1 };
    if s.len() != expect {
        return Err(Error::Mismatch(format!("base32 length {} (expected {expect})", s.len())));
    }
    let mut out = vec![0u8; bytes_len];
    for (n, c) in s.bytes().rev().enumerate() {
        let digit = ALPHABET
            .iter()
            .position(|a| *a == c)
            .ok_or_else(|| Error::Mismatch(format!("`{}` is not in the Nix base32 alphabet", c as char)))? as u16;
        let b = n * 5;
        let (i, j) = (b / 8, b % 8);
        let v = digit << j;
        out[i] |= v as u8;
        let carry = (v >> 8) as u8;
        if i + 1 < out.len() {
            out[i + 1] |= carry;
        } else if carry != 0 {
            return Err(Error::Mismatch("base32 value does not fit".into()));
        }
    }
    Ok(out)
}

pub fn sri_sha256(digest: &[u8; 32]) -> String {
    format!("sha256-{}", B64.encode(digest))
}

/// `sha256:<nix32>` as narinfo files write it.
pub fn narinfo_sha256(digest: &[u8; 32]) -> String {
    format!("sha256:{}", encode(digest))
}

/// Accept `sha256-<base64>`, `sha256:<nix32>` or `sha256:<hex>` and return the SRI form.
pub fn to_sri(hash: &str) -> Result<String> {
    if let Some(b64) = hash.strip_prefix("sha256-") {
        let raw = B64.decode(b64).map_err(|_| Error::Mismatch(format!("bad SRI hash `{hash}`")))?;
        if raw.len() != 32 {
            return Err(Error::Mismatch(format!("hash `{hash}` is not 32 bytes")));
        }
        return Ok(hash.to_string());
    }
    let rest = hash.strip_prefix("sha256:").ok_or_else(|| Error::Mismatch(format!("unsupported hash `{hash}`")))?;
    let raw = match rest.len() {
        52 => decode(rest, 32)?,
        64 => (0..32)
            .map(|i| u8::from_str_radix(&rest[2 * i..2 * i + 2], 16))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| Error::Mismatch(format!("bad hex hash `{hash}`")))?,
        _ => return Err(Error::Mismatch(format!("unsupported hash `{hash}`"))),
    };
    let arr: [u8; 32] = raw.try_into().map_err(|_| Error::Mismatch("hash is not 32 bytes".into()))?;
    Ok(sri_sha256(&arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_hash_matches_nix() {
        // SHA-256 of empty input, as `nix hash` prints it.
        let digest: [u8; 32] = [
            0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f, 0xb9, 0x24, 0x27,
            0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b, 0x78, 0x52, 0xb8, 0x55,
        ];
        assert_eq!(encode(&digest), "0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73");
        assert_eq!(sri_sha256(&digest), "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=");
        assert_eq!(decode("0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73", 32).unwrap(), digest);
    }
}
