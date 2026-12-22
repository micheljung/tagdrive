//! The single ownership check (plan §3.2 `authz::can_access`). Foreign resources are reported as
//! `not_found`, exactly like missing ones.

use tagdrive_core::{LabelId, NodeId};
use tagdrive_db::labels::Label;
use tagdrive_db::nodes::Node;
use tagdrive_db::SqliteConnection;

use super::{ServiceError, ServiceResult};

/// True if `user_id` may access a resource owned by `owner_id`.
pub fn can_access(user_id: &str, owner_id: &str) -> bool {
    user_id == owner_id
}

/// Load a node the user may access, else `NotFound`.
pub async fn node(conn: &mut SqliteConnection, user_id: &str, id: NodeId) -> ServiceResult<Node> {
    match tagdrive_db::nodes::get(conn, &id.to_string()).await? {
        Some(n) if can_access(user_id, &n.owner_id) => Ok(n),
        _ => Err(ServiceError::NotFound),
    }
}

/// Load a label the user may access, else `NotFound`.
pub async fn label(
    conn: &mut SqliteConnection,
    user_id: &str,
    id: LabelId,
) -> ServiceResult<Label> {
    match tagdrive_db::labels::get(conn, &id.to_string()).await? {
        Some(l) if can_access(user_id, &l.owner_id) => Ok(l),
        _ => Err(ServiceError::NotFound),
    }
}
