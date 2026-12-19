//! Per-session async locks and delete tombstones.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Default)]
pub struct SessionLocks {
    locks: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    /// Deleted chats, with their folder once it is known.
    deleted: Arc<Mutex<HashMap<String, Option<PathBuf>>>>,
}

impl SessionLocks {
    pub fn lock_for(&self, session_id: &str) -> Arc<AsyncMutex<()>> {
        let mut g = self.locks.lock().unwrap();
        g.entry(session_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    pub fn mark_deleted(&self, session_id: &str) {
        self.deleted.lock().unwrap().entry(session_id.to_string()).or_default();
    }

    /// Where a deleted chat was, for a turn that outlives the deletion.
    pub fn set_deleted_folder(&self, session_id: &str, folder: PathBuf) {
        self.deleted.lock().unwrap().insert(session_id.to_string(), Some(folder));
    }

    pub fn deleted_folder(&self, session_id: &str) -> Option<PathBuf> {
        self.deleted.lock().unwrap().get(session_id).cloned().flatten()
    }

    pub fn unmark_deleted(&self, session_id: &str) {
        self.deleted.lock().unwrap().remove(session_id);
    }

    pub fn is_deleted(&self, session_id: &str) -> bool {
        self.deleted.lock().unwrap().contains_key(session_id)
    }
}
