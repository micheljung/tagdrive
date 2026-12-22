//! Core error types.

/// Why a file or folder name was rejected (see [`crate::name::validate_name`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("name is empty")]
    Empty,
    #[error("name is longer than {max} bytes (UTF-8, NFC)")]
    TooLong { max: usize },
    #[error("name must not contain '/'")]
    Slash,
    #[error("name must not contain NUL")]
    Nul,
    #[error("name must not contain control character U+{0:04X}")]
    ControlChar(u32),
    #[error("name must not be '.' or '..'")]
    DotName,
}

/// Errors produced by `tagdrive-core`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid name: {0}")]
    InvalidName(#[from] NameError),
    #[error("invalid block hash: expected 64 hex characters")]
    InvalidHash,
    #[error("invalid id: {0}")]
    InvalidId(#[from] uuid::Error),
    #[error("invalid manifest: {0}")]
    InvalidManifest(&'static str),
}
