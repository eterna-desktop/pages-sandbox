//! The store service: the `store.*`, `plugins.*` and `apps.*` methods of 07-plugins/06 and 08,
//! answered over JSON lines (`eterna-store serve`).
//!
//! `eternad` and its bus do not exist yet. Until they do, the shell starts this as a child
//! process and talks to it exactly as it talks to a plugin's service (PluginHost.qml): one
//! request per line, `{ "id", "method", "params" }`, answered by `{ "id", "result" }` or
//! `{ "id", "error", "errorKind" }`, with events as `{ "event", "data" }`. The method names and
//! shapes are the bus's, so the daemon can host this module unchanged.
//!
//! Requests are handled one at a time: a second install waits for the first, and nothing
//! changes the profile concurrently.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::client::{self, CurlFetch, Settings, Status, Store};
use crate::error::{Error, Result};
use crate::manifest::compare_versions;
use crate::timefmt;
use crate::types::{AppsIndex, Catalog};

pub struct Service {
    store: std::result::Result<Store<CurlFetch>, String>,
    pub profile: PathBuf,
    pub apps_profile: PathBuf,
    pub release_file: PathBuf,
    pub now: Option<i64>,
    apps: Option<AppsIndex>,
}

/// A short machine name for an error, so the UI can say what kind of refusal it was.
pub fn error_kind(e: &Error) -> &'static str {
    match e {
        Error::BadSignature | Error::UnknownKeyId(_) | Error::MalformedSignature(_) => "signature",
        Error::Rollback { .. } | Error::SequenceConflict { .. } => "rollback",
        Error::Expired { .. } => "stale",
        Error::Network(_) => "network",
        Error::Command(_) | Error::Mismatch(_) => "refused",
        Error::Submission(_) | Error::Request(_) => "request",
        _ => "invalid",
    }
}

fn param<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| Error::Request(format!("`{key}` is required")))
}

impl Service {
    pub fn new(settings: &Path, cache_dir: PathBuf, profile: PathBuf, apps_profile: PathBuf) -> Service {
        let store = Settings::read(settings)
            .map(|s| Store::new(s, cache_dir, CurlFetch))
            .map_err(|e| format!("This system has no usable store settings ({}): {e}", settings.display()));
        Service { store, profile, apps_profile, release_file: PathBuf::from("/etc/eterna/release.json"), now: None, apps: None }
    }

    fn now(&self) -> i64 {
        self.now.unwrap_or_else(timefmt::now)
    }

    fn store(&self) -> Result<&Store<CurlFetch>> {
        self.store.as_ref().map_err(|e| Error::Network(e.clone()))
    }

    fn apps(&mut self) -> Result<Option<&AppsIndex>> {
        if self.apps.is_none() {
            self.apps = self.store()?.apps_index()?;
        }
        Ok(self.apps.as_ref())
    }

    fn entry_view(&self, e: &crate::types::CatalogEntry, installed: &[client::Installed], running: Option<&str>) -> Value {
        let mut v = serde_json::to_value(e).expect("entry serialises");
        let mine = installed.iter().find(|i| i.id == e.id);
        v["installed"] = mine.map(|i| json!(i.version)).unwrap_or(Value::Null);
        v["update"] = json!(mine.is_some_and(|i| compare_versions(&e.version, &i.version) == std::cmp::Ordering::Greater));
        v["previous"] = json!(mine.map(|i| i.previous.clone()).unwrap_or_default());
        v["incompatible"] = client::incompatible(e, running).map(Value::String).unwrap_or(Value::Null);
        v
    }

    fn catalog(&self) -> Result<(Catalog, bool)> {
        self.store()?.catalog(self.now())
    }

