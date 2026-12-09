//! `.promote.toml` (contract PLG-29): the per-repository promotion config read by
//! `scripts/promote.sh` and the `promote.yml` workflow.
//!
//! The shell does the git work (filtering, grep, squash). This module only parses the config
//! strictly and refuses one that drops the recorded denylist floor, so both fail before any
//! file is touched.

use serde::Deserialize;

use crate::error::{Error, Result};

/// Paths that must never be public (marketplace phase 00). A repo may add to the list, not drop from it.
pub const DENY_FLOOR: &[&str] = &[
    ".plans/",
    ".workflows/",
    ".references/",
    ".prompts/",
    ".documents/",
    ".claude/",
    "CLAUDE.md",
    "docs/**/handoff*",
    "**/.env*",
    "**/*.key",
    "**/*.pem",
];

const KNOWN_CHECKS: &[&str] =
    &["no-denied-paths", "no-forbidden-strings", "no-secrets", "license-present", "license-compatible"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deny {
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    #[serde(rename = "required-clean")]
    pub required_clean: Vec<String>,
    #[serde(rename = "forbid-strings")]
    pub forbid_strings: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretScan {
    #[serde(default)]
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub author: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogSection {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromoteConfig {
    pub format: u64,
    /// The repository's name in the public organisation.
    pub repo: String,
    /// The public branch that receives the commits.
    pub branch: String,
    /// SPDX id of the licence added when the tree has none.
    pub license: String,
    pub deny: Deny,
    pub checks: Checks,
    #[serde(default, rename = "secret-scan")]
    pub secret_scan: SecretScan,
    pub commit: Commit,
    pub catalog: Option<CatalogSection>,
}

fn bad(why: impl Into<String>) -> Error {
    Error::Submission(format!(".promote.toml: {}", why.into()))
}

fn plain(field: &str, v: &str) -> Result<()> {
    if v.is_empty() || v.chars().any(|c| c.is_control()) {
        return Err(bad(format!("`{field}` must be non-empty text without control characters")));
    }
    Ok(())
}

impl PromoteConfig {
    pub fn parse(text: &str) -> Result<PromoteConfig> {
        let cfg: PromoteConfig = toml::from_str(text).map_err(|e| bad(e.to_string()))?;
        if cfg.format != 1 {
            return Err(Error::UnsupportedFormat(cfg.format));
        }
        let name_ok =
            |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
        if !name_ok(&cfg.repo) {
            return Err(bad(format!("repo `{}` must be a bare repository name, the organisation is a workflow variable", cfg.repo)));
        }
        if !name_ok(&cfg.branch) {
            return Err(bad(format!("branch `{}` is not a plain branch name", cfg.branch)));
        }
        if !cfg.license.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'+')) || cfg.license.is_empty() {
            return Err(bad(format!("license `{}` is not an SPDX id", cfg.license)));
        }
        for p in cfg.deny.paths.iter().chain(&cfg.checks.forbid_strings).chain(&cfg.secret_scan.allow) {
            plain("deny, forbid-strings or allow entry", p)?;
        }
        plain("commit.author", &cfg.commit.author)?;
        plain("commit.message", &cfg.commit.message)?;
        if !cfg.commit.author.contains('<') || !cfg.commit.author.ends_with('>') {
            return Err(bad("commit.author must look like `Name <email>`"));
        }
        for c in &cfg.checks.required_clean {
            if !KNOWN_CHECKS.contains(&c.as_str()) {
                return Err(bad(format!("unknown check `{c}`")));
            }
        }
        for want in KNOWN_CHECKS {
            if !cfg.checks.required_clean.iter().any(|c| c == want) {
                return Err(bad(format!("required-clean must list `{want}`")));
            }
        }
        if let Some(missing) = DENY_FLOOR.iter().find(|f| !cfg.deny.paths.iter().any(|p| p == *f)) {
            return Err(bad(format!("deny.paths drops the recorded entry `{missing}`")));
        }
        Ok(cfg)
    }

    /// One `key<TAB>value` line per setting, for the shell to read. Never contains secrets.
    pub fn to_lines(&self) -> String {
        let mut out = String::new();
        let mut line = |k: &str, v: &str| {
            out.push_str(k);
            out.push('\t');
            out.push_str(v);
            out.push('\n');
        };
        line("repo", &self.repo);
        line("branch", &self.branch);
        line("license", &self.license);
        line("author", &self.commit.author);
        line("message", &self.commit.message);
        if let Some(c) = &self.catalog {
            line("catalog-id", &c.id);
        }
        for p in &self.deny.paths {
            line("deny", p);
        }
        for s in &self.checks.forbid_strings {
            line("forbid", s);
        }
        for a in &self.secret_scan.allow {
            line("allow", a);
        }
        out
    }
}
