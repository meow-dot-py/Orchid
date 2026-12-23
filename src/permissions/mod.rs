use crate::platform::win_job::WindowsJobObject;
use crate::profile::defaults::{config_value, section};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const PERM_GROUPS: &[&str] = &[
    "calc",
    "recaps",
    "files_read",
    "files_write",
    "run_python",
    "shell",
    "web_search",
    "fetch_url",
    "skills",
    "questions",
];

pub const PLAN_LOCKED_GROUPS: &[&str] = &["files_write", "run_python", "shell"];

/// Permission level of a tool group (wire: `off|ask|auto`; the old `confirm`
/// is read as `ask`). Unknown strings read as `Off`, so a damaged session or
/// preset can never widen access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum PermissionLevel {
    Off,
    Ask,
    Auto,
}

impl PermissionLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::Auto => "auto",
        }
    }

    /// Lenient parse: anything unrecognized is `Off`.
    pub fn parse_lenient(raw: &str) -> Self {
        match raw.trim() {
            "ask" | "confirm" => Self::Ask,
            "auto" => Self::Auto,
            _ => Self::Off,
        }
    }
}

impl From<&str> for PermissionLevel {
    fn from(raw: &str) -> Self {
        Self::parse_lenient(raw)
    }
}

impl From<String> for PermissionLevel {
    fn from(raw: String) -> Self {
        Self::parse_lenient(&raw)
    }
}

impl From<PermissionLevel> for &'static str {
    fn from(level: PermissionLevel) -> Self {
        level.as_str()
    }
}

impl fmt::Display for PermissionLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq<&str> for PermissionLevel {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// Session permission matrix: tool group -> level.
pub type PermissionMap = BTreeMap<String, PermissionLevel>;

/// Shipped permission defaults (`defaults/config.json` -> `permission_defaults`).
/// New sessions use the user's `config.json` copy; this map is the fallback
/// for a group that is missing from a session's map.
pub fn default_permissions() -> PermissionMap {
    static DEFAULTS: OnceLock<PermissionMap> = OnceLock::new();
    DEFAULTS
        .get_or_init(|| section(config_value(), "permission_defaults"))
        .clone()
}

pub fn effective_permission(
    group: &str,
    session_perms: &PermissionMap,
    plan_mode: bool,
) -> PermissionLevel {
    if plan_mode && PLAN_LOCKED_GROUPS.contains(&group) {
        return PermissionLevel::Off;
    }
    // The task list is the model's own scratchpad: always on (spec 05 §5).
    if group == "tasks" {
        return PermissionLevel::Auto;
    }
    session_perms.get(group).copied().unwrap_or_else(|| {
        default_permissions()
            .get(group)
            .copied()
            .unwrap_or(PermissionLevel::Off)
    })
}

/// Why a turn could not start (wire codes `turn_active` / `engine_busy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnRejected {
    TurnActive,
    EngineBusy,
}

impl TurnRejected {
    pub fn code(self) -> &'static str {
        match self {
            Self::TurnActive => "turn_active",
            Self::EngineBusy => "engine_busy",
        }
    }
    pub fn message(self) -> &'static str {
        match self {
            Self::TurnActive => "A turn is already running for this session",
            Self::EngineBusy => "Another turn is using the engine",
        }
    }
}

pub struct ApprovalHandle {
    pub approval_id: String,
    pub rx: oneshot::Receiver<bool>,
}

struct ApprovalEntry {
    session_id: String,
    group: String,
    /// The command a `run_command` approval would run (for Always allow).
    command: Option<String>,
    /// And whether it would go on in the background.
    background: bool,
    /// What "in this chat" can mean on a private-file card (05-agent §5.1).
    in_chat: Vec<String>,
    /// Which of those the user picked.
    picked: Option<String>,
    tx: Option<oneshot::Sender<bool>>,
}

/// A question card waiting for its answers (05-agent §16).
pub struct QuestionHandle {
    pub question_id: String,
    pub rx: oneshot::Receiver<String>,
}

