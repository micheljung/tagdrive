//! Per-user change feed (plan §3.9): event append (inside the mutating tx), cursors, listing.

use serde::{Deserialize, Serialize};
use tagdrive_core::api::{
    ChangeEvent, ChangeKind, ChangePayload, ChangesPage, LabelSnapshot, NodeSnapshot,
};
use tagdrive_core::UserId;
use tagdrive_db::changes::NewChange;
use tagdrive_db::SqliteConnection;

use super::{clamp_limit, split_page, DriveService, ServiceError, ServiceResult};

#[derive(Serialize, Deserialize)]
struct CursorV1 {
    v: u32,
    s: i64,
}

/// Encode a change cursor: base64url(`{"v":1,"s":seq}`).
pub fn encode_cursor(seq: i64) -> String {
    super::encode_token(&CursorV1 { v: 1, s: seq })
}

/// Decode a change cursor; anything else → `invalid_cursor`.
pub fn decode_cursor(cursor: &str) -> ServiceResult<i64> {
    let c: CursorV1 = super::decode_token(cursor)?;
    if c.v != 1 || c.s < 0 {
        return Err(ServiceError::InvalidCursor);
    }
    Ok(c.s)
}

/// Append one event for `user_id` (must run inside the mutating tx). Returns its seq.
pub async fn emit(
    conn: &mut SqliteConnection,
    user_id: &str,
    origin: Option<&str>,
    kind: ChangeKind,
    payload: &ChangePayload,
    now: i64,
) -> ServiceResult<i64> {
    let json = serde_json::to_string(payload).map_err(|e| ServiceError::Internal(e.to_string()))?;
    let node_id = payload.node.as_ref().map(|n| n.id.to_string());
    let label_id = payload.label.as_ref().map(|l| l.id.to_string());
    Ok(tagdrive_db::changes::append(
        conn,
        &NewChange {
            user_id,
            kind: kind.as_str(),
            node_id: node_id.as_deref(),
            label_id: label_id.as_deref(),
            origin,
            payload: &json,
            now,
        },
    )
    .await?)
}

/// Append a `node.*` event carrying `node`.
pub async fn emit_node(
    conn: &mut SqliteConnection,
    user_id: &str,
    origin: Option<&str>,
    kind: ChangeKind,
    node: &NodeSnapshot,
    now: i64,
) -> ServiceResult<i64> {
    let payload = ChangePayload {
        node: Some(node.clone()),
        label: None,
    };
    emit(conn, user_id, origin, kind, &payload, now).await
}

/// Append a `label.*` event carrying `label`.
pub async fn emit_label(
    conn: &mut SqliteConnection,
    user_id: &str,
    origin: Option<&str>,
    kind: ChangeKind,
    label: &LabelSnapshot,
    now: i64,
) -> ServiceResult<i64> {
    let payload = ChangePayload {
        node: None,
        label: Some(label.clone()),
    };
    emit(conn, user_id, origin, kind, &payload, now).await
}

fn to_event(c: tagdrive_db::changes::Change) -> ServiceResult<ChangeEvent> {
    let kind = ChangeKind::parse(&c.kind)
        .ok_or_else(|| ServiceError::Internal(format!("unknown change kind {:?}", c.kind)))?;
    let payload: ChangePayload =
        serde_json::from_str(&c.payload).map_err(|e| ServiceError::Internal(e.to_string()))?;
    Ok(ChangeEvent {
        seq: c.seq,
        kind,
        origin: c.origin,
        node: payload.node,
        label: payload.label,
        at: c.created_at,
    })
}

impl DriveService {
    /// Cursor positioned at the user's latest event (`GET /changes/cursor`).
    pub async fn cursor(&self, user: UserId) -> ServiceResult<String> {
        let mut conn = self.db().read().await?;
        let u = tagdrive_db::users::get(&mut conn, &user.to_string())
            .await?
            .ok_or(ServiceError::NotFound)?;
        Ok(encode_cursor(u.change_seq))
    }

    /// Events after `cursor`, at most `limit` (clamped to 1..=1000). A cursor whose successor
    /// events were pruned → `cursor_expired` (410); a malformed or future cursor → `invalid_cursor`.
    pub async fn list_changes(
        &self,
        user: UserId,
        cursor: &str,
        limit: u32,
    ) -> ServiceResult<ChangesPage> {
        let after = decode_cursor(cursor)?;
        let user_id = user.to_string();
        let limit = clamp_limit(limit);
        let mut conn = self.db().read().await?;
        let u = tagdrive_db::users::get(&mut conn, &user_id)
            .await?
            .ok_or(ServiceError::NotFound)?;
        if after > u.change_seq {
            return Err(ServiceError::InvalidCursor);
        }
        let expired = match tagdrive_db::changes::oldest_seq(&mut conn, &user_id).await? {
            Some(oldest) => after < oldest - 1,
            None => after < u.change_seq,
        };
        if expired {
            return Err(ServiceError::CursorExpired);
        }
        let rows = tagdrive_db::changes::list_since(&mut conn, &user_id, after, limit + 1).await?;
        let (rows, has_more) = split_page(rows, limit);
        let events = rows
            .into_iter()
            .map(to_event)
            .collect::<ServiceResult<Vec<_>>>()?;
        let next = events.last().map_or(after, |e| e.seq);
        Ok(ChangesPage {
            events,
            cursor: encode_cursor(next),
            has_more,
        })
    }

    /// Retention: delete change events older than `change_retention_ms` before `now`.
    pub async fn prune_changes(&self, now: i64) -> ServiceResult<u64> {
        let mut tx = self.db().begin_write().await?;
        let n =
            tagdrive_db::changes::delete_before(&mut tx, now - self.config().change_retention_ms)
                .await?;
        tx.commit().await?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trip_and_format() {
        let c = encode_cursor(42);
        assert_eq!(decode_cursor(&c).unwrap(), 42);
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&c)
            .unwrap();
        assert_eq!(raw, br#"{"v":1,"s":42}"#);
        assert!(matches!(
            decode_cursor("!!"),
            Err(ServiceError::InvalidCursor)
        ));
        let v2 = super::super::encode_token(&CursorV1 { v: 2, s: 1 });
        assert!(matches!(
            decode_cursor(&v2),
            Err(ServiceError::InvalidCursor)
        ));
    }
}
