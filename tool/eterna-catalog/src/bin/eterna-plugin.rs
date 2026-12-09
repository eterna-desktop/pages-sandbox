//! The plugin author's tool (07-plugins/05 dev mode, until `eterna plugin` exists).
//!
//!   eterna-plugin new <dir> [--id a.b] [--name N] [--runtime qml|rust]
//!   eterna-plugin check <dir>
//!   eterna-plugin link <dir>      eterna-plugin unlink <id>
//!   eterna-plugin dev <dir>       link, rebuild on Rust or TypeScript changes, reload on save
//!   eterna-plugin build <dir>     the packaged build, as the catalog builds it
//!
//! A linked plugin is a symlink in `$XDG_DATA_HOME/eterna/plugins/<id>`; the shell loads those
//! before installed and preinstalled plugins, so a linked copy replaces an installed one.
//! Changes reach the shell through `$XDG_STATE_HOME/eterna/plugins.changed` (PluginRegistry.qml
//! watches it); no Nix build is in the loop.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime};

use clap::{Parser, Subcommand};

use eterna_catalog::client;
use eterna_catalog::manifest::{self, Checked};

#[derive(Parser)]
#[command(name = "eterna-plugin", version, about = "Create, check, link and develop Eterna plugins")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a plugin from a template.
    New {
        dir: PathBuf,
        /// Plugin id, lower-case and dotted (default: local.<dir name>).
        #[arg(long)]
        id: Option<String>,
        /// Display name (default: the dir name, capitalised).
        #[arg(long)]
        name: Option<String>,
        /// `qml` (a companion only) or `rust` (a companion and a Rust service).
        #[arg(long, default_value = "qml")]
        runtime: String,
        #[arg(long, default_value = "")]
        author: String,
    },
    /// Check eterna-plugin.json and the files it names.
    Check { dir: PathBuf },
    /// Load a working directory into the shell (replaces an installed plugin with the same id).
    Link { dir: PathBuf },
    /// Stop loading a linked plugin.
    Unlink { id: String },
    /// Link, then watch: Rust or TypeScript changes rebuild the service, every change reloads
    /// the shell. A failed build prints its errors and keeps the running version.
    /// Ctrl+C stops watching; the plugin stays linked until `eterna-plugin unlink`.
    Dev {
        dir: PathBuf,
        /// Poll interval in milliseconds.
        #[arg(long, default_value_t = 200)]
        interval: u64,
    },
    /// `nix build` the plugin's flake with the SDK input pointed at this Eterna's SDK.
    Build {
        dir: PathBuf,
        /// The SDK flake to use for the `eterna-sdk` input (default: the one this tool came from).
        #[arg(long)]
        sdk: Option<String>,
    },
}

type Fail = String;

fn template(runtime: &str) -> Result<Vec<(&'static str, &'static str)>, Fail> {
    let common_qml = [
        ("eterna-plugin.json", include_str!("../../templates/qml/eterna-plugin.json")),
        ("ui/Companion.qml", include_str!("../../templates/qml/ui/Companion.qml")),
        ("flake.nix", include_str!("../../templates/qml/flake.nix")),
        (".gitignore", include_str!("../../templates/qml/gitignore")),
        ("README.md", include_str!("../../templates/qml/README.md")),
    ];
    match runtime {
        "qml" => Ok(common_qml.to_vec()),
        "rust" => Ok(vec![
            ("eterna-plugin.json", include_str!("../../templates/rust/eterna-plugin.json")),
            ("ui/Companion.qml", include_str!("../../templates/rust/ui/Companion.qml")),
            ("flake.nix", include_str!("../../templates/rust/flake.nix")),
            (".gitignore", include_str!("../../templates/rust/gitignore")),
            ("README.md", include_str!("../../templates/rust/README.md")),
            ("Cargo.toml", include_str!("../../templates/rust/Cargo.toml")),
            ("Cargo.lock", include_str!("../../templates/rust/Cargo.lock")),
            ("src/main.rs", include_str!("../../templates/rust/src/main.rs")),
        ]),
        _ => Err(format!("unknown runtime `{runtime}` (qml or rust)")),
    }
}