struct QuestionEntry {
    session_id: String,
    questions: serde_json::Value,
    tx: Option<oneshot::Sender<String>>,
}

struct ActiveProcess {
    session_id: String,
    job: Option<WindowsJobObject>,
    cancel: CancellationToken,
}

impl ActiveProcess {
    fn kill(&mut self) -> bool {
        self.cancel.cancel();
        self.job.take().map(|mut job| job.close()).is_some()
    }
}

/// A registered subprocess. Dropping it ends the process and everything it
/// started, also when the call that waited for it is dropped.
pub struct ProcessGuard {
    ctrl: ExecutionController,
    id: u64,
    /// Cancelled when the user stops the chat.
    pub cancel: CancellationToken,
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let entry = self.ctrl.inner.lock().unwrap_or_else(|e| e.into_inner()).processes.remove(&self.id);
        if let Some(mut p) = entry {
            p.kill();
        }
    }
}

#[derive(Default)]
struct ControllerState {
    cancel_tokens: HashMap<String, CancellationToken>,
    /// turn_id -> session_id for the active turns.
    turns: HashMap<String, String>,
    /// Sessions whose running turn uses the local engine (one at a time).
    engine_sessions: std::collections::HashSet<String>,
    approvals: HashMap<String, ApprovalEntry>,
    questions: HashMap<String, QuestionEntry>,
    /// One entry per process: a chat can have several (parallel sub-agents).
    processes: HashMap<u64, ActiveProcess>,
    next_process: u64,
}

#[derive(Clone, Default)]
pub struct ExecutionController {
    inner: Arc<Mutex<ControllerState>>,
}

impl ExecutionController {
    pub fn new() -> Self {
        Self::default()
    }

    /// A turn is running in this session.
    pub fn session_busy(&self, session_id: &str) -> bool {
        self.inner.lock().unwrap().cancel_tokens.contains_key(session_id)
    }

    /// A turn is using the local engine.
    pub fn busy(&self) -> bool {
        let guard = self.inner.lock().unwrap();
        !guard.engine_sessions.is_empty()
    }

    /// Start a turn: one per session, and only one at a time on the local
    /// engine (`uses_engine`). Cloud turns run alongside. Atomic: two
    /// concurrent sends cannot both succeed.
    pub fn start_turn(&self, session_id: &str, turn_id: &str, uses_engine: bool) -> Result<CancellationToken, TurnRejected> {
        let mut guard = self.inner.lock().unwrap();
        if guard.cancel_tokens.contains_key(session_id) {
            return Err(TurnRejected::TurnActive);
        }
        if uses_engine && !guard.engine_sessions.is_empty() {
            return Err(TurnRejected::EngineBusy);
        }
        if uses_engine {
            guard.engine_sessions.insert(session_id.to_string());
        }
        let token = CancellationToken::new();
        guard
            .cancel_tokens
            .insert(session_id.to_string(), token.clone());
        guard.turns.insert(turn_id.to_string(), session_id.to_string());
        Ok(token)
    }

    pub fn session_of_turn(&self, turn_id: &str) -> Option<String> {
        self.inner.lock().unwrap().turns.get(turn_id).cloned()
    }

    pub fn cancel_turn(&self, turn_id: &str) -> bool {
        match self.session_of_turn(turn_id) {
            Some(sid) => self.cancel_session(&sid),
            None => false,
        }
    }

    /// Resolve an approval only if it belongs to `turn_id`'s session.
    pub fn resolve_turn_approval(&self, turn_id: &str, approval_id: &str, approved: bool) -> bool {
        let Some(sid) = self.session_of_turn(turn_id) else {
            return false;
        };
        let belongs = self
            .inner
            .lock()
            .unwrap()
            .approvals
            .get(approval_id)
            .map(|e| e.session_id == sid)
            .unwrap_or(false);
        belongs && self.resolve_approval(approval_id, approved)
    }

