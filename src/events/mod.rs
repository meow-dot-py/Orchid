//! In-process event bus (spec 06 §3, decision 0004). Every turn, approval,
//! engine, session and file change becomes an event with a strictly
//! increasing `seq`. Clients hold one `GET /api/events?since=` stream and
//! filter by `session_id`; a ring buffer lets them catch up after a reconnect.

use chrono::Utc;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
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
    /// What each running turn has said so far, by chat: the ring may have
    /// lost its beginning.
    turns: HashMap<String, TurnSoFar>,
}

/// A running turn, for a page that comes in the middle of it (spec 06 §3).
#[derive(Debug, Clone, Serialize)]
pub struct TurnSoFar {
    pub turn_id: String,
    /// The last event that is in here, or came before it.
    pub seq: u64,
    /// When this was asked for, by the clock of the events' `at`.
    pub at: String,
    pub events: Vec<Event>,
}

impl TurnSoFar {
    /// Text that goes on is added to the piece before it. Such a piece
    /// carries how many it was (`n`) and when it began (`from`).
    fn add(&mut self, ev: Event) {
        // Sub-agents run at the same time: each one's text goes on after its own.
        let agent = ev.data["agent_id"].as_str();
        let before = match agent {
            None => self.events.last_mut(),
            Some(_) => self.events.iter_mut().rev().take_while(|e| !e.data["agent_id"].is_null()).find(|e| e.data["agent_id"].as_str() == agent),
        };
        if let Some(b) = before.filter(|b| b.kind == ev.kind) {
            if ev.kind.ends_with(".prompt_progress") {
                *b = ev;
                return;
            }
            if ev.kind.ends_with(".delta") && b.data["round"] == ev.data["round"] && b.data["channel"] == ev.data["channel"] {
                if let (Value::String(text), Some(more)) = (&mut b.data["text"], ev.data["text"].as_str()) {
                    text.push_str(more);
                    let n = b.data["n"].as_u64().unwrap_or(1) + 1;
                    if n == 2 {
                        b.data["from"] = json!(b.at);
                    }
                    b.data["n"] = json!(n);
                    b.seq = ev.seq;
                    b.at = ev.at;
                    return;
                }
            }
        }
        self.events.push(ev);
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[derive(Clone)]
pub struct EventBus {
    /// This start of Orchid: the next one counts from 1 again.
    run: Arc<str>,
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
    /// The last event before `rx` begins.
    pub last: u64,
    pub replay: Vec<Event>,
    pub reset: bool,
    pub rx: broadcast::Receiver<Event>,
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            run: uuid::Uuid::new_v4().simple().to_string()[..8].into(),
            state: Arc::new(Mutex::new(BusState {
                next_seq: 1,
                ring: VecDeque::with_capacity(RING_CAPACITY),
                turns: HashMap::new(),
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
            at: now(),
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
        if let (Some(chat), Some(turn)) = (session_id, turn_id) {
            let ours = st.turns.get(chat).is_some_and(|t| t.turn_id == turn);
            match kind {
                "turn.started" => {
                    st.turns.insert(chat.to_string(), TurnSoFar { turn_id: turn.to_string(), seq: 0, at: String::new(), events: vec![ev.clone()] });
                }
                // The next turn may have started before this one said so.
                "turn.finished" if ours => {
                    st.turns.remove(chat);
                }
                _ if ours => st.turns.get_mut(chat).into_iter().for_each(|t| t.add(ev.clone())),
                _ => {}
            }
        }
        // Sent under the lock so subscribers see replay + live without gaps.
        let _ = self.tx.send(ev.clone());
        ev.seq
    }

    /// How the stream names a place in it (the SSE `id`).
    pub fn place(&self, seq: u64) -> String {
        format!("{}.{seq}", self.run)
    }

    /// The seq of such a name. One of another run is ahead of everything, so
    /// whoever comes with it starts anew. A bare number counts as this run's.
    pub fn seq_of(&self, place: &str) -> Option<u64> {
        match place.split_once('.') {
            Some((run, _)) if run != &*self.run => Some(u64::MAX),
            Some((_, seq)) => seq.parse().ok(),
            None => place.parse().ok(),
        }
    }

    /// Subscribe from `since` (the last seq the client saw; `None` = live only).
    pub fn subscribe(&self, since: Option<u64>) -> Subscription {
        let st = self.state.lock().unwrap();
        let rx = self.tx.subscribe();
        let Some(since) = since else {
            return Subscription { last: st.next_seq - 1, replay: Vec::new(), reset: false, rx };
        };
        let oldest = st.ring.front().map(|e| e.seq).unwrap_or(st.next_seq);
        let reset = since.saturating_add(1) < oldest || since >= st.next_seq;
        let replay = if reset {
            Vec::new()
        } else {
            st.ring.iter().filter(|e| e.seq > since).cloned().collect()
        };
        Subscription { last: st.next_seq - 1, replay, reset, rx }
    }

    /// Drop a deleted chat's events, so nobody can replay them, except the
    /// one that says it was deleted.
    pub fn forget(&self, session_id: &str) {
        let mut st = self.state.lock().unwrap();
        st.ring.retain(|e| e.session_id.as_deref() != Some(session_id) || e.kind == "session.deleted");
        st.turns.remove(session_id);
    }

    /// The turn that runs in a chat, with all it has said. A page that hears
    /// the events after `seq` misses nothing.
    pub fn turn_so_far(&self, session_id: &str) -> Option<TurnSoFar> {
        let st = self.state.lock().unwrap();
        let mut turn = st.turns.get(session_id)?.clone();
        turn.seq = st.next_seq - 1;
        turn.at = now();
        Some(turn)
    }

    pub fn last_seq(&self) -> u64 {
        self.state.lock().unwrap().next_seq - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(bus: &EventBus, chat: &str) -> Vec<String> {
        bus.turn_so_far(chat).unwrap().events.iter().map(|e| format!("{} {}", e.kind, e.data["text"].as_str().unwrap_or("-"))).collect()
    }

    #[test]
    fn a_running_turn_is_kept_whole_and_small() {
        let bus = EventBus::new();
        let send = |kind: &str, data: Value| bus.publish(kind, Some("a"), Some("t1"), data);
        send("turn.started", json!({}));
        for i in 0..3000 {
            send("turn.delta", json!({ "round": 0, "channel": "thinking", "text": if i == 0 { "x" } else { "y" } }));
        }
        send("turn.delta", json!({ "round": 0, "channel": "content", "text": "one" }));
        send("turn.prompt_progress", json!({ "round": 1, "processed": 1 }));
        send("turn.prompt_progress", json!({ "round": 1, "processed": 2 }));
        let last = send("turn.delta", json!({ "round": 1, "channel": "content", "text": "two" }));
        let t = bus.turn_so_far("a").unwrap();
        assert_eq!((t.turn_id.as_str(), t.seq, t.events.len()), ("t1", last, 5));
        let thinking = &t.events[1].data;
        assert_eq!((thinking["text"].as_str().unwrap().len(), &thinking["n"]), (3000, &json!(3000)));
        assert!(thinking["from"].as_str().unwrap() <= t.events[1].at.as_str());
        assert_eq!(t.events[3].data["processed"], 2);
        // What everybody gets live is untouched, and other chats have none.
        assert!(bus.subscribe(Some(last - 1)).replay[0].data.get("n").is_none());
        assert!(bus.turn_so_far("b").is_none());
    }

    #[test]
    fn sub_agents_that_talk_at_once_keep_their_own_text() {
        let bus = EventBus::new();
        let send = |kind: &str, data: Value| bus.publish(kind, Some("a"), Some("t1"), data);
        send("turn.started", json!({}));
        for _ in 0..3 {
            for id in ["p", "q"] {
                send("agent.delta", json!({ "agent_id": id, "round": 0, "channel": "content", "text": id }));
            }
        }
        send("turn.tool_running", json!({ "round": 0 }));
        send("agent.delta", json!({ "agent_id": "p", "round": 0, "channel": "content", "text": "!" }));
        assert_eq!(said(&bus, "a"), ["turn.started -", "agent.delta ppp", "agent.delta qqq", "turn.tool_running -", "agent.delta !"]);
    }

    #[test]
    fn a_place_in_another_run_starts_anew() {
        let (old, new) = (EventBus::new(), EventBus::new());
        for bus in [&old, &new] {
            (0..5).for_each(|_| _ = bus.publish("x", None, None, json!({})));
        }
        // The new run is as far as the old one was: the number alone can't tell.
        let sub = new.subscribe(new.seq_of(&old.place(3)));
        assert!(sub.reset && sub.replay.is_empty() && sub.last == 5);
        let sub = new.subscribe(new.seq_of(&new.place(3)));
        assert_eq!((sub.reset, sub.replay.len()), (false, 2));
        assert_eq!((new.seq_of("3"), new.seq_of("no")), (Some(3), None));
    }

    #[test]
    fn it_goes_with_its_turn_and_with_its_chat() {
        let bus = EventBus::new();
        bus.publish("turn.started", Some("a"), Some("t1"), json!({}));
        bus.publish("turn.started", Some("a"), Some("t2"), json!({}));
        // The first one says late that it is over.
        bus.publish("turn.delta", Some("a"), Some("t1"), json!({ "text": "late" }));
        bus.publish("turn.finished", Some("a"), Some("t1"), json!({}));
        assert_eq!(said(&bus, "a"), ["turn.started -"]);
        bus.publish("turn.finished", Some("a"), Some("t2"), json!({}));
        assert!(bus.turn_so_far("a").is_none());
        bus.publish("turn.started", Some("a"), Some("t3"), json!({}));
        bus.forget("a");
        assert!(bus.turn_so_far("a").is_none());
        // A deleted chat's turn still says things while it ends.
        bus.publish("turn.delta", Some("a"), Some("t3"), json!({ "text": "late" }));
        assert!(bus.turn_so_far("a").is_none());
    }
}
