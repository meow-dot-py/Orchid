//! In-process event bus (spec 06 §3, decision 0004). Every turn, approval,
//! engine, session and file change becomes an event with a strictly
//! increasing `seq`. Clients hold one `GET /api/events?since=` stream and
//! filter by `session_id`; a ring buffer lets them catch up after a reconnect.

use chrono::Utc;
use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

/// Events kept for replay after a reconnect.
pub const RING_CAPACITY: usize = 2000;

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub seq: u64,
    pub at: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub data: Value,
}

struct BusState {
    next_seq: u64,
    ring: VecDeque<Event>,
}

#[derive(Clone)]
pub struct EventBus {
    state: Arc<Mutex<BusState>>,
    tx: broadcast::Sender<Event>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

/// What a new subscriber gets: missed events to replay (or a reset when they
/// fell out of the ring), then the live receiver.
pub struct Subscription {
    pub replay: Vec<Event>,
    pub reset: bool,
    pub rx: broadcast::Receiver<Event>,
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            state: Arc::new(Mutex::new(BusState {
                next_seq: 1,
                ring: VecDeque::with_capacity(RING_CAPACITY),
            })),
            tx,
        }
    }

    pub fn publish(
        &self,
        kind: &str,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        data: Value,
    ) -> u64 {
        let mut st = self.state.lock().unwrap();
        let ev = Event {
            seq: st.next_seq,
            at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            kind: kind.to_string(),
            session_id: session_id.map(str::to_string),
            turn_id: turn_id.map(str::to_string),
            data,
        };
        st.next_seq += 1;
        if st.ring.len() >= RING_CAPACITY {
            st.ring.pop_front();
        }
        st.ring.push_back(ev.clone());
        // Sent under the lock so subscribers see replay + live without gaps.
        let _ = self.tx.send(ev.clone());
        ev.seq
    }

    /// Subscribe from `since` (the last seq the client saw; `None` = live only).
    pub fn subscribe(&self, since: Option<u64>) -> Subscription {
        let st = self.state.lock().unwrap();
        let rx = self.tx.subscribe();
        let Some(since) = since else {
            return Subscription { replay: Vec::new(), reset: false, rx };
        };
        let oldest = st.ring.front().map(|e| e.seq).unwrap_or(st.next_seq);
        let reset = since + 1 < oldest || since >= st.next_seq;
        let replay = if reset {
            Vec::new()
        } else {
            st.ring.iter().filter(|e| e.seq > since).cloned().collect()
        };
        Subscription { replay, reset, rx }
    }

    /// Drop a deleted chat's events, so nobody can replay them, except the
    /// one that says it was deleted.
    pub fn forget(&self, session_id: &str) {
        self.state.lock().unwrap().ring.retain(|e| e.session_id.as_deref() != Some(session_id) || e.kind == "session.deleted");
    }

    pub fn last_seq(&self) -> u64 {
        self.state.lock().unwrap().next_seq - 1
    }
}
