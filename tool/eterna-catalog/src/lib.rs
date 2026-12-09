//! Catalog and app-index formats, signing and verification for the Eterna plugin store.
//!
//! One implementation shared by the publishing pipeline (the `eterna-catalog` CLI) and the
//! client (`eternad`'s store verify). The byte-level rules are in `docs/plugins/hosting.md`.

pub mod apps;
pub mod build;
pub mod client;
pub mod error;
pub mod keys;
pub mod manifest;
pub mod narinfo;
pub mod nix32;
pub mod promote;
pub mod service;
pub mod sign;
pub mod site;
pub mod submission;
pub mod timefmt;
pub mod types;
pub mod util;
pub mod verify;

pub use error::{Error, Result};
