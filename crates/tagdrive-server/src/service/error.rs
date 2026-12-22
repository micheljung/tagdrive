//! Domain errors of the service layer and their mapping to [`ApiError`] codes.

use axum::http::StatusCode;
use serde_json::json;
use tagdrive_core::NameError;

use crate::error::ApiError;

pub type ServiceResult<T> = Result<T, ServiceError>;

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// Missing, or owned by another user (never distinguishable). 404 `not_found`.
    #[error("resource not found")]
    NotFound,
    /// 422 `invalid_name`.
    #[error("invalid name: {0}")]
    InvalidName(#[from] NameError),
    /// A live sibling (or, for labels, another label) already has this name key. 409 `name_conflict`.
    #[error("name already in use")]
    NameConflict { existing_id: Option<String> },
    /// Target parent is in the trash. 409 `parent_trashed`.
    #[error("target folder is in the trash")]
    ParentTrashed,
    /// The node itself is in the trash. 409 `node_trashed`.
    #[error("node is in the trash")]
    NodeTrashed,
    /// Restore/purge of a live node. 409 `node_not_trashed`.
    #[error("node is not in the trash")]
    NotTrashed,
    /// Restore/purge of a node trashed as part of another node's subtree. 409 `not_trash_root`.
    #[error("node was trashed together with an ancestor; restore or purge that ancestor")]
    NotTrashRoot { trash_root_id: String },
    /// Parent is a file. 409 `not_a_folder`.
    #[error("target is not a folder")]
    NotAFolder,
    /// Move into itself or a descendant. 409 `cycle`.
    #[error("cannot move a folder into itself or one of its descendants")]
    Cycle,
    /// The root folder cannot be renamed, moved or deleted. 409 `root_immutable`.
    #[error("the root folder cannot be renamed, moved or deleted")]
    RootImmutable,
    /// `If-Match` version mismatch. 412 `precondition_failed`.
    #[error("node version does not match")]
    PreconditionFailed { current_version: i64 },
    /// Same `Idempotency-Key` with a different request. 422 `idempotency_key_reused`.
    #[error("idempotency key was already used for a different request")]
    IdempotencyKeyReused,
    /// Unparseable cursor/paging token. 400 `invalid_cursor`.
    #[error("invalid cursor")]
    InvalidCursor,
    /// Change cursor older than the retention window. 410 `cursor_expired`.
    #[error("cursor expired; resync required")]
    CursorExpired,
    /// Semantically invalid input. 422 `invalid_request`.
    #[error("{0}")]
    InvalidRequest(String),
    /// Manifest references blocks the caller does not possess. 409 `missing_blocks`.
    #[error("blocks are missing; upload them and retry")]
    MissingBlocks { hashes: Vec<String> },
    /// Manifest entry size differs from the stored block size. 422 `manifest_size_mismatch`.
    #[error("manifest entry size does not match the stored block")]
    ManifestSizeMismatch { hash: String },
    /// Declared size differs from the sum of the block sizes / received bytes. 422 `size_mismatch`.
    #[error("declared size does not match the content")]
    SizeMismatch,
    /// Block body does not hash to the requested hash or has the wrong length. 422 `hash_mismatch`.
    #[error("block content does not match its hash or length")]
    HashMismatch,
    /// `base_revision_id` is not the current revision. 409 `revision_conflict`.
    #[error("the file was changed since the base revision")]
    RevisionConflict { current_revision_id: Option<String> },
    /// Commit/reservation would exceed the user's quota. 507 `quota_exceeded`.
    #[error("storage quota exceeded")]
    QuotaExceeded,
    /// Σ declared size of the user's active upload sessions would exceed the quota. 507 `upload_staging_limit`.
    #[error("active upload sessions would stage more than the storage quota")]
    UploadStagingLimit,
    /// The user owns `quota.max_nodes` nodes already. 507 `node_limit_exceeded`.
    #[error("maximum number of files and folders reached")]
    NodeLimitExceeded { max_nodes: i64 },
    /// The node would be nested deeper than `limits.max_depth`. 409 `max_depth_exceeded`.
    #[error("folder nesting too deep")]
    MaxDepthExceeded { max_depth: i64 },
    /// The request body did not arrive in time. 408 `body_timeout`.
    #[error("request body was not received in time")]
    BodyTimeout,
    /// Target is a folder. 409 `not_a_file`.
    #[error("target is not a file")]
    NotAFile,
    /// Another request is using this upload session. 409 `upload_busy`.
    #[error("upload session is busy")]
    UploadBusy,
    /// Session is not accepting data (any state but `receiving`). 409 `upload_not_receiving`.
    #[error("upload session is not receiving data")]
    UploadNotReceiving { status: String },
    /// Session is being processed. 409 `upload_processing`.
    #[error("upload session is being processed")]
    UploadProcessing,
    /// `Upload-Offset` differs from the durable offset. 409 `offset_mismatch`.
    #[error("upload offset does not match the received byte count")]
    OffsetMismatch { received_bytes: i64 },
    /// `complete` before all declared bytes arrived. 409 `upload_incomplete`.
    #[error("upload is incomplete")]
    UploadIncomplete { received_bytes: i64 },
    /// Too many active upload sessions. 429 `too_many_uploads`.
    #[error("too many active upload sessions")]
    TooManyUploads,
    /// Body larger than allowed. 413 `payload_too_large`.
    #[error("{0}")]
    PayloadTooLarge(String),
    /// Required `Content-Length` missing. 411 `length_required`.
    #[error("Content-Length is required")]
    LengthRequired,
    /// Injected by a test hook (`test-hooks` builds only). 500 `injected_fault`.
    #[error("injected fault at {0}")]
    InjectedFault(&'static str),
    #[error("database error: {0}")]
    Db(tagdrive_db::Error),
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<tagdrive_db::Error> for ServiceError {
    fn from(e: tagdrive_db::Error) -> Self {
        // Pre-checks run inside the same serialized writer tx, so a unique violation can only be a
        // name clash that slipped past them; report it as such rather than as a 500.
        if tagdrive_db::is_unique_violation(&e) {
            Self::NameConflict { existing_id: None }
        } else {
            Self::Db(e)
        }
    }
}

impl ServiceError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::InvalidName(_) => "invalid_name",
            Self::NameConflict { .. } => "name_conflict",
            Self::ParentTrashed => "parent_trashed",
            Self::NodeTrashed => "node_trashed",
            Self::NotTrashed => "node_not_trashed",
            Self::NotTrashRoot { .. } => "not_trash_root",
            Self::NotAFolder => "not_a_folder",
            Self::Cycle => "cycle",
            Self::RootImmutable => "root_immutable",
            Self::PreconditionFailed { .. } => "precondition_failed",
            Self::IdempotencyKeyReused => "idempotency_key_reused",
            Self::InvalidCursor => "invalid_cursor",
            Self::CursorExpired => "cursor_expired",
            Self::InvalidRequest(_) => "invalid_request",
            Self::MissingBlocks { .. } => "missing_blocks",
            Self::ManifestSizeMismatch { .. } => "manifest_size_mismatch",
            Self::SizeMismatch => "size_mismatch",
            Self::HashMismatch => "hash_mismatch",
            Self::RevisionConflict { .. } => "revision_conflict",
            Self::QuotaExceeded => "quota_exceeded",
            Self::UploadStagingLimit => "upload_staging_limit",
            Self::NodeLimitExceeded { .. } => "node_limit_exceeded",
            Self::MaxDepthExceeded { .. } => "max_depth_exceeded",
            Self::BodyTimeout => "body_timeout",
            Self::NotAFile => "not_a_file",
            Self::UploadBusy => "upload_busy",
            Self::UploadNotReceiving { .. } => "upload_not_receiving",
            Self::UploadProcessing => "upload_processing",
            Self::OffsetMismatch { .. } => "offset_mismatch",
            Self::UploadIncomplete { .. } => "upload_incomplete",
            Self::TooManyUploads => "too_many_uploads",
            Self::PayloadTooLarge(_) => "payload_too_large",
            Self::LengthRequired => "length_required",
            Self::InjectedFault(_) => "injected_fault",
            Self::Db(_) | Self::Internal(_) => "internal",
        }
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::InvalidName(_)
            | Self::IdempotencyKeyReused
            | Self::InvalidRequest(_)
            | Self::ManifestSizeMismatch { .. }
            | Self::SizeMismatch
            | Self::HashMismatch => StatusCode::UNPROCESSABLE_ENTITY,
            Self::MissingBlocks { .. }
            | Self::RevisionConflict { .. }
            | Self::NotAFile
            | Self::UploadBusy
            | Self::UploadNotReceiving { .. }
            | Self::UploadProcessing
            | Self::OffsetMismatch { .. }
            | Self::UploadIncomplete { .. } => StatusCode::CONFLICT,
            Self::QuotaExceeded | Self::UploadStagingLimit | Self::NodeLimitExceeded { .. } => {
                StatusCode::INSUFFICIENT_STORAGE
            }
            Self::MaxDepthExceeded { .. } => StatusCode::CONFLICT,
            Self::BodyTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::TooManyUploads => StatusCode::TOO_MANY_REQUESTS,
            Self::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::LengthRequired => StatusCode::LENGTH_REQUIRED,
            Self::InjectedFault(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::NameConflict { .. }
            | Self::ParentTrashed
            | Self::NodeTrashed
            | Self::NotTrashed
            | Self::NotTrashRoot { .. }
            | Self::NotAFolder
            | Self::Cycle
            | Self::RootImmutable => StatusCode::CONFLICT,
            Self::PreconditionFailed { .. } => StatusCode::PRECONDITION_FAILED,
            Self::InvalidCursor => StatusCode::BAD_REQUEST,
            Self::CursorExpired => StatusCode::GONE,
            Self::Db(_) | Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<ServiceError> for ApiError {
    fn from(e: ServiceError) -> Self {
        match &e {
            ServiceError::Db(_) | ServiceError::Internal(_) => return ApiError::internal(&e),
            ServiceError::NotFound => return ApiError::not_found(),
            _ => {}
        }
        let details = match &e {
            ServiceError::NameConflict {
                existing_id: Some(id),
            } => Some(json!({ "existing_id": id })),
            ServiceError::NotTrashRoot { trash_root_id } => {
                Some(json!({ "trash_root_id": trash_root_id }))
            }
            ServiceError::PreconditionFailed { current_version } => {
                Some(json!({ "current_version": current_version }))
            }
            ServiceError::MissingBlocks { hashes } => Some(json!({ "hashes": hashes })),
            ServiceError::ManifestSizeMismatch { hash } => Some(json!({ "hash": hash })),
            ServiceError::RevisionConflict {
                current_revision_id,
            } => Some(json!({ "current_revision_id": current_revision_id })),
            ServiceError::UploadNotReceiving { status } => Some(json!({ "status": status })),
            ServiceError::NodeLimitExceeded { max_nodes } => {
                Some(json!({ "max_nodes": max_nodes }))
            }
            ServiceError::MaxDepthExceeded { max_depth } => Some(json!({ "max_depth": max_depth })),
            ServiceError::OffsetMismatch { received_bytes }
            | ServiceError::UploadIncomplete { received_bytes } => {
                Some(json!({ "received_bytes": received_bytes }))
            }
            _ => None,
        };
        let api = ApiError::new(e.status(), e.code(), e.to_string());
        match details {
            Some(d) => api.with_details(d),
            None => api,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_to_api_codes() {
        let cases = [
            (ServiceError::NotFound, 404, "not_found"),
            (
                ServiceError::InvalidName(NameError::Empty),
                422,
                "invalid_name",
            ),
            (
                ServiceError::NameConflict { existing_id: None },
                409,
                "name_conflict",
            ),
            (ServiceError::ParentTrashed, 409, "parent_trashed"),
            (ServiceError::NodeTrashed, 409, "node_trashed"),
            (ServiceError::Cycle, 409, "cycle"),
            (ServiceError::RootImmutable, 409, "root_immutable"),
            (
                ServiceError::PreconditionFailed { current_version: 3 },
                412,
                "precondition_failed",
            ),
            (
                ServiceError::IdempotencyKeyReused,
                422,
                "idempotency_key_reused",
            ),
            (ServiceError::InvalidCursor, 400, "invalid_cursor"),
            (ServiceError::CursorExpired, 410, "cursor_expired"),
            (ServiceError::Internal("secret".into()), 500, "internal"),
            (
                ServiceError::UploadStagingLimit,
                507,
                "upload_staging_limit",
            ),
            (
                ServiceError::NodeLimitExceeded { max_nodes: 1 },
                507,
                "node_limit_exceeded",
            ),
            (
                ServiceError::MaxDepthExceeded { max_depth: 1 },
                409,
                "max_depth_exceeded",
            ),
            (ServiceError::BodyTimeout, 408, "body_timeout"),
        ];
        for (e, status, code) in cases {
            let api = ApiError::from(e);
            assert_eq!(api.status.as_u16(), status);
            assert_eq!(api.code, code);
            assert!(!api.message.contains("secret"));
        }
        let api = ApiError::from(ServiceError::PreconditionFailed { current_version: 7 });
        assert_eq!(api.details, Some(json!({"current_version": 7})));
    }
}
