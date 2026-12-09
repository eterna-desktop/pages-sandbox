//! One error type for the library. Variants are matchable so callers (and tests) can tell
//! "refused because tampered" from "refused because expired".

use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// The `.sig` file is not `<keyId>:<base64 signature>` with at most one trailing LF.
    MalformedSignature(String),
    /// The `.sig` names a key id that is not in the key list.
    UnknownKeyId(String),
    /// The signature does not verify over the bytes.
    BadSignature,
    /// The bytes are not valid JSON for the expected shape.
    Parse(String),
    /// `format` is not `1`.
    UnsupportedFormat(u64),
    /// A field is present but breaks a rule in `docs/plugins/hosting.md`.
    InvalidField { field: String, reason: String },
    /// `sequence` is lower than the cached one.
    Rollback { cached: u64, received: u64 },
    /// `sequence` equals the cached one but the bytes differ.
    SequenceConflict { sequence: u64 },
    /// `expires` is not in the future.
    Expired { expires: String },
    /// Two entries share an id.
    DuplicateId(String),
    /// The key list or a key file is malformed.
    BadKey(String),
    /// A build record, closure or site does not match what was recorded.
    Mismatch(String),
    /// A submission (`plugins/<id>.toml`, `channels/<c>.toml`) is wrong.
    Submission(String),
    /// A client request cannot be done: not in the catalog, not installed, needs confirming,
    /// incompatible with this system. The message is meant for the user as it is.
    Request(String),
    /// Size cap exceeded.
    TooLarge { bytes: u64, max: u64 },
    /// A download failed (no answer, an HTTP error); the opposite of an answer that was refused.
    Network(String),
    /// A subprocess (`nix`) failed.
    Command(String),
    Io(std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn field(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Error::InvalidField { field: field.into(), reason: reason.into() }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::MalformedSignature(m) => write!(f, "malformed signature file: {m}"),
            Error::UnknownKeyId(id) => write!(f, "signature names unknown key id `{id}`"),
            Error::BadSignature => write!(f, "signature does not verify"),
            Error::Parse(m) => write!(f, "cannot parse: {m}"),
            Error::UnsupportedFormat(n) => write!(f, "unsupported format {n} (expected 1)"),
            Error::InvalidField { field, reason } => write!(f, "invalid `{field}`: {reason}"),
            Error::Rollback { cached, received } => {
                write!(f, "rollback: sequence {received} is lower than cached {cached}")
            }
            Error::SequenceConflict { sequence } => {
                write!(f, "sequence {sequence} was already seen with different bytes")
            }
            Error::Expired { expires } => write!(f, "expired at {expires}"),
            Error::DuplicateId(id) => write!(f, "duplicate plugin id `{id}`"),
            Error::BadKey(m) => write!(f, "bad key: {m}"),
            Error::Mismatch(m) => write!(f, "mismatch: {m}"),
            Error::Submission(m) => write!(f, "bad submission: {m}"),
            Error::Request(m) => write!(f, "{m}"),
            Error::TooLarge { bytes, max } => write!(f, "{bytes} bytes exceeds the cap of {max}"),
            Error::Network(m) => write!(f, "network: {m}"),
            Error::Command(m) => write!(f, "command failed: {m}"),
            Error::Io(e) => write!(f, "io: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
