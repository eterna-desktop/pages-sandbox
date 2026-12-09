use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use eterna_catalog::build::{self, BuildRecord};
use eterna_catalog::keys::{KeyList, PrivateKey};
use eterna_catalog::narinfo::NixPublicKey;
use eterna_catalog::promote::PromoteConfig;
use eterna_catalog::site::{self, GenParams};
use eterna_catalog::submission::{CatalogRepo, Manifest};
use eterna_catalog::types::{Catalog, Featured};
use eterna_catalog::{Error, Result, sign, timefmt};

/// Build, sign and verify the Eterna plugin catalog, cache and app index.
///
/// One implementation of the formats in docs/plugins/hosting.md, shared with the client.
/// Private keys are read from files and never printed.
#[derive(Parser)]
#[command(name = "eterna-catalog", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate a catalog signing key. Writes the private key file (mode 600, refuses to
    /// overwrite) and prints the public key-list entry as JSON.
    Keygen {
        /// Key id, for example eterna-catalog-1.
        #[arg(long)]
        id: String,
        /// Where to write the private key file.
        #[arg(long)]
        out: PathBuf,
    },
    /// Sign a file's exact bytes; writes <file>.sig next to it.
    Sign {
        file: PathBuf,
        #[arg(long)]
        key: PathBuf,
    },
    /// Check plugins/*.toml and channels/*.toml of a catalog repository. With --manifest-dir,
    /// also check each submission against <dir>/<id>.json (a built eterna-plugin.json).
    Validate {
        repo: PathBuf,
        #[arg(long)]
        manifest_dir: Option<PathBuf>,
        /// Accept `flake` in a submission (local sites and tests). Never set in a workflow.
        #[arg(long)]
        allow_local: bool,
    },
    /// Check a plugin directory's eterna-plugin.json and the files it names (what
    /// mkEternaPlugin runs at build time). Prints every problem with its field.
    CheckPlugin { dir: PathBuf },
    /// Build every submission of a channel with Nix and write <out>/record.json and the
    /// closures as an uncompressed file:// cache in <out>/closures.
    Build {
        repo: PathBuf,
        #[arg(long)]
        channel: String,
        #[arg(long)]
        out: PathBuf,
        /// The live catalog, to refuse a changed rev with an unchanged version.
        #[arg(long)]
        previous: Option<PathBuf>,
    },
    /// Re-hash every nar in a build directory against its narinfo and the build record.
    VerifyBuild { dir: PathBuf },
    /// Write catalog/<channel>.json and .sig into a site from a build directory's record.
    GenCatalog {
        /// The build directory (holds record.json).
        dir: PathBuf,
        /// The site directory to write into.
        #[arg(long)]
        site: PathBuf,
        #[arg(long)]
        channel: String,
        /// Defaults to the live sequence + 1 (1 for a new channel). Must be higher than the live one.
        #[arg(long)]
        sequence: Option<u64>,
        /// RFC 3339 UTC (2027-01-06T12:00:00Z) or +<n>d from --generated.
        #[arg(long, default_value = "+30d")]
        expires: String,
        /// RFC 3339 UTC; defaults to now.
        #[arg(long)]
        generated: Option<String>,
        /// featured.json, { "hero": null, "shelves": [] } by default.
        #[arg(long)]
        featured: Option<PathBuf>,
        #[arg(long)]
        key: PathBuf,
    },
    /// Print the store paths of a build record, one per line (for nix copy).
    Paths { dir: PathBuf },
    /// Keep the newest --keep versions per plugin per channel plus whatever the live catalogs
    /// name, delete the rest of the cache, fail if the site is still over --max-bytes.
    Prune {
        site: PathBuf,
        #[arg(long, default_value_t = 3)]
        keep: usize,
        #[arg(long, default_value_t = 900_000_000)]
        max_bytes: u64,
    },
    /// Trim a nixpkgs packages.json(.br) to the app index, compress with zstd and sign it.
    AppsIndex {
        packages: PathBuf,
        /// The 40-hex nixpkgs revision the packages file came from.
        #[arg(long)]
        rev: String,
        #[arg(long)]
        key: PathBuf,
        /// Site directory; writes apps/index.json.zst and .sig.
        #[arg(long)]
        out: PathBuf,
        /// Rewrite even if the live index already has this rev.
        #[arg(long)]
        force: bool,
    },
    /// Parse a `.promote.toml` strictly and print its settings as `key<TAB>value` lines.
    /// Fails on an unknown key, a missing `format`, or a denylist that drops a recorded entry.
    PromoteCheck { config: PathBuf },
    /// Verify a site: catalog signatures and rules, narinfo signatures, hashes, references.
    Verify {
        site: PathBuf,
        /// A key list JSON (see hosting.md section 4). Repeatable.
        #[arg(long, required = true)]
        catalog_key: Vec<PathBuf>,
        /// A Nix public key file (<name>:<base64>). Repeatable.
        #[arg(long, required = true)]
        cache_key: Vec<PathBuf>,
        /// Treat this as the current time, RFC 3339 UTC. Defaults to now.
        #[arg(long)]
        now: Option<String>,
    },
}

