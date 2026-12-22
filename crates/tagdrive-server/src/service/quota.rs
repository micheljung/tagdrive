//! Quota accounting (plan §3.7 pending model, §3.11).
//!
//! `pending_bytes = Σ size of charged direct leases + Σ reserved_bytes of receiving/processing sessions + in-flight
//! PUT reservations`. Increments only happen through the conditional update in
//! [`tagdrive_db::users::try_reserve_pending`]; [`Reservation`] refunds an in-flight PUT reservation on every path
//! that does not hand it over to a lease (including client disconnects, via `Drop`).

use tagdrive_db::{Db, SqliteConnection};

use super::{ServiceError, ServiceResult};

/// Slack allowed above the quota for block PUT reservations: an overwrite near the quota must still be able to
/// upload its changed blocks (the commit, which frees the old revision, enforces the real limit).
pub const PUT_RESERVATION_SLACK: i64 = tagdrive_core::chunk::MAX_SIZE as i64;

/// An in-flight reservation in `users.pending_bytes`, refunded on drop unless [`Reservation::disarm`]ed.
#[must_use = "dropping a reservation refunds it"]
pub struct Reservation {
    db: Db,
    user_id: String,
    bytes: i64,
    armed: bool,
}

impl Reservation {
    /// Short writer tx: `pending_bytes += bytes` iff `used + pending + bytes <= quota + slack`, else
    /// `quota_exceeded`.
    pub async fn reserve(db: &Db, user_id: &str, bytes: i64, slack: i64) -> ServiceResult<Self> {
        let mut tx = db.begin_write().await?;
        if !tagdrive_db::users::try_reserve_pending(&mut tx, user_id, bytes, slack).await? {
            return Err(ServiceError::QuotaExceeded);
        }
        tx.commit().await?;
        Ok(Self {
            db: db.clone(),
            user_id: user_id.to_owned(),
            bytes,
            armed: true,
        })
    }

    pub fn bytes(&self) -> i64 {
        self.bytes
    }

    /// Call after the transaction that took over (lease) or refunded the reservation has committed.
    pub fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.armed || self.bytes == 0 {
            return;
        }
        let (db, user, bytes) = (
            self.db.clone(),
            std::mem::take(&mut self.user_id),
            self.bytes,
        );
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                bytes,
                "reservation not refunded (no runtime); fixed at next startup"
            );
            return;
        };
        rt.spawn(async move {
            let res = async {
                let mut tx = db.begin_write().await?;
                tagdrive_db::users::refund_pending(&mut tx, &user, bytes).await?;
                tx.commit().await
            }
            .await;
            if let Err(e) = res {
                tracing::warn!(error = %e, bytes, "refunding PUT reservation failed; fixed at next startup");
            }
        });
    }
}

/// §3.6d: the commit replacing `old_size` by `new_size` must keep `used_bytes <= quota_bytes`. Shrinking or
/// unchanged usage is always allowed (a quota lowered below usage must not block deletes/shrinks).
pub async fn check_commit_quota(
    conn: &mut SqliteConnection,
    user_id: &str,
    old_size: i64,
    new_size: i64,
) -> ServiceResult<()> {
    let u = tagdrive_db::users::get(conn, user_id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if new_size > old_size && u.used_bytes - old_size + new_size > u.quota_bytes {
        return Err(ServiceError::QuotaExceeded);
    }
    Ok(())
}
