//! Wire DTOs shared between the server and the CLI.
//!
//! These types are part of the stable `/api/v1` wire format: field names and enum spellings must
//! not change without a protocol version bump. Ids serialize as hyphenated UUID strings,
//! timestamps as unix milliseconds, sizes as bytes.

pub mod admin;
pub mod changes;
pub mod files;
pub mod labels;
pub mod me;
pub mod nodes;
pub mod tokens;
pub mod uploads;

pub use changes::{ChangeEvent, ChangeKind, ChangePayload, ChangesPage};
pub use files::{
    CheckBlocks, CheckBlocksResult, CommitResult, CreateFile, CreateRevision, ManifestBlock,
    ManifestPage, PutBlockResult,
};
pub use labels::{CreateLabel, LabelSnapshot, LabelViewMode, UpdateLabel};
pub use nodes::{CreateFolder, NodeKind, NodeSnapshot, OnConflict, UpdateNode};
pub use uploads::{CreateUpload, UploadState, UploadStatus};

/// Deserializes `Option<Option<T>>` so that an absent field is `None` (keep) and an explicit
/// `null` is `Some(None)` (clear). Use with `#[serde(default, deserialize_with = "...")]`.
pub(crate) fn double_option<'de, T, D>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    <Option<T> as serde::Deserialize>::deserialize(d).map(Some)
}