fn checked(dir: &Path) -> Result<Checked, Fail> {
    manifest::check_dir(dir).map_err(|p| {
        let lines: Vec<String> = p.iter().map(|x| format!("  {x}")).collect();
        format!("{}/eterna-plugin.json:\n{}", dir.display(), lines.join("\n"))
    })
}

fn new(dir: &Path, id: Option<String>, name: Option<String>, runtime: &str, author: &str) -> Result<(), Fail> {
    if dir.exists() && std::fs::read_dir(dir).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return Err(format!("{} exists and is not empty", dir.display()));
    }
    let base = dir.file_name().and_then(|s| s.to_str()).ok_or("the directory needs a name")?.to_lowercase();
    let slug: String = base.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let id = id.unwrap_or_else(|| format!("local.{slug}"));
    if !manifest::valid_id(&id) {
        return Err(format!("`{id}` is not a plugin id: lower-case and dotted, like `you.{slug}`"));
    }
    let name = name.unwrap_or_else(|| {
        let mut c = base.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    });
    let crate_name = format!("{}-service", slug.trim_matches('-'));
    let author = if author.is_empty() { std::env::var("USER").unwrap_or_default() } else { author.to_string() };
    for (rel, text) in template(runtime)? {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().expect("has a parent")).map_err(|e| e.to_string())?;
        let text = text.replace("@ID@", &id).replace("@NAME@", &name).replace("@CRATE@", &crate_name).replace("@AUTHOR@", &author);
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    println!("created {} ({id}, {runtime})", dir.display());
    println!("next: eterna-plugin dev {}", dir.display());
    Ok(())
}

fn link(dir: &Path) -> Result<Checked, Fail> {
    let dir = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let c = checked(&dir)?;
    let links = client::dev_links_dir();
    std::fs::create_dir_all(&links).map_err(|e| e.to_string())?;
    let at = links.join(&c.id);
    match std::fs::symlink_metadata(&at) {
        Ok(m) if m.file_type().is_symlink() => std::fs::remove_file(&at).map_err(|e| e.to_string())?,
        Ok(_) => return Err(format!("{} exists and is not a link; move it away first", at.display())),
        Err(_) => {}
    }
    std::os::unix::fs::symlink(&dir, &at).map_err(|e| e.to_string())?;
    client::touch_stamp("dev");
    println!("linked {} -> {}", c.id, dir.display());
    Ok(c)
}

fn unlink(id: &str) -> Result<(), Fail> {
    let at = client::dev_links_dir().join(id);
    match std::fs::symlink_metadata(&at) {
        Ok(m) if m.file_type().is_symlink() => {
            std::fs::remove_file(&at).map_err(|e| e.to_string())?;
            client::touch_stamp("dev");
            println!("unlinked {id}");
            Ok(())
        }
        Ok(_) => Err(format!("{} is not a link made by eterna-plugin", at.display())),
        Err(_) => Err(format!("{id} is not linked")),
    }
}

/// How the service is built in place, if it has one: the plugin's own `scripts/build.sh`, or
/// `cargo build --release` with the binary copied to `service.command`.
fn build_service(dir: &Path, c: &Checked) -> Result<bool, Fail> {
    let script = dir.join("scripts/build.sh");
    let status = if script.is_file() {
        Command::new("bash").arg(&script).current_dir(dir).status()
    } else if dir.join("Cargo.toml").is_file() && c.service.is_some() {
        Command::new("cargo").args(["build", "--release"]).current_dir(dir).status()
    } else {
        return Ok(false);
    };
    let status = status.map_err(|e| format!("could not start the build: {e}"))?;
    if !status.success() {
        return Err("the build failed; the running version stays".into());
    }
    if !script.is_file() {
        let service = c.service.as_deref().expect("checked above");
        let bin = Path::new(service).file_name().and_then(|s| s.to_str()).unwrap_or(service);
        let built = dir.join("target/release").join(bin);
        let dest = dir.join(service);
        std::fs::create_dir_all(dest.parent().expect("has a parent")).map_err(|e| e.to_string())?;
        // A running service keeps the executable it started with.
        let staged = dest.with_extension("new");
        std::fs::copy(&built, &staged).map_err(|e| format!("{}: {e} (does Cargo.toml build a binary named {bin}?)", built.display()))?;
        std::fs::rename(&staged, &dest).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (SystemTime, u64)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || ["target", "result", "node_modules"].contains(&name.as_ref()) || name.starts_with("result-") {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                stack.push(e.path());
            } else if let Ok(t) = m.modified() {
                out.insert(e.path(), (t, m.len()));
            }
        }
    }
    out
}