    /// A card's questions, if `question_id` waits in `turn_id`'s session.
    pub fn pending_question(&self, turn_id: &str, question_id: &str) -> Option<serde_json::Value> {
        let sid = self.session_of_turn(turn_id)?;
        let guard = self.inner.lock().unwrap();
        guard.questions.get(question_id).filter(|e| e.session_id == sid && e.tx.is_some()).map(|e| e.questions.clone())
    }

    pub fn create_question(&self, session_id: &str, questions: serde_json::Value) -> QuestionHandle {
        let qid = Uuid::new_v4().simple().to_string()[..12].to_string();
        let (tx, rx) = oneshot::channel();
        self.inner.lock().unwrap().questions.insert(qid.clone(), QuestionEntry { session_id: session_id.to_string(), questions, tx: Some(tx) });
        QuestionHandle { question_id: qid, rx }
    }

    /// Give a card its answer (the text the model gets).
    pub fn answer_question(&self, question_id: &str, text: String) -> bool {
        let mut guard = self.inner.lock().unwrap();
        match guard.questions.get_mut(question_id).and_then(|e| e.tx.take()) {
            Some(tx) => tx.send(text).is_ok(),
            None => false,
        }
    }

    pub fn pop_question(&self, question_id: &str) {
        self.inner.lock().unwrap().questions.remove(question_id);
    }

