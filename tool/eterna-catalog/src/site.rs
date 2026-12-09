//! The published site: generating a catalog into it, the publisher's history, pruning, and
//! checking a whole site the way a client and Nix would.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::build::BuildRecord;
use crate::error::{Error, Result};
use crate::keys::{KeyList, PrivateKey};
use crate::narinfo::{NarInfo, NixPublicKey};
use crate::sign;
use crate::types::{Catalog, FORMAT, Featured};
use crate::verify::{self, Cached, Options};
use crate::{apps, nix32, timefmt, util};

pub const NIX_CACHE_INFO: &str = "StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 40\n";
pub const HISTORY: &str = "state/history.json";

pub fn catalog_path(site: &Path, channel: &str) -> PathBuf {
    site.join("catalog").join(format!("{channel}.json"))
}

fn sig_path(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_owned();
    s.push(".sig");
    PathBuf::from(s)
}

// ---------------------------------------------------------------- history

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub channel: String,
    pub id: String,
    pub version: String,
    #[serde(rename = "storePath")]
    pub store_path: String,
    /// The catalog sequence in which this path was first published. A rollback does not
    /// make an old version new again; `prune` keeps what a live catalog names anyway.
    pub sequence: u64,
}

/// Publisher state, not served to clients as trusted data: which paths each channel has
/// published, so `prune` can keep the newest versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub format: u64,
    pub entries: Vec<HistoryEntry>,
}

impl History {
    pub fn read(site: &Path) -> Result<History> {
        match std::fs::read(site.join(HISTORY)) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| Error::Parse(format!("{HISTORY}: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(History { format: FORMAT, entries: Vec::new() }),
            Err(e) => Err(e.into()),
        }
    }

    pub fn write(&self, site: &Path) -> Result<()> {
        let mut b = serde_json::to_vec_pretty(self).expect("history serialises");
        b.push(b'\n');
        util::write_file(&site.join(HISTORY), &b)
    }

    fn record(&mut self, channel: &str, catalog: &Catalog) {
        for e in &catalog.plugins {
            let known = self
                .entries
                .iter()
                .any(|h| h.channel == channel && h.id == e.id && h.store_path == e.store_path);
            if !known {
                self.entries.push(HistoryEntry {
                    channel: channel.to_string(),
                    id: e.id.clone(),
                    version: e.version.clone(),
                    store_path: e.store_path.clone(),
                    sequence: catalog.sequence,
                });
            }
        }
    }
}

// ---------------------------------------------------------------- gen-catalog

pub struct GenParams<'a> {
    pub record_dir: &'a Path,
    pub site: &'a Path,
    pub channel: &'a str,
    /// `None` means live sequence + 1, or 1 for a new channel.
    pub sequence: Option<u64>,
    pub generated: i64,
    pub expires: i64,
    pub featured: Featured,
    pub key: &'a PrivateKey,
}

