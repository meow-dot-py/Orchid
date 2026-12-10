//! Per-session async locks and delete tombstones.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Default)]
pub struct SessionLocks {
    locks: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    deleted: Arc<Mutex<HashSet<String>>>,
}

impl SessionLocks {
    pub fn lock_for(&self, session_id: &str) -> Arc<AsyncMutex<()>> {
        let mut g = self.locks.lock().unwrap();
        g.entry(session_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    pub fn mark_deleted(&self, session_id: &str) {
        self.deleted.lock().unwrap().insert(session_id.to_string());
    }

    pub fn unmark_deleted(&self, session_id: &str) {
        self.deleted.lock().unwrap().remove(session_id);
    }

    pub fn is_deleted(&self, session_id: &str) -> bool {
        self.deleted.lock().unwrap().contains(session_id)
    }
}