    pub fn end_turn(&self, session_id: &str) {
        let mut guard = self.inner.lock().unwrap();
        guard.questions.retain(|_, e| e.session_id != session_id);
        guard.cancel_tokens.remove(session_id);
        guard.engine_sessions.remove(session_id);
        guard.turns.retain(|_, sid| sid != session_id);
        guard.processes.values_mut().filter(|p| p.session_id == session_id).for_each(|p| {
            p.kill();
        });
        let stale: Vec<String> = guard
            .approvals
            .iter()
            .filter(|(_, e)| e.session_id == session_id)
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            if let Some(mut entry) = guard.approvals.remove(&k) {
                if let Some(tx) = entry.tx.take() {
                    let _ = tx.send(false);
                }
            }
        }
    }

    pub fn is_cancelled(&self, session_id: &str) -> bool {
        let guard = self.inner.lock().unwrap();
        guard
            .cancel_tokens
            .get(session_id)
            .map(|t| t.is_cancelled())
            .unwrap_or(false)
    }

    pub fn get_cancel_token(&self, session_id: &str) -> Option<CancellationToken> {
        let guard = self.inner.lock().unwrap();
        guard.cancel_tokens.get(session_id).cloned()
    }

    pub fn create_approval(&self, session_id: &str, group: &str) -> ApprovalHandle {
        let aid = Uuid::new_v4().simple().to_string()[..12].to_string();
        let (tx, rx) = oneshot::channel();
        let mut guard = self.inner.lock().unwrap();
        guard.approvals.insert(
            aid.clone(),
            ApprovalEntry {
                session_id: session_id.to_string(),
                group: group.to_string(),
                command: None,
                background: false,
                in_chat: Vec::new(),
                picked: None,
                tx: Some(tx),
            },
        );
        ApprovalHandle {
            approval_id: aid,
            rx,
        }
    }

    pub fn set_approval_command(&self, approval_id: &str, command: &str, background: bool) {
        if let Some(e) = self.inner.lock().unwrap().approvals.get_mut(approval_id) {
            (e.command, e.background) = (Some(command.to_string()), background);
        }
    }

    /// The session and command of a `run_command` approval still waiting in
    /// `turn_id`'s session, and whether it is for the background.
    pub fn pending_approval_command(&self, turn_id: &str, approval_id: &str) -> Option<(String, Option<String>, bool)> {
        let sid = self.session_of_turn(turn_id)?;
        let guard = self.inner.lock().unwrap();
        let e = guard.approvals.get(approval_id).filter(|e| e.session_id == sid && e.tx.is_some())?;
        Some((sid.clone(), e.command.clone(), e.background))
    }

    /// What the card offers to remember: `file`, `folder`.
    pub fn set_approval_in_chat(&self, approval_id: &str, offers: &[&str]) {
        if let Some(e) = self.inner.lock().unwrap().approvals.get_mut(approval_id) {
            e.in_chat = offers.iter().map(|s| s.to_string()).collect();
        }
    }

    /// Note the user's "in this chat" on an approval still waiting in
    /// `turn_id`'s session. `None`: no such approval; `Some(false)`: its card
    /// doesn't offer that.
    pub fn pick_in_chat(&self, turn_id: &str, approval_id: &str, what: &str) -> Option<bool> {
        let sid = self.session_of_turn(turn_id)?;
        let mut guard = self.inner.lock().unwrap();
        let e = guard.approvals.get_mut(approval_id).filter(|e| e.session_id == sid && e.tx.is_some())?;
        let offered = e.in_chat.iter().any(|o| o == what);
        if offered {
            e.picked = Some(what.to_string());
        }
        Some(offered)
    }

    pub fn resolve_approval(&self, approval_id: &str, approved: bool) -> bool {
        let mut guard = self.inner.lock().unwrap();
        if let Some(entry) = guard.approvals.get_mut(approval_id) {
            if let Some(tx) = entry.tx.take() {
                let _ = tx.send(approved);
                return true;
            }
        }
        false
    }

    /// Forget an answered approval; returns what the user asked to remember.
    pub fn pop_approval(&self, approval_id: &str) -> Option<String> {
        let mut guard = self.inner.lock().unwrap();
        guard.approvals.remove(approval_id).and_then(|e| e.picked)
    }

    /// Decline the cards still waiting that `gone` picks, by session and
    /// permission group: what they ask for may no longer run.
    pub fn revoke(&self, gone: impl Fn(&str, &str) -> bool) {
        let mut guard = self.inner.lock().unwrap();
        for entry in guard.approvals.values_mut().filter(|e| e.tx.is_some()) {
            if gone(&entry.session_id, &entry.group) {
                if let Some(tx) = entry.tx.take() {
                    let _ = tx.send(false);
                }
            }
        }
    }

    /// The process ends with the returned guard, on Stop, or at once if the
    /// chat was stopped while it was starting.
    pub fn register_process(&self, session_id: &str, job: WindowsJobObject) -> ProcessGuard {
        let mut guard = self.inner.lock().unwrap();
        let cancel = CancellationToken::new();
        let mut entry = ActiveProcess { session_id: session_id.to_string(), job: Some(job), cancel: cancel.clone() };
        if guard.cancel_tokens.get(session_id).is_some_and(|t| t.is_cancelled()) {
            entry.kill();
        }
        guard.next_process += 1;
        let id = guard.next_process;
        guard.processes.insert(id, entry);
        ProcessGuard { ctrl: self.clone(), id, cancel }
    }

    /// Cancel every active turn, pending approval and tool subprocess.
    pub fn cancel_all(&self) {
        let session_ids: Vec<String> = {
            let guard = self.inner.lock().unwrap();
            guard
                .cancel_tokens
                .keys()
                .chain(guard.processes.values().map(|p| &p.session_id))
                .chain(guard.approvals.values().map(|e| &e.session_id))
                .cloned()
                .collect()
        };
        for sid in session_ids {
            self.cancel_session(&sid);
        }
    }

    pub fn cancel_session(&self, session_id: &str) -> bool {
        let mut guard = self.inner.lock().unwrap();
        let mut hit = false;

        if let Some(tok) = guard.cancel_tokens.get(session_id) {
            tok.cancel();
            hit = true;
        }
        for p in guard.processes.values_mut().filter(|p| p.session_id == session_id) {
            hit |= p.kill();
        }
        for entry in guard.approvals.values_mut() {
            if entry.session_id == session_id {
                if let Some(tx) = entry.tx.take() {
                    let _ = tx.send(false);
                    hit = true;
                }
            }
        }
        hit
    }
}