/// The sequence the live catalog has, if any. Read without verifying: this is the publisher's
/// own previous output.
pub fn live_sequence(site: &Path, channel: &str) -> Result<Option<u64>> {
    match std::fs::read(catalog_path(site, channel)) {
        Ok(b) => Ok(Some(Catalog::deserialize(&b)?.sequence)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Write `catalog/<channel>.json` and `.json.sig` into the site, and record the history.
pub fn gen_catalog(p: &GenParams<'_>) -> Result<Catalog> {
    let record = BuildRecord::read(p.record_dir)?;
    if record.channel != p.channel {
        return Err(Error::Mismatch(format!("build record is for channel `{}`, not `{}`", record.channel, p.channel)));
    }
    let live = live_sequence(p.site, p.channel)?;
    let sequence = match (p.sequence, live) {
        (Some(s), Some(l)) if s <= l => {
            return Err(Error::Rollback { cached: l, received: s });
        }
        (Some(s), _) => s,
        (None, Some(l)) => l + 1,
        (None, None) => 1,
    };
    let mut plugins = record.entries;
    for e in &mut plugins {
        e.permissions.sort();
        e.permissions.dedup();
    }
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    let catalog = Catalog {
        format: FORMAT,
        sequence,
        generated: timefmt::format(p.generated),
        expires: timefmt::format(p.expires),
        plugins,
        featured: p.featured.clone(),
    };
    catalog.validate()?;

    let bytes = catalog.to_bytes();
    let sig = sign::sign(&bytes, p.key);
    // Never publish something this key's own public half cannot verify.
    let own = KeyList::from_entries(vec![p.key.public_entry()])?;
    verify::verify_catalog(&bytes, sig.as_bytes(), &own, None, Options { now: p.generated, allow_expired: false })?;

    let path = catalog_path(p.site, p.channel);
    util::write_file(&path, &bytes)?;
    util::write_file(&sig_path(&path), sig.as_bytes())?;

    let mut history = History::read(p.site)?;
    history.record(p.channel, &catalog);
    history.write(p.site)?;
    Ok(catalog)
}

// ---------------------------------------------------------------- prune

#[derive(Debug, Default)]
pub struct PruneReport {
    pub kept_paths: usize,
    pub removed_narinfos: usize,
    pub removed_nars: usize,
    pub site_bytes: u64,
}

fn narinfo_file(site: &Path, hash_part: &str) -> PathBuf {
    site.join("cache").join(format!("{hash_part}.narinfo"))
}

fn hash_part(store_path: &str) -> Option<&str> {
    store_path.strip_prefix("/nix/store/").and_then(|r| r.get(..32))
}

fn load_narinfo(site: &Path, hash: &str) -> Result<Option<NarInfo>> {
    match std::fs::read_to_string(narinfo_file(site, hash)) {
        Ok(t) => Ok(Some(NarInfo::parse(&t)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Keep `keep` newest published versions per plugin per channel, plus everything a live
/// catalog names, plus their references. Delete the rest of the cache. Fails if the site is
/// still over `max_bytes` afterwards.
pub fn prune(site: &Path, keep: usize, max_bytes: u64) -> Result<PruneReport> {
    // Everything the live catalogs name.
    let mut named: BTreeSet<String> = BTreeSet::new();
    if let Ok(rd) = std::fs::read_dir(site.join("catalog")) {
        for f in rd {
            let p = f?.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                for e in Catalog::deserialize(&std::fs::read(&p)?)?.plugins {
                    named.insert(e.store_path);
                }
            }
        }
    }

    // Newest `keep` per (channel, id), by the sequence in which they were first published.
    let mut history = History::read(site)?;
    let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (i, h) in history.entries.iter().enumerate() {
        groups.entry((h.channel.clone(), h.id.clone())).or_default().push(i);
    }
    let mut keep_idx: BTreeSet<usize> = BTreeSet::new();
    for idxs in groups.values_mut() {
        idxs.sort_by(|a, b| history.entries[*b].sequence.cmp(&history.entries[*a].sequence));
        keep_idx.extend(idxs.iter().take(keep).copied());
    }
    let mut roots: BTreeSet<String> = named.clone();
    for i in &keep_idx {
        roots.insert(history.entries[*i].store_path.clone());
    }
    for (i, h) in history.entries.iter().enumerate() {
        if named.contains(&h.store_path) {
            keep_idx.insert(i);
        }
    }

    // Close over references.
    let mut live: BTreeSet<String> = BTreeSet::new();
    let mut queue: Vec<String> = roots.iter().filter_map(|r| hash_part(r).map(str::to_string)).collect();
    while let Some(h) = queue.pop() {
        if !live.insert(h.clone()) {
            continue;
        }
        match load_narinfo(site, &h)? {
            Some(info) => {
                for r in &info.references {
                    if let Some(rh) = r.get(..32) {
                        queue.push(rh.to_string());
                    }
                }
            }
            None => {
                // A named path with no narinfo means the site is broken; an old history entry
                // whose files are already gone is just dropped.
                if named.iter().any(|n| hash_part(n) == Some(h.as_str())) {
                    return Err(Error::Mismatch(format!("the live catalog names {h} but the cache has no narinfo for it")));
                }
            }
        }
    }

    let mut report = PruneReport { kept_paths: live.len(), ..Default::default() };
    let cache = site.join("cache");
    let mut keep_nars: BTreeSet<PathBuf> = BTreeSet::new();
    if let Ok(rd) = std::fs::read_dir(&cache) {
        for f in rd {
            let p = f?.path();
            if p.extension().and_then(|e| e.to_str()) != Some("narinfo") {
                continue;
            }
            let h = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            if live.contains(&h) {
                let info = NarInfo::parse(&std::fs::read_to_string(&p)?)?;
                keep_nars.insert(cache.join(util::safe_relative(&info.url)?));
            } else {
                std::fs::remove_file(&p)?;
                report.removed_narinfos += 1;
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(cache.join("nar")) {
        for f in rd {
            let p = f?.path();
            if !keep_nars.contains(&p) {
                std::fs::remove_file(&p)?;
                report.removed_nars += 1;
            }
        }
    }

    history.entries = history
        .entries
        .iter()
        .enumerate()
        .filter(|(i, _)| keep_idx.contains(i))
        .map(|(_, h)| h.clone())
        .collect();
    history.write(site)?;

    report.site_bytes = util::dir_size(site)?;
    if report.site_bytes > max_bytes {
        return Err(Error::TooLarge { bytes: report.site_bytes, max: max_bytes });
    }
    Ok(report)
}

// ---------------------------------------------------------------- verify a site

#[derive(Debug, Default)]
pub struct SiteReport {
    pub catalogs: Vec<(String, u64)>,
    pub store_paths: usize,
    pub apps_index: Option<u64>,
}

/// Verify a whole site as a client plus Nix would: catalog signatures and rules, then for every
/// entry its narinfo, the narinfo signature by a trusted cache key, the narHash and size, the
/// nar file's hash, and the same for every reference, transitively.
pub fn verify_site(site: &Path, catalog_keys: &KeyList, cache_keys: &[NixPublicKey], now: i64) -> Result<SiteReport> {
    let info_file = site.join("cache/nix-cache-info");
    let got = std::fs::read_to_string(&info_file).map_err(|e| Error::Mismatch(format!("cache/nix-cache-info: {e}")))?;
    if got != NIX_CACHE_INFO {
        return Err(Error::Mismatch("cache/nix-cache-info is not the pinned three lines".into()));
    }

    let mut report = SiteReport::default();
    let mut checked: BTreeSet<String> = BTreeSet::new();
    let mut files: Vec<PathBuf> = Vec::new();
    for f in std::fs::read_dir(site.join("catalog"))? {
        let p = f?.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            files.push(p);
        }
    }
    files.sort();
    if files.is_empty() {
        return Err(Error::Mismatch("the site has no catalog/<channel>.json".into()));
    }
    for p in files {
        let bytes = std::fs::read(&p)?;
        let sig = std::fs::read(sig_path(&p)).map_err(|e| Error::Mismatch(format!("{}: no .sig ({e})", p.display())))?;
        let cat = verify::verify_catalog(&bytes, &sig, catalog_keys, None::<Cached<'_>>, Options::at(now))?.value;
        let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        report.catalogs.push((name, cat.sequence));
        for e in &cat.plugins {
            let h = hash_part(&e.store_path).ok_or_else(|| Error::Mismatch(format!("{}: bad storePath", e.id)))?;
            let info = load_narinfo(site, h)?.ok_or_else(|| Error::Mismatch(format!("{}: cache has no narinfo for {}", e.id, e.store_path)))?;
            if info.store_path != e.store_path || nix32::to_sri(&info.nar_hash)? != e.nar_hash || info.nar_size != e.size_bytes {
                return Err(Error::Mismatch(format!("{}: the narinfo does not match the catalog entry", e.id)));
            }
            check_closure(site, h, cache_keys, &mut checked)?;
        }
    }
    report.store_paths = checked.len();

    let idx = site.join("apps/index.json.zst");
    if idx.is_file() {
        let bytes = std::fs::read(&idx)?;
        let sig = std::fs::read(sig_path(&idx))?;
        let v = verify::verify_apps_index(&bytes, &sig, catalog_keys, None, 512 << 20)?;
        report.apps_index = Some(v.value.sequence);
    }
    Ok(report)
}

fn check_closure(site: &Path, hash: &str, cache_keys: &[NixPublicKey], seen: &mut BTreeSet<String>) -> Result<()> {
    let mut queue = vec![hash.to_string()];
    while let Some(h) = queue.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let info = load_narinfo(site, &h)?.ok_or_else(|| Error::Mismatch(format!("cache has no narinfo for {h}")))?;
        if info.hash_part() != Some(h.as_str()) {
            return Err(Error::Mismatch(format!("narinfo {h} names {}", info.store_path)));
        }
        if !cache_keys.iter().any(|k| k.verifies(&info)) {
            return Err(Error::Mismatch(format!("{}: no valid signature by a trusted cache key", info.store_path)));
        }
        let url = util::safe_relative(&info.url)?;
        let file = site.join("cache").join(url);
        let (digest, len) = util::sha256_file(&file).map_err(|e| Error::Mismatch(format!("{}: nar file: {e}", info.store_path)))?;
        match (&info.file_hash, info.file_size) {
            (Some(fh), Some(fs)) => {
                if *fh != nix32::narinfo_sha256(&digest) || fs != len {
                    return Err(Error::Mismatch(format!("{}: nar file does not match FileHash/FileSize", info.store_path)));
                }
            }
            _ => return Err(Error::Mismatch(format!("{}: narinfo lacks FileHash or FileSize", info.store_path))),
        }
        if info.compression.as_deref() != Some("zstd") {
            return Err(Error::Mismatch(format!("{}: nars are served zstd-compressed", info.store_path)));
        }
        // The decompressed NAR must match NarHash/NarSize.
        let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
        let mut total = 0u64;
        {
            use sha2::Digest;
            use std::io::Read;
            let mut dec = zstd::stream::Decoder::new(std::fs::File::open(&file)?)?;
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let n = dec.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                total += n as u64;
            }
        }
        let nar_digest: [u8; 32] = sha2::Digest::finalize(hasher).into();
        if nix32::narinfo_sha256(&nar_digest) != info.nar_hash || total != info.nar_size {
            return Err(Error::Mismatch(format!("{}: nar does not match NarHash/NarSize", info.store_path)));
        }
        for r in &info.references {
            if let Some(rh) = r.get(..32) {
                queue.push(rh.to_string());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- apps index

/// Write `apps/index.json.zst` and `.sig` into `out`. Returns `None` when the live index is
/// already for this nixpkgs revision and `force` is false.
pub fn write_apps_index(
    packages: &[u8],
    brotli: bool,
    rev: &str,
    out: &Path,
    key: &PrivateKey,
    now: i64,
    force: bool,
) -> Result<Option<u64>> {
    let target = out.join("apps/index.json.zst");
    let mut sequence = 1;
    if let Ok(existing) = std::fs::read(&target) {
        let json = apps::decompress(&existing, 512 << 20)?;
        let live = crate::types::AppsIndex::deserialize(&json)?;
        if live.nixpkgs_rev == rev && !force {
            return Ok(None);
        }
        sequence = live.sequence + 1;
    }
    let json = apps::read_packages(packages, brotli)?;
    let index = apps::trim(&json, rev, sequence, now)?;
    let compressed = apps::compress(&index.to_bytes())?;
    let sig = sign::sign(&compressed, key);
    util::write_file(&target, &compressed)?;
    util::write_file(&sig_path(&target), sig.as_bytes())?;
    Ok(Some(sequence))
}