    /// Answer one request. `emit` sends an event line.
    pub fn handle(&mut self, method: &str, params: &Value, emit: &mut dyn FnMut(&str, Value)) -> Result<Value> {
        let now = self.now();
        match method {
            "store.status" => {
                let Ok(store) = &self.store else {
                    return Ok(json!({ "configured": false, "ok": false, "error": self.store.as_ref().err() }));
                };
                let s = &store.settings;
                let base = json!({ "configured": true, "profile": s.profile, "channel": s.channel, "baseUrl": s.base_url,
                    "ageSeconds": store.age_seconds(now) });
                let mut v = base;
                match store.status() {
                    Status::NeverRefreshed => v["ok"] = json!(false),
                    Status::Ok { sequence, source, at } => {
                        v["ok"] = json!(true);
                        v["sequence"] = json!(sequence);
                        v["source"] = json!(if source == s.base_url.trim_end_matches('/') { "primary" } else { "fallback" });
                        v["at"] = json!(at);
                    }
                    Status::Failed { error, at } => {
                        v["ok"] = json!(false);
                        v["error"] = json!(error);
                        v["at"] = json!(at);
                        v["source"] = json!("cache");
                    }
                }
                Ok(v)
            }
            "store.refresh" => {
                let store = self.store()?;
                let r = store.refresh(now);
                let apps = match store.refresh_apps() {
                    Ok(Some(a)) => json!({ "sequence": a.sequence, "changed": a.changed }),
                    Ok(None) => json!({ "absent": true }),
                    Err(e) => json!({ "error": e.to_string(), "errorKind": error_kind(&e) }),
                };
                self.apps = None;
                emit("store.changed", json!({}));
                let r = r?;
                Ok(json!({ "sequence": r.sequence, "changed": r.changed, "source": r.source, "apps": apps }))
            }
            "store.catalog" => {
                let (cat, stale) = self.catalog()?;
                let installed = client::installed(&self.profile);
                let running = client::running_eterna(&self.release_file);
                let plugins: Vec<Value> = cat.plugins.iter().map(|e| self.entry_view(e, &installed, running.as_deref())).collect();
                Ok(json!({
                    "plugins": plugins, "featured": cat.featured, "generated": cat.generated, "expires": cat.expires,
                    "sequence": cat.sequence, "stale": stale, "ageSeconds": self.store()?.age_seconds(now),
                    "staleReason": if stale { Some("The catalog is out of date. Connect to refresh it.") } else { None },
                }))
            }
            "store.detail" => {
                let id = param(params, "id")?;
                let (cat, _) = self.catalog()?;
                let installed = client::installed(&self.profile);
                let running = client::running_eterna(&self.release_file);
                let e = cat.plugins.iter().find(|e| e.id == id).ok_or_else(|| Error::Request(format!("`{id}` is not in the catalog")))?;
                Ok(self.entry_view(e, &installed, running.as_deref()))
            }
            "store.search" => {
                let q = params.get("query").and_then(Value::as_str).unwrap_or("").to_lowercase();
                let (cat, _) = self.catalog()?;
                let text = |e: &crate::types::CatalogEntry, k: &str| e.listing.get(k).map(|v| v.to_string().to_lowercase()).unwrap_or_default();
                let mut hits: Vec<&crate::types::CatalogEntry> = cat
                    .plugins
                    .iter()
                    .filter(|e| q.is_empty() || ["name", "summary", "keywords", "author"].iter().any(|k| text(e, k).contains(&q)) || e.id.contains(&q))
                    .collect();
                hits.sort_by_key(|e| (e.tier as u8, e.id.clone()));
                Ok(json!({ "ids": hits.iter().map(|e| &e.id).collect::<Vec<_>>() }))
            }
            "store.updates" => {
                let (cat, _) = self.catalog()?;
                let updates: Vec<Value> = client::installed(&self.profile)
                    .into_iter()
                    .filter_map(|i| {
                        let e = cat.plugins.iter().find(|e| e.id == i.id)?;
                        (compare_versions(&e.version, &i.version) == std::cmp::Ordering::Greater)
                            .then(|| json!({ "id": i.id, "installed": i.version, "available": e.version }))
                    })
                    .collect();
                Ok(json!({ "updates": updates }))
            }
            "plugins.installed" => Ok(json!({ "plugins": client::installed(&self.profile) })),
            "plugins.dirs" => Ok(plugin_dirs(&self.profile)),
            "plugins.install" | "plugins.update" => {
                let id = param(params, "id")?.to_string();
                let entry = self.store()?.resolve(&id, now)?;
                if let Some(why) = client::incompatible(&entry, client::running_eterna(&self.release_file).as_deref()) {
                    return Err(Error::Request(why));
                }
                let r = client::install_with(&entry, &self.profile, &mut |p| {
                    let mut d = serde_json::to_value(&p).expect("progress serialises");
                    d["id"] = json!(id);
                    emit("plugins.progress", d);
                });
                self.finish(&id, r.map(|_| json!({ "id": id, "version": entry.version })), emit)
            }
            "plugins.rollback" => {
                let id = param(params, "id")?.to_string();
                let r = client::rollback_plugin(&id, &self.profile, &mut |p| {
                    let mut d = serde_json::to_value(&p).expect("progress serialises");
                    d["id"] = json!(id);
                    emit("plugins.progress", d);
                });
                self.finish(&id, r.map(|p| json!({ "id": id, "version": p.version })), emit)
            }
            "plugins.uninstall" => {
                let id = param(params, "id")?.to_string();
                let r = client::uninstall(&id, &self.profile).map(|_| json!({ "id": id }));
                self.finish(&id, r, emit)
            }
            "store.apps.search" => {
                let q = params.get("query").and_then(Value::as_str).unwrap_or("").to_string();
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50).min(500) as usize;
                match self.apps()? {
                    None => Ok(json!({ "available": false, "apps": [] })),
                    Some(index) => Ok(json!({
                        "available": true, "nixpkgsRev": index.nixpkgs_rev, "sequence": index.sequence, "generated": index.generated,
                        "count": index.apps.len(), "apps": client::search_apps(index, &q, limit),
                    })),
                }
            }
            "store.apps.detail" => {
                let attr = param(params, "attr")?.to_string();
                let index = self.apps()?.ok_or_else(|| Error::Network("no app index cached: refresh first".into()))?;
                let app = index.apps.iter().find(|a| a.attr == attr).ok_or_else(|| Error::Request(format!("`{attr}` is not in the app index")))?;
                let mut v = serde_json::to_value(app).expect("app serialises");
                v["nixpkgsRev"] = json!(index.nixpkgs_rev);
                Ok(v)
            }
            "apps.install" => {
                let attr = param(params, "attr")?.to_string();
                let confirmed = params.get("confirmed").and_then(Value::as_bool).unwrap_or(false);
                let apps_profile = self.apps_profile.clone();
                let index = self.apps()?.ok_or_else(|| Error::Network("no app index cached: refresh first".into()))?.clone();
                let r = client::install_app(&index, &attr, confirmed, &apps_profile, &mut |p| {
                    let mut d = serde_json::to_value(&p).expect("progress serialises");
                    d["attr"] = json!(attr);
                    emit("apps.progress", d);
                });
                let status = if r.is_ok() { "done" } else { "failed" };
                emit("apps.progress", json!({ "attr": attr, "status": status }));
                emit("store.changed", json!({}));
                r.map(|_| json!({ "attr": attr }))
            }
            "apps.uninstall" => {
                let attr = param(params, "attr")?.to_string();
                client::uninstall_app(&attr, &self.apps_profile)?;
                emit("store.changed", json!({}));
                Ok(json!({ "attr": attr }))
            }
            "apps.list" => Ok(json!({ "apps": client::installed_apps(&self.apps_profile)? })),
            _ => Err(Error::Request(format!("unknown method `{method}`"))),
        }
    }

    fn finish(&self, id: &str, r: Result<Value>, emit: &mut dyn FnMut(&str, Value)) -> Result<Value> {
        match &r {
            Ok(_) => emit("plugins.progress", json!({ "id": id, "status": "done" })),
            Err(e) => emit("plugins.progress", json!({ "id": id, "status": "failed", "reason": e.to_string() })),
        }
        emit("store.changed", json!({}));
        r
    }

    /// Serve requests from `input` until it closes.
    pub fn serve(&mut self, input: impl BufRead, output: &mut impl Write) -> std::io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let req: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    writeln!(output, "{}", json!({ "id": Value::Null, "error": format!("malformed request: {e}"), "errorKind": "request" }))?;
                    output.flush()?;
                    continue;
                }
            };
            let id = req.get("id").cloned().unwrap_or(Value::Null);
            let method = req.get("method").and_then(Value::as_str).unwrap_or("").to_string();
            let params = req.get("params").cloned().unwrap_or(json!({}));
            let result = {
                let out = &mut *output;
                // Progress goes out as it happens; a broken pipe is noticed on the reply.
                let mut emit = |event: &str, data: Value| {
                    let _ = writeln!(out, "{}", json!({ "event": event, "data": data })).and_then(|_| out.flush());
                };
                self.handle(&method, &params, &mut emit)
            };
            let reply = match result {
                Ok(v) => json!({ "id": id, "result": v }),
                Err(e) => json!({ "id": id, "error": e.to_string(), "errorKind": error_kind(&e) }),
            };
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
        Ok(())
    }
}

/// The plugin directories the shell loads, in order of precedence: linked working directories
/// (`eterna-plugin link`), then the plugin profile. The shell adds its preinstalled ones last;
/// the first of several plugins with one id wins. Also returns the file to watch for changes.
pub fn plugin_dirs(profile: &Path) -> Value {
    let mut dirs: Vec<String> = Vec::new();
    let mut linked: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(client::dev_links_dir()) {
        for e in rd.flatten() {
            if e.path().join("eterna-plugin.json").is_file() {
                linked.push(e.path().display().to_string());
            }
        }
    }
    linked.sort();
    dirs.extend(linked.iter().cloned());
    dirs.extend(client::installed(profile).into_iter().map(|i| i.dir));
    let stamp = client::changed_stamp();
    if !stamp.exists() {
        client::touch_stamp("installed");
    }
    json!({ "dirs": dirs, "linked": linked, "stamp": stamp.display().to_string() })
}
