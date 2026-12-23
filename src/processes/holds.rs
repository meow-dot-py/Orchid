//! Whether a chat's own folder may be renamed (spec 03 §3.1): not while an
//! answer, a background process or a terminal of the chat has paths in it.

use crate::library::{finish_pending_rename, SessionLocks};
use crate::permissions::ExecutionController;
use crate::platform::paths::RuntimePaths;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Clone)]
pub struct FolderHolds {
    paths: Arc<RuntimePaths>,
    locks: SessionLocks,
    turns: ExecutionController,
    held: Arc<Mutex<HashMap<String, usize>>>,
}

/// Something that runs with the chat's folder in its environment.
pub struct Hold {
    of: FolderHolds,
    session_id: String,
}

impl FolderHolds {
    pub fn new(paths: Arc<RuntimePaths>, locks: SessionLocks, turns: ExecutionController) -> Self {
        Self { paths, locks, turns, held: Default::default() }
    }

    pub fn hold(&self, session_id: &str) -> Hold {
        *self.held.lock().unwrap_or_else(PoisonError::into_inner).entry(session_id.to_string()).or_default() += 1;
        Hold { of: self.clone(), session_id: session_id.to_string() }
    }

    pub fn may_rename(&self, session_id: &str) -> bool {
        !self.turns.session_busy(session_id) && !self.held.lock().unwrap_or_else(PoisonError::into_inner).contains_key(session_id)
    }

    /// Do the rename that waited, if nothing is left to wait for.
    pub async fn settle(&self, session_id: &str) {
        let lock = self.locks.lock_for(session_id);
        let _g = lock.lock().await;
        if !self.locks.is_deleted(session_id) && self.may_rename(session_id) {
            let _ = finish_pending_rename(&self.paths, session_id);
        }
    }
}

impl Hold {
    /// It ended: the folder may get its name now.
    pub async fn release(self) {
        let (of, id) = (self.of.clone(), self.session_id.clone());
        drop(self);
        of.settle(&id).await;
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = self.of.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = held.get_mut(&self.session_id) {
            *n -= 1;
            if *n == 0 {
                held.remove(&self.session_id);
            }
        }
    }
}