fn needs_build(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()), Some("rs" | "ts" | "toml" | "lock")) || p.file_name().is_some_and(|n| n == "tsconfig.json")
}

fn dev(dir: &Path, interval: u64) -> Result<(), Fail> {
    let dir = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let c = checked(&dir)?;
    match build_service(&dir, &c) {
        Ok(true) => println!("built the service"),
        Ok(false) => {}
        Err(e) => eprintln!("{e}"),
    }
    let c = link(&dir)?;
    println!("watching {} (Ctrl+C stops; `eterna-plugin unlink {}` removes it)", dir.display(), c.id);
    let mut seen = snapshot(&dir);
    loop {
        std::thread::sleep(Duration::from_millis(interval));
        let now = snapshot(&dir);
        if now == seen {
            continue;
        }
        let started = Instant::now();
        let changed: Vec<PathBuf> = now
            .iter()
            .filter(|(p, v)| seen.get(*p) != Some(v))
            .map(|(p, _)| p.clone())
            .chain(seen.keys().filter(|p| !now.contains_key(*p)).cloned())
            .collect();
        let shown: Vec<String> = changed.iter().take(3).map(|p| p.strip_prefix(&dir).unwrap_or(p).display().to_string()).collect();
        println!("changed: {}{}", shown.join(", "), if changed.len() > 3 { " …" } else { "" });
        let c = match checked(&dir) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{e}\nnot reloading until the manifest is fixed");
                seen = now;
                continue;
            }
        };
        if changed.iter().any(|p| needs_build(p)) {
            match build_service(&dir, &c) {
                Ok(_) => println!("rebuilt in {} ms", started.elapsed().as_millis()),
                Err(e) => {
                    eprintln!("{e}");
                    seen = snapshot(&dir);
                    continue;
                }
            }
        }
        // The build writes outputs inside the directory; those are not changes of their own.
        seen = snapshot(&dir);
        client::touch_stamp("dev");
        println!("reload requested {} ms after the change", started.elapsed().as_millis());
    }
}

fn build(dir: &Path, sdk: Option<String>) -> Result<(), Fail> {
    let dir = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    checked(&dir)?;
    let sdk = sdk
        .or_else(|| std::env::var("ETERNA_SDK").ok())
        .or_else(|| option_env!("ETERNA_SDK").map(|p| format!("path:{p}")))
        .ok_or("no SDK known: pass --sdk <flake> (for example path:<eterna checkout>/crates/eterna-catalog)")?;
    let status = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes", "build", "--print-out-paths", "--override-input", "eterna-sdk", &sdk])
        .arg(format!("{}#default", dir.display()))
        .current_dir(&dir)
        .status()
        .map_err(|e| format!("nix: {e}"))?;
    if status.success() { Ok(()) } else { Err("nix build failed".into()) }
}

fn main() -> ExitCode {
    let r = match Cli::parse().command {
        Cmd::New { dir, id, name, runtime, author } => new(&dir, id, name, &runtime, &author),
        Cmd::Check { dir } => checked(&dir).map(|c| println!("ok: {} {} ({} permission(s))", c.id, c.version, c.permissions.len())),
        Cmd::Link { dir } => link(&dir).map(|_| ()),
        Cmd::Unlink { id } => unlink(&id),
        Cmd::Dev { dir, interval } => dev(&dir, interval),
        Cmd::Build { dir, sdk } => build(&dir, sdk),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("eterna-plugin: {e}");
            ExitCode::FAILURE
        }
    }
}
