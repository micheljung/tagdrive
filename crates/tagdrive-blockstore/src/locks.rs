//! Striped per-hash locks serializing promote/delete (and GC probes) for the same block.

use tagdrive_core::BlockHash;
use tokio::sync::{Mutex, MutexGuard};

/// Number of stripes.
pub const STRIPES: usize = 1024;

/// 1024 striped async mutexes indexed by the leading hash bits. Hold at most one at a time.
pub struct HashLocks {
    stripes: Box<[Mutex<()>]>,
}

impl HashLocks {
    pub fn new() -> Self {
        Self {
            stripes: (0..STRIPES).map(|_| Mutex::new(())).collect(),
        }
    }

    /// Stripe used for `hash`.
    pub fn stripe(hash: &BlockHash) -> usize {
        let b = hash.as_bytes();
        (usize::from(b[0]) << 8 | usize::from(b[1])) % STRIPES
    }

    pub async fn lock(&self, hash: &BlockHash) -> MutexGuard<'_, ()> {
        self.stripes[Self::stripe(hash)].lock().await
    }
}

impl Default for HashLocks {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn same_hash_excludes_other_hash_does_not() {
        let locks = HashLocks::new();
        let a = BlockHash::from_bytes([1; 32]);
        let b = BlockHash::from_bytes([2; 32]);
        assert_ne!(HashLocks::stripe(&a), HashLocks::stripe(&b));
        let _g = locks.lock(&a).await;
        let blocked = tokio::time::timeout(Duration::from_millis(50), locks.lock(&a)).await;
        assert!(blocked.is_err());
        let _gb = tokio::time::timeout(Duration::from_millis(50), locks.lock(&b))
            .await
            .expect("different stripe must not block");
    }
}
