//! The store client's command line: what `eternad`'s store service and installer do, runnable
//! on its own (07-plugins/08, 06). Reads `/etc/eterna/store.json`, keeps a verified cache, and
//! installs by substitution only. Every refusal says why and leaves the cache and profile alone.
//!
//! `serve` is the store service the shell talks to (JSON lines, `eterna_catalog::service`);
//! `call <method> [params]` runs one of its methods and prints the JSON answer.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use eterna_catalog::client::{self, CurlFetch, Settings, Status, Store};
use eterna_catalog::service::{Service, error_kind};
use eterna_catalog::{Error, Result, timefmt};

#[derive(Parser)]
#[command(name = "eterna-store", version)]
struct Cli {
    /// The system's store settings.
    #[arg(long, default_value = "/etc/eterna/store.json")]
    settings: PathBuf,
    /// Where the verified catalog is cached. Default: $XDG_CACHE_HOME/eterna/store.
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// The Nix profile plugins install into. Default: $XDG_STATE_HOME/eterna/eterna-plugins.
    #[arg(long)]
    profile: Option<PathBuf>,
    /// The Nix profile nixpkgs apps install into. Default: $XDG_STATE_HOME/eterna/eterna-apps.
    #[arg(long)]
    apps_profile: Option<PathBuf>,
    /// Treat this as the current time (RFC 3339 UTC), for tests.
    #[arg(long)]
    now: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch and verify the catalog (and the app index). A refused download keeps the previous cache.
    Refresh,
    /// What the last refresh did.
    Status,
    /// The plugins in the cached catalog, and whether it is stale.
    List,
    /// The installed plugins, with the versions a rollback can return to.
    Installed,
    /// Installed plugins the catalog has a newer version of.
    Updates,
    /// Install or update a plugin from the cached, verified catalog (substitute only, never a build).
    Install {
        id: String,
        /// Refresh first.
        #[arg(long)]
        refresh: bool,
    },
    /// Same as install: the catalog's version replaces the installed one.
    Update { id: String },
    /// With an id, put that plugin back to the version it was updated from; without, return
    /// the whole plugin profile to its previous generation.
    Rollback { id: Option<String> },
    /// Remove a plugin from the profile.
    Uninstall { id: String },
    /// Search the nixpkgs app index.
    AppsSearch {
        query: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Install a nixpkgs app from the verified index (at the index's revision, substitute only).
    AppsInstall {
        attr: String,
        /// Confirm an unfree or insecure package.
        #[arg(long)]
        confirmed: bool,
    },
    /// Serve the store methods as JSON lines on stdin and stdout (what the shell runs).
    Serve,
    /// Run one service method and print its JSON answer, for scripts and tests.
    Call {
        method: String,
        /// The params object, as JSON.
        #[arg(default_value = "{}")]
        params: String,
    },
}

fn service(cli: &Cli, now: Option<i64>) -> Service {
    let cache = cli.cache_dir.clone().unwrap_or_else(|| client::xdg("XDG_CACHE_HOME", ".cache").join("eterna/store"));
    let profile = cli.profile.clone().unwrap_or_else(client::default_profile);
    let apps = cli.apps_profile.clone().unwrap_or_else(client::default_apps_profile);
    let mut s = Service::new(&cli.settings, cache, profile, apps);
    s.now = now;
    s
}

fn print_progress(event: &str, data: Value) {
    if event.ends_with(".progress") {
        match (data.get("bytes").and_then(Value::as_u64), data.get("total").and_then(Value::as_u64)) {
            (Some(b), Some(t)) if t > 0 => eprintln!("  {} {b}/{t} bytes", data["status"].as_str().unwrap_or("")),
            _ => {}
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let now = match &cli.now {
        Some(n) => Some(timefmt::parse("now", n)?),
        None => None,
    };
    match &cli.command {
        Command::Serve => {
            let mut svc = service(&cli, now);
            let stdin = std::io::stdin();
            let mut stdout = std::io::stdout();
            svc.serve(stdin.lock(), &mut stdout)?;
            return Ok(());
        }
        Command::Call { method, params } => {
            let params: Value = serde_json::from_str(params).map_err(|e| Error::Parse(format!("params: {e}")))?;
            let mut svc = service(&cli, now);
            let r = svc.handle(method, &params, &mut |e, d| println!("{}", json!({ "event": e, "data": d })))?;
            println!("{}", serde_json::to_string_pretty(&r).expect("serialises"));
            return Ok(());
        }
        _ => {}
    }
    let profile = cli.profile.clone().unwrap_or_else(client::default_profile);
    let now = now.unwrap_or_else(timefmt::now);
    match &cli.command {
        Command::Installed => {
            for i in client::installed(&profile) {
                println!("{}\t{}\t{}{}", i.id, i.version, i.store_path, if i.previous.is_empty() { String::new() } else { format!("\tprevious {}", i.previous.join(",")) });
            }
            return Ok(());
        }
        Command::Rollback { id: None } => {
            client::rollback(&profile)?;
            println!("rolled the plugin profile back");
            return Ok(());
        }
        Command::Rollback { id: Some(id) } => {
            let p = client::rollback_plugin(id, &profile, &mut |_| {})?;
            println!("rolled {id} back to {}", p.version);
            return Ok(());
        }
        Command::Uninstall { id } => {
            client::uninstall(id, &profile)?;
            println!("removed {id}");
            return Ok(());
        }
        _ => {}
    }
    let settings = Settings::read(&cli.settings)?;
    let cache = cli.cache_dir.clone().unwrap_or_else(|| client::xdg("XDG_CACHE_HOME", ".cache").join("eterna/store"));
    let store = Store::new(settings, cache, CurlFetch);
    match &cli.command {
        Command::Refresh => {
            let r = store.refresh(now)?;
            println!("catalog {} sequence {} from {}{}", store.settings.channel, r.sequence, r.source, if r.changed { "" } else { " (unchanged)" });
            match store.refresh_apps() {
                Ok(Some(a)) => println!("apps index sequence {}{}", a.sequence, if a.changed { "" } else { " (unchanged)" }),
                Ok(None) => println!("no apps index on this site"),
                Err(e) => println!("apps index refused: {e}"),
            }
        }
        Command::Status => match store.status() {
            Status::NeverRefreshed => println!("never refreshed"),
            Status::Ok { sequence, source, at } => println!("ok at {at}: sequence {sequence} from {source}"),
            Status::Failed { error, at } => println!("failed at {at}: {error}"),
        },
        Command::List => {
            let (cat, stale) = store.catalog(now)?;
            println!("sequence {} expires {}{}", cat.sequence, cat.expires, if stale { " STALE" } else { "" });
            for e in &cat.plugins {
                println!("{}\t{}\t{}\t{}", e.id, e.version, e.tier_name(), e.store_path);
            }
        }
        Command::Updates => {
            let (cat, _) = store.catalog(now)?;
            for i in client::installed(&profile) {
                if let Some(e) = cat.plugins.iter().find(|e| e.id == i.id) {
                    if eterna_catalog::manifest::compare_versions(&e.version, &i.version) == std::cmp::Ordering::Greater {
                        println!("{}\t{} -> {}", i.id, i.version, e.version);
                    }
                }
            }
        }
        Command::Install { id, refresh } => {
            if *refresh {
                store.refresh(now)?;
            }
            let entry = store.resolve(id, now)?;
            if let Some(why) = client::incompatible(&entry, client::running_eterna(std::path::Path::new("/etc/eterna/release.json")).as_deref()) {
                return Err(Error::Submission(why));
            }
            client::install_with(&entry, &profile, &mut |p| print_progress("plugins.progress", serde_json::to_value(&p).unwrap_or_default()))?;
            println!("installed {} {} ({})", entry.id, entry.version, entry.store_path);
        }
        Command::Update { id } => {
            let entry = store.resolve(id, now)?;
            client::install_with(&entry, &profile, &mut |_| {})?;
            println!("installed {} {} ({})", entry.id, entry.version, entry.store_path);
        }
        Command::AppsSearch { query, limit } => {
            let index = store.apps_index()?.ok_or_else(|| Error::Network("no app index cached: refresh first".into()))?;
            for a in client::search_apps(&index, query, *limit) {
                println!("{}\t{}\t{}{}", a.attr, a.version, a.description, if a.unfree { "\t(unfree)" } else { "" });
            }
        }
        Command::AppsInstall { attr, confirmed } => {
            let index = store.apps_index()?.ok_or_else(|| Error::Network("no app index cached: refresh first".into()))?;
            let apps = cli.apps_profile.clone().unwrap_or_else(client::default_apps_profile);
            client::install_app(&index, attr, *confirmed, &apps, &mut |p| print_progress("apps.progress", serde_json::to_value(&p).unwrap_or_default()))?;
            println!("installed {attr} from nixpkgs {}", index.nixpkgs_rev);
        }
        _ => unreachable!("handled above"),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("eterna-store: {e} [{}]", error_kind(&e));
            ExitCode::FAILURE
        }
    }
}
