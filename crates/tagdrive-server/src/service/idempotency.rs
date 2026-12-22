//! Idempotent mutations (plan §3.4): the response of a mutating POST is stored in the same tx as
//! the mutation; a replay with the same key returns it; the same key with a different request
//! (route or request hash) → `idempotency_key_reused`.

use serde::de::DeserializeOwned;
use serde::Serialize;
use tagdrive_core::Hasher;
use tagdrive_db::idempotency::IdempotencyRecord;
use tagdrive_db::SqliteConnection;

use super::{DriveService, ServiceError, ServiceResult};

/// Maximum `Idempotency-Key` length.
pub const MAX_KEY_LEN: usize = 255;

/// A validated `Idempotency-Key` plus the hash of the request it was sent with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyKey {
    key: String,
    request_hash: Vec<u8>,
}

impl IdempotencyKey {
    /// `key` must be 1..=255 visible ASCII characters (else `invalid_request`).
    pub fn new(key: impl Into<String>, request_hash: Vec<u8>) -> ServiceResult<Self> {
        let key = key.into();
        if key.is_empty() || key.len() > MAX_KEY_LEN || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ServiceError::InvalidRequest(
                "Idempotency-Key must be 1-255 visible ASCII characters".into(),
            ));
        }
        Ok(Self { key, request_hash })
    }

    /// As [`IdempotencyKey::new`], hashing the JSON serialization of `request` (BLAKE3).
    pub fn for_request(key: impl Into<String>, request: &impl Serialize) -> ServiceResult<Self> {
        let json =
            serde_json::to_vec(request).map_err(|e| ServiceError::Internal(e.to_string()))?;
        Self::new(key, request_hash(&json))
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn request_hash(&self) -> &[u8] {
        &self.request_hash
    }
}

/// BLAKE3 of the request bytes (method + path + body, as chosen by the HTTP layer).
pub fn request_hash(bytes: &[u8]) -> Vec<u8> {
    Hasher::new().update(bytes).finalize().as_bytes().to_vec()
}

/// Result of an idempotent operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Idempotent<T> {
    /// HTTP status of the (original) response.
    pub status: u16,
    pub value: T,
    /// True if this is a replay of a stored response (nothing was mutated).
    pub replayed: bool,
}

/// Run `f` under idempotency key `key` for `route` inside the caller's transaction `conn`.
///
/// * No key → just runs `f`.
/// * Key seen with the same route and request hash → returns the stored response without running
///   `f`.
/// * Key seen with a different route or request hash → `idempotency_key_reused`.
/// * Otherwise runs `f` and stores its `(status, body)` in the same transaction. Errors are not
///   stored (the tx rolls back), so a retry re-executes.
pub async fn with_idempotency<T, F>(
    conn: &mut SqliteConnection,
    user_id: &str,
    key: Option<&IdempotencyKey>,
    route: &str,
    now: i64,
    f: F,
) -> ServiceResult<Idempotent<T>>
where
    T: Serialize + DeserializeOwned,
    F: AsyncFnOnce(&mut SqliteConnection) -> ServiceResult<(u16, T)>,
{
    let Some(key) = key else {
        let (status, value) = f(&mut *conn).await?;
        return Ok(Idempotent {
            status,
            value,
            replayed: false,
        });
    };
    if let Some(rec) = tagdrive_db::idempotency::get(&mut *conn, user_id, &key.key).await? {
        if rec.route != route || rec.request_hash != key.request_hash {
            return Err(ServiceError::IdempotencyKeyReused);
        }
        let value = serde_json::from_slice(&rec.body)
            .map_err(|e| ServiceError::Internal(format!("stored idempotent response: {e}")))?;
        let status = u16::try_from(rec.status)
            .map_err(|_| ServiceError::Internal("stored status out of range".into()))?;
        return Ok(Idempotent {
            status,
            value,
            replayed: true,
        });
    }
    let (status, value) = f(&mut *conn).await?;
    let body = serde_json::to_vec(&value).map_err(|e| ServiceError::Internal(e.to_string()))?;
    tagdrive_db::idempotency::put(
        conn,
        &IdempotencyRecord {
            user_id: user_id.to_owned(),
            key: key.key.clone(),
            route: route.to_owned(),
            request_hash: key.request_hash.clone(),
            status: i64::from(status),
            body,
            created_at: now,
        },
    )
    .await?;
    Ok(Idempotent {
        status,
        value,
        replayed: false,
    })
}

impl DriveService {
    /// Retention: delete stored responses older than `idempotency_retention_ms` before `now`.
    pub async fn prune_idempotency(&self, now: i64) -> ServiceResult<u64> {
        let mut tx = self.db().begin_write().await?;
        let n = tagdrive_db::idempotency::delete_before(
            &mut tx,
            now - self.config().idempotency_retention_ms,
        )
        .await?;
        tx.commit().await?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_validation() {
        assert!(IdempotencyKey::new("abc-123", vec![]).is_ok());
        assert!(IdempotencyKey::new("", vec![]).is_err());
        assert!(IdempotencyKey::new("a b", vec![]).is_err());
        assert!(IdempotencyKey::new("x".repeat(256), vec![]).is_err());
        let a = IdempotencyKey::for_request("k", &serde_json::json!({"a": 1})).unwrap();
        let b = IdempotencyKey::for_request("k", &serde_json::json!({"a": 2})).unwrap();
        assert_ne!(a.request_hash(), b.request_hash());
        assert_eq!(a.request_hash().len(), 32);
    }
}