fn parse_time(field: &str, s: &str) -> Result<i64> {
    timefmt::parse(field, s)
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Keygen { id, out } => {
            let key = PrivateKey::generate(&id)?;
            key.write_new(&out)?;
            println!("{}", serde_json::to_string_pretty(&key.public_entry()).expect("entry serialises"));
        }
        Command::Sign { file, key } => {
            let key = PrivateKey::read(&key)?;
            let bytes = std::fs::read(&file)?;
            let mut sig_path = file.clone().into_os_string();
            sig_path.push(".sig");
            std::fs::write(&sig_path, sign::sign(&bytes, &key))?;
            println!("wrote {}", PathBuf::from(sig_path).display());
        }
        Command::CheckPlugin { dir } => match eterna_catalog::manifest::check_dir(&dir) {
            Ok(c) => println!("ok: {} {} (api {})", c.id, c.version, c.api_version),
            Err(problems) => {
                for p in &problems {
                    eprintln!("{}: {p}", dir.join("eterna-plugin.json").display());
                }
                return Err(Error::Submission(format!("{} problem(s) in the manifest", problems.len())));
            }
        },
        Command::Validate { repo, manifest_dir, allow_local } => {
            let cat = CatalogRepo::load(&repo)?;
            if !allow_local {
                cat.check_real()?;
            }
            if let Some(dir) = manifest_dir {
                for s in &cat.submissions {
                    let path = dir.join(format!("{}.json", s.id));
                    let bytes = std::fs::read(&path)
                        .map_err(|e| Error::Submission(format!("{}: no manifest at {} ({e})", s.id, path.display())))?;
                    Manifest::parse(&bytes)?.check_against(s)?;
                }
            }
            println!("ok: {} submissions, {} channels", cat.submissions.len(), cat.channels.len());
        }
        Command::Build { repo, channel, out, previous } => {
            let previous = match previous {
                Some(p) => Some(Catalog::deserialize(&std::fs::read(p)?)?),
                None => None,
            };
            let rec = build::build(&repo, &channel, &out, previous.as_ref())?;
            println!("built {} plugins for channel {channel}", rec.entries.len());
        }
        Command::VerifyBuild { dir } => {
            let n = build::verify_build(&dir)?;
            println!("ok: {n} store paths match their narinfo and the build record");
        }
        Command::GenCatalog { dir, site, channel, sequence, expires, generated, featured, key } => {
            let key = PrivateKey::read(&key)?;
            let generated = match generated {
                Some(g) => parse_time("generated", &g)?,
                None => timefmt::now(),
            };
            let expires = match expires.strip_prefix('+').and_then(|d| d.strip_suffix('d')) {
                Some(n) => {
                    generated + n.parse::<i64>().map_err(|_| Error::field("expires", "expected +<n>d"))? * timefmt::DAY
                }
                None => parse_time("expires", &expires)?,
            };
            let featured: Featured = match featured {
                Some(f) => serde_json::from_slice(&std::fs::read(f)?).map_err(|e| Error::Parse(format!("featured: {e}")))?,
                None => Featured::default(),
            };
            let cat = site::gen_catalog(&GenParams {
                record_dir: &dir,
                site: &site,
                channel: &channel,
                sequence,
                generated,
                expires,
                featured,
                key: &key,
            })?;
            println!("wrote {channel} catalog, sequence {}, {} plugins", cat.sequence, cat.plugins.len());
        }
        Command::Paths { dir } => {
            for e in BuildRecord::read(&dir)?.entries {
                println!("{}", e.store_path);
            }
        }
        Command::Prune { site, keep, max_bytes } => {
            let r = site::prune(&site, keep, max_bytes)?;
            println!(
                "kept {} store paths, removed {} narinfos and {} nars, site is {} bytes",
                r.kept_paths, r.removed_narinfos, r.removed_nars, r.site_bytes
            );
        }
        Command::AppsIndex { packages, rev, key, out, force } => {
            let key = PrivateKey::read(&key)?;
            let bytes = std::fs::read(&packages)?;
            let brotli = packages.extension().and_then(|e| e.to_str()) == Some("br");
            match site::write_apps_index(&bytes, brotli, &rev, &out, &key, timefmt::now(), force)? {
                Some(seq) => println!("wrote apps index, sequence {seq}"),
                None => println!("unchanged: the live index is already for {rev}"),
            }
        }
        Command::PromoteCheck { config } => {
            let cfg = PromoteConfig::parse(&std::fs::read_to_string(&config)?)?;
            print!("{}", cfg.to_lines());
        }
        Command::Verify { site, catalog_key, cache_key, now } => {
            let mut keys = Vec::new();
            for p in &catalog_key {
                keys.extend(KeyList::parse(&std::fs::read(p)?)?.keys);
            }
            let list = KeyList::from_entries(keys)?;
            let mut nix_keys = Vec::new();
            for p in &cache_key {
                nix_keys.push(NixPublicKey::parse(&std::fs::read_to_string(p)?)?);
            }
            let now = match now {
                Some(n) => parse_time("now", &n)?,
                None => timefmt::now(),
            };
            let r = site::verify_site(&site, &list, &nix_keys, now)?;
            for (c, s) in &r.catalogs {
                println!("catalog {c}: sequence {s}");
            }
            println!("ok: {} store paths verified", r.store_paths);
            if let Some(s) = r.apps_index {
                println!("apps index: sequence {s}");
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("eterna-catalog: {e}");
            ExitCode::FAILURE
        }
    }
}
