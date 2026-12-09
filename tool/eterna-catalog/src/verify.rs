//! The client's verification order (`hosting.md` section 8), shared by the CLI and `eternad`.
//! Signature first, over the exact downloaded bytes; parsing only afterwards.

use crate::error::{Error, Result};
use crate::keys::KeyList;
use crate::sign;
use crate::types::{AppsIndex, Catalog};

/// What the client already holds for this channel.
#[derive(Debug, Clone, Copy)]
pub struct Cached<'a> {
    pub sequence: u64,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Unix seconds, the system clock.
    pub now: i64,
    /// Accept an expired catalog (to show it as stale). Installs must not set this.
    pub allow_expired: bool,
}

impl Options {
    pub fn at(now: i64) -> Self {
        Options { now, allow_expired: false }
    }
}

#[derive(Debug)]
pub struct Verified<T> {
    pub value: T,
    pub key_id: String,
}

fn check_sequence(sequence: u64, bytes: &[u8], cached: Option<Cached<'_>>) -> Result<()> {
    if let Some(c) = cached {
        if sequence < c.sequence {
            return Err(Error::Rollback { cached: c.sequence, received: sequence });
        }
        if sequence == c.sequence && bytes != c.bytes {
            return Err(Error::SequenceConflict { sequence });
        }
    }
    Ok(())
}

/// Verify a downloaded catalog. Steps 2 to 8 of section 8.
pub fn verify_catalog(
    bytes: &[u8],
    sig_file: &[u8],
    keys: &KeyList,
    cached: Option<Cached<'_>>,
    opts: Options,
) -> Result<Verified<Catalog>> {
    let key_id = sign::verify(bytes, sig_file, keys)?;
    let catalog = Catalog::deserialize(bytes)?;
    check_sequence(catalog.sequence, bytes, cached)?;
    if catalog.is_expired(opts.now)? && !opts.allow_expired {
        return Err(Error::Expired { expires: catalog.expires.clone() });
    }
    catalog.validate()?;
    Ok(Verified { value: catalog, key_id })
}

/// Verify a downloaded app index. `compressed` is the `.zst` file as served; `decompress`
/// is called only after the signature verifies. The index has no `expires`.
pub fn verify_apps_index(
    compressed: &[u8],
    sig_file: &[u8],
    keys: &KeyList,
    cached: Option<Cached<'_>>,
    max_decompressed: usize,
) -> Result<Verified<AppsIndex>> {
    let key_id = sign::verify(compressed, sig_file, keys)?;
    let json = crate::apps::decompress(compressed, max_decompressed)?;
    let index = AppsIndex::deserialize(&json)?;
    check_sequence(index.sequence, compressed, cached)?;
    index.validate()?;
    Ok(Verified { value: index, key_id })
}
