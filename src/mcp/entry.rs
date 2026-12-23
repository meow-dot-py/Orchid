//! One MCP server as it is written in `mcp.json` (spec 03 §2.3), the rules it
//! must follow, and reading the `mcpServers` JSON that servers publish.

use crate::inference::providers::is_loopback_url;
use crate::library::schema::SessionMeta;
use crate::permissions::PermissionLevel;
use crate::profile::config::AGENT_RANGES;
use crate::tools::exec_web::allow_list::{folder_applies, folder_of};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::OnceLock;

/// The longest short name of a server.
const SLUG_MAX: usize = 20;

/// Headers the protocol sets itself.
const RESERVED_HEADERS: &[&str] = &["accept", "content-type", "content-length", "host", "mcp-session-id", "mcp-protocol-version", "last-event-id"];

/// How the user set one tool of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    On,
    /// A card each time, also when the server is on `auto`.
    Ask,
    Off,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    Program { command: String, args: Vec<String>, cwd: String, env: Vec<(String, String)> },
    Address { url: String, headers: Vec<(String, String)> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Empty until Orchid saves it.
    pub id: String,
    pub slug: String,
    pub name: String,
    pub enabled: bool,
    pub level: PermissionLevel,
    pub folder: String,
    pub place: Place,
    /// Only the tools that aren't `On`.
    pub tools: BTreeMap<String, Mode>,
    pub timeout_s: Option<u64>,
    pub local_files: bool,
    pub stop_offline: bool,
    pub in_plan: bool,
    pub use_instructions: bool,
    pub never_full: bool,
}

/// A rule an entry breaks.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    /// The field to fix; empty for the whole entry.
    pub field: &'static str,
    pub reason: String,
}

impl Entry {
    pub fn group(&self) -> String {
        format!("{}{}", super::GROUP, self.id)
    }

    /// The same group as people and models write it.
    pub fn group_name(&self) -> String {
        format!("{}{}", super::GROUP, self.slug)
    }

    pub fn is_program(&self) -> bool {
        matches!(self.place, Place::Program { .. })
    }

    /// Orchid sends nothing outside this PC to reach it.
    pub fn on_this_pc(&self) -> bool {
        match &self.place {
            Place::Program { .. } => true,
            Place::Address { url, .. } => is_loopback_url(url),
        }
    }

    /// The host that gets the calls, for the card.
    pub fn host(&self) -> Option<String> {
        match &self.place {
            Place::Program { .. } => None,
            Place::Address { url, .. } => Some(url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| url.clone())),
        }
    }

    /// Where the calls go, unless a secret is part of that.
    pub fn origin(&self) -> Option<url::Origin> {
        match &self.place {
            Place::Program { .. } => None,
            Place::Address { url, .. } => url::Url::parse(url).ok().map(|u| u.origin()),
        }
    }

    /// Offline closes it.
    pub fn blocked_offline(&self) -> bool {
        !self.on_this_pc() || (self.is_program() && self.stop_offline)
    }

    pub fn mode(&self, tool: &str) -> Mode {
        self.tools.get(tool).copied().unwrap_or(Mode::On)
    }

    /// The level in force in a chat (05 §19): switched off, for another
    /// folder or locked by Plan mode; what the chat says about this server,
    /// then about all of them; the server's own level.
    pub fn level_in(&self, meta: &SessionMeta, plan_mode: bool) -> PermissionLevel {
        if !self.enabled || (plan_mode && !self.in_plan) || !folder_applies(&self.folder, &folder_of(meta)) {
            return PermissionLevel::Off;
        }
        let p = &meta.permissions;
        p.get(&self.group()).or_else(|| p.get(super::ALL)).copied().unwrap_or(self.level)
    }

    /// What decides which program runs or which address is contacted. With
    /// the same, the tools the user accepted are this server's.
    pub fn launch(&self) -> Value {
        let map = |l: &[(String, String)]| l.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<Map<_, _>>();
        match &self.place {
            Place::Program { command, args, cwd, env } => json!({ "command": command, "args": args, "cwd": cwd, "env": map(env) }),
            Place::Address { url, headers } => json!({ "url": url, "headers": map(headers) }),
        }
    }

    /// The names of the secrets it uses.
    pub fn secrets(&self) -> BTreeSet<String> {
        secrets_in(&self.launch())
    }
}

/// The names of the secrets an entry uses, also one that breaks a rule.
pub fn secrets_in(v: &Value) -> BTreeSet<String> {
    match v {
        Value::String(s) => secret_ref().captures_iter(s).map(|c| c[1].to_string()).collect(),
        Value::Array(a) => a.iter().flat_map(secrets_in).collect(),
        Value::Object(o) => o.values().flat_map(secrets_in).collect(),
        _ => BTreeSet::new(),
    }
}

/// `${secret:NAME}`.
pub(super) fn secret_ref() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\$\{secret:([A-Za-z0-9_.-]{1,64})\}").expect("valid regex"))
}

pub fn is_slug(s: &str) -> bool {
    !s.is_empty() && s.len() <= SLUG_MAX && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A ULID: it becomes a file name.
pub fn is_id(s: &str) -> bool {
    s.len() == 26 && s.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

/// A short name for `name` that none of `taken` has.
pub fn new_slug(name: &str, taken: &HashSet<String>) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    s.truncate(SLUG_MAX);
    let base = match s.trim_matches('-') {
        "" => "server",
        t => t,
    };
    let free = |s: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(s));
    if free(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| {
            let end = format!("-{n}");
            format!("{}{end}", base[..base.len().min(SLUG_MAX - end.len())].trim_end_matches('-'))
        })
        .find(|s| free(s))
        .expect("a free number")
}

/// Read one entry and check it against the rules of 05 §19. `id` and `slug`
/// may be missing: Orchid makes them when it saves.
pub fn check(raw: &Value) -> Result<Entry, Problem> {
    let bad = |field: &'static str, reason: &str| Problem { field, reason: reason.to_string() };
    if !raw.is_object() {
        return Err(bad("", "This is not a server."));
    }
    let there = |k: &str| raw.get(k).filter(|v| !v.is_null());
    let text = |k: &'static str| match there(k) {
        None => Ok(String::new()),
        Some(v) => v.as_str().map(|s| s.trim().to_string()).ok_or_else(|| bad(k, "This must be a text.")),
    };
    let flag = |k: &'static str, default: bool| match there(k) {
        None => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| bad(k, "This must be true or false.")),
    };
    let pairs = |k: &'static str| -> Result<Vec<(String, String)>, Problem> {
        let Some(v) = there(k) else { return Ok(Vec::new()) };
        let o = v.as_object().ok_or_else(|| bad(k, "This must be a list of names with a text each."))?;
        o.iter()
            .map(|(name, v)| {
                let v = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(_) | Value::Bool(_) => v.to_string(),
                    _ => return Err(bad(k, &format!("The value of `{name}` must be a text."))),
                };
                if v.contains(['\0', '\n', '\r']) {
                    return Err(bad(k, &format!("The value of `{name}` must be on one line.")));
                }
                Ok((name.trim().to_string(), v))
            })
            .collect()
    };

    let (id, slug, name) = (text("id")?, text("slug")?, text("name")?);
    if !id.is_empty() && !is_id(&id) {
        return Err(bad("id", "This id was not made by Orchid."));
    }
    if !slug.is_empty() && !is_slug(&slug) {
        return Err(bad("slug", "The short name can have letters, digits and `-`, at most 20."));
    }
    if name.is_empty() || name.contains(char::is_control) {
        return Err(bad("name", "Give it a name, on one line."));
    }
    let level = match text("level")?.as_str() {
        "" => PermissionLevel::Ask,
        l @ ("off" | "ask" | "auto") => PermissionLevel::from(l),
        _ => return Err(bad("level", "The level is `off`, `ask` or `auto`.")),
    };
    if there("folder").is_none() {
        return Err(bad("folder", "Say where it applies."));
    }
    let folder = text("folder")?;
    if !matches!(folder.as_str(), "" | "*") && !Path::new(&folder).is_absolute() {
        return Err(bad("folder", "Use a folder's full path, `*` for everywhere, or nothing for chats without a linked folder."));
    }

    let place = match text("type")?.as_str() {
        "stdio" => {
            let command = text("command")?;
            if command.is_empty() {
                return Err(bad("command", "Say which program to run."));
            }
            let args = match there("args") {
                None => Vec::new(),
                Some(v) => v
                    .as_array()
                    .and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect::<Option<Vec<_>>>())
                    .ok_or_else(|| bad("args", "The arguments must be a list of texts."))?,
            };
            if command.contains('\0') || args.iter().any(|a| a.contains('\0')) {
                return Err(bad("args", "An argument holds a character no program can get."));
            }
            let cwd = text("cwd")?;
            if !cwd.is_empty() && !Path::new(&cwd).is_absolute() {
                return Err(bad("cwd", "Use the folder's full path."));
            }
            let env = pairs("env")?;
            if let Some((k, _)) = env.iter().find(|(k, _)| k.is_empty() || k.contains(['=', '\0'])) {
                return Err(bad("env", &format!("`{k}` can't be the name of a variable.")));
            }
            Place::Program { command, args, cwd, env }
        }
        "http" | "streamable-http" | "streamable_http" => {
            let url = text("url")?;
            // A secret can stand in it.
            let shape = secret_ref().replace_all(&url, "x");
            if !url::Url::parse(&shape).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) {
                return Err(bad("url", "Use a full address that starts with http:// or https://."));
            }
            // Who gets the calls has to be readable: Orchid asks about it.
            if url::Url::parse(&url).is_err() {
                return Err(bad("url", "The server's name and port can't be a secret. Write them out; a secret can stand in the rest of the address."));
            }
            let headers = pairs("headers")?;
            for (k, _) in &headers {
                if RESERVED_HEADERS.contains(&k.to_ascii_lowercase().as_str()) {
                    return Err(bad("headers", &format!("`{k}` is set by the protocol itself.")));
                }
                if reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_err() {
                    return Err(bad("headers", &format!("`{k}` can't be the name of a header.")));
                }
            }
            Place::Address { url, headers }
        }
        "sse" => return Err(bad("type", "This server uses the old HTTP+SSE transport, which Orchid doesn't support. Look in its page for a \"streamable HTTP\" address.")),
        _ => return Err(bad("type", "The type is `stdio` (a program on this PC) or `http` (an address).")),
    };

    let mut tools = BTreeMap::new();
    if let Some(v) = there("tools") {
        for (tool, mode) in v.as_object().ok_or_else(|| bad("tools", "This must be a list of tools with `ask` or `off`."))? {
            match mode.as_str() {
                Some("on") => {}
                Some("ask") => _ = tools.insert(tool.clone(), Mode::Ask),
                Some("off") => _ = tools.insert(tool.clone(), Mode::Off),
                _ => return Err(bad("tools", &format!("`{tool}` can be `on`, `ask` or `off`."))),
            }
        }
    }
    let timeout_s = match there("timeout_s") {
        None => None,
        Some(v) => {
            let (min, max) = AGENT_RANGES.iter().find(|r| r.field == "limits.mcp_timeout_s").map_or((1, u64::MAX), |r| (r.min, r.max));
            Some(v.as_u64().filter(|n| (min..=max).contains(n)).ok_or_else(|| bad("timeout_s", &format!("Between {min} and {max} seconds.")))?)
        }
    };
    let e = Entry {
        id,
        slug,
        name,
        enabled: flag("enabled", true)?,
        level,
        folder,
        place,
        tools,
        timeout_s,
        local_files: flag("local_files", false)?,
        stop_offline: flag("stop_offline", false)?,
        in_plan: flag("in_plan", false)?,
        use_instructions: flag("use_instructions", false)?,
        never_full: flag("never_full", false)?,
    };
    if e.local_files && !e.on_this_pc() {
        return Err(bad("local_files", "Only for a server on this PC."));
    }
    // `${secret:…` that isn't one would reach the server as it is.
    if secret_ref().replace_all(&e.launch().to_string(), "").contains("${secret:") {
        return Err(bad("", "A secret is written as `${secret:NAME}`, with letters, digits, `_`, `-` or `.` in the name."));
    }
    Ok(e)
}

// ---- pasted JSON ----------------------------------------------------------------

/// A value in the pasted text that looks like a key. The API doesn't send it
/// back, nor what is around it, which may be another key: whoever has the text
/// reads it at `path`, from `start` to `end` as JavaScript counts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Found {
    /// Which of the entries.
    pub entry: usize,
    pub name: String,
    pub path: Vec<Value>,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct Pasted {
    pub entries: Vec<Value>,
    pub secrets_found: Vec<Found>,
    pub problems: Vec<Value>,
}

/// Read the JSON that servers publish: `{"mcpServers": {name: {…}}}`, VS
/// Code's `{"servers": …}`, the inner map, or one server alone.
pub fn parse_pasted(text: &str) -> Result<Pasted, String> {
    let doc: Value = serde_json::from_str(text.trim().trim_start_matches('\u{feff}')).map_err(|e| format!("This is not valid JSON: {e}."))?;
    let is_server = |v: &Value| ["command", "url", "serverUrl"].iter().any(|k| v.get(k).is_some_and(Value::is_string));
    let mut list: Vec<(Vec<Value>, String, &Value)> = Vec::new();
    if is_server(&doc) {
        list.push((Vec::new(), String::new(), &doc));
    } else {
        let outer = ["mcpServers", "servers"].into_iter().find(|k| doc.get(k).is_some_and(Value::is_object));
        let map = outer.map_or(&doc, |k| &doc[k]);
        for (name, v) in map.as_object().into_iter().flatten().filter(|(_, v)| v.is_object()) {
            list.push((outer.iter().map(|k| json!(k)).chain([json!(name)]).collect(), name.clone(), v));
        }
    }
    if list.is_empty() {
        return Err("There is no server in this text. Paste the block that starts with \"mcpServers\".".into());
    }
    let mut out = Pasted::default();
    for (path, name, v) in list {
        let i = out.entries.len();
        let mut e = Map::from_iter([("name".to_string(), json!(name)), ("folder".to_string(), json!("*"))]);
        let url = ["url", "serverUrl"].into_iter().find(|k| v.get(k).is_some_and(Value::is_string));
        let mut kept = vec![];
        if let Some(k) = url.filter(|_| v.get("command").is_none()) {
            let sse = v.get("type").or(v.get("transport")).and_then(Value::as_str) == Some("sse");
            e.insert("type".into(), json!(if sse { "sse" } else { "http" }));
            e.insert("url".into(), v[k].clone());
            kept.push("headers");
        } else {
            e.insert("type".into(), json!("stdio"));
            kept.extend(["command", "args", "cwd", "env"]);
        }
        if name.is_empty() {
            let from = v.get("command").or(url.map(|k| &v[k])).and_then(Value::as_str).unwrap_or("Server");
            e.insert("name".into(), json!(from));
        }
        for k in kept {
            if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
                e.insert(k.into(), x.clone());
            }
        }
        if v.get("disabled") == Some(&json!(true)) {
            e.insert("enabled".into(), json!(false));
        }
        let mut e = Value::Object(e);
        for mut f in take_secrets(&mut e) {
            f.entry = i;
            f.path = path.iter().cloned().chain(f.path).collect();
            out.secrets_found.push(f);
        }
        if let Err(p) = check(&e) {
            out.problems.push(json!({ "entry": i, "field": p.field, "reason": p.reason }));
        } else if ["${input:", "${env:", "${workspaceFolder"].iter().any(|t| e.to_string().contains(t)) {
            out.problems.push(json!({ "entry": i, "field": "", "reason": "It holds a `${…}` that only another program understands. Replace it with the value itself, or with `${secret:NAME}`." }));
        }
        out.entries.push(e);
    }
    Ok(out)
}

fn looks_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    super::shipped().secret_names.iter().any(|s| name.contains(s.as_str()))
}

/// A name for the key of `from` that no other has.
fn free_name(from: &str, found: &[Found]) -> String {
    let base: String = from.trim_start_matches('-').chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).take(60).collect();
    std::iter::once(base.clone()).chain((2..).map(|n| format!("{base}_{n}"))).find(|n| !found.iter().any(|f| f.name == *n)).expect("a free name")
}

/// How long JavaScript says it is.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The keys in the query of an address, by the names of its parts.
fn take_from_url(v: &mut Value, path: Vec<Value>, found: &mut Vec<Found>) {
    let Some(text) = v.as_str().filter(|t| t.contains("://")).map(str::to_string) else { return };
    let Some(query) = text.find('?').map(|i| i + 1) else { return };
    let end = text[query..].find('#').map_or(text.len(), |i| query + i);
    let (mut out, mut at) = (text[..query].to_string(), query);
    for part in text[query..end].split_inclusive('&') {
        let bare = part.trim_end_matches('&');
        match bare.split_once('=').filter(|(k, key)| looks_secret(k) && !key.is_empty() && !key.contains("${")) {
            Some((k, _)) => {
                let (from, to) = (at + k.len() + 1, at + bare.len());
                let name = free_name(k, found);
                out.push_str(&format!("{k}=${{secret:{name}}}{}", &part[bare.len()..]));
                found.push(Found { entry: 0, name, path: path.clone(), start: units(&text[..from]), end: units(&text[..to]) });
            }
            None => out.push_str(part),
        }
        at += part.len();
    }
    out.push_str(&text[end..]);
    *v = json!(out);
}

/// Put `${secret:NAME}` where the entry holds a key: in variables and headers
/// by their name, after a flag like `--api-key`, in a header given as an
/// argument, and in the query of an address.
fn take_secrets(e: &mut Value) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    if let Some(url) = e.get_mut("url") {
        take_from_url(url, vec![json!("url")], &mut found);
    }
    for (i, a) in e.get_mut("args").and_then(Value::as_array_mut).into_iter().flatten().enumerate() {
        take_from_url(a, vec![json!("args"), json!(i)], &mut found);
    }
    let mut take = |name: &str, value: &mut Value, path: Vec<Value>, start: usize| {
        let Some(text) = value.as_str().map(str::to_string) else { return };
        let (before, rest) = text.split_at(start);
        // `Authorization: Bearer x`: the key is what follows the scheme.
        let scheme = rest.split_once(' ').filter(|(s, k)| !k.trim().is_empty() && ["bearer", "basic", "token"].contains(&s.to_ascii_lowercase().as_str()));
        let prefix = format!("{before}{}", scheme.map(|(s, _)| format!("{s} ")).unwrap_or_default());
        let key = &text[prefix.len()..];
        if key.trim().is_empty() || key.contains("${") {
            return;
        }
        let name = free_name(name, &found);
        *value = json!(format!("{prefix}${{secret:{name}}}"));
        found.push(Found { entry: 0, name, path, start: units(&prefix), end: units(&text) });
    };
    for field in ["env", "headers"] {
        for (k, v) in e.get_mut(field).and_then(Value::as_object_mut).into_iter().flatten() {
            if looks_secret(k) {
                take(k, v, vec![json!(field), json!(k)], 0);
            }
        }
    }
    let args = e.get_mut("args").and_then(Value::as_array_mut);
    let mut flag: Option<String> = None;
    let mut header = false;
    for (i, a) in args.into_iter().flatten().enumerate() {
        let text = a.as_str().unwrap_or("").to_string();
        // `--header "Authorization: Bearer x"`, in one argument or two.
        let start = if std::mem::take(&mut header) { Some(0) } else { ["--header=", "-H="].iter().find(|f| text.starts_with(**f)).map(|f| f.len()) };
        if let Some((start, (name, value))) = start.and_then(|s| Some((s, text[s..].split_once(':')?))).filter(|(_, (n, _))| looks_secret(n)) {
            let key = start + name.len() + 1 + (value.len() - value.trim_start().len());
            take(name, a, vec![json!("args"), json!(i)], key);
            continue;
        }
        header = text == "--header" || text == "-H";
        if let Some(f) = flag.take().filter(|_| !text.starts_with('-')) {
            take(&f, a, vec![json!("args"), json!(i)], 0);
        } else if let Some((f, _)) = text.split_once('=').filter(|(f, _)| f.starts_with("--") && looks_secret(f)) {
            take(f, a, vec![json!("args"), json!(i)], f.len() + 1);
        } else if text.starts_with("--") && looks_secret(&text) {
            flag = Some(text);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(over: Value) -> Value {
        let mut e = json!({ "name": "S", "folder": "*", "type": "stdio", "command": "x" });
        for (k, v) in over.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    }

    #[test]
    fn rules() {
        assert!(check(&program(json!({}))).is_ok());
        for (over, field) in [
            (json!({ "id": "..\\\\x" }), "id"),
            (json!({ "slug": "a_b" }), "slug"),
            (json!({ "slug": "a".repeat(21) }), "slug"),
            (json!({ "name": " " }), "name"),
            (json!({ "level": "always" }), "level"),
            (json!({ "folder": null }), "folder"),
            (json!({ "folder": "src" }), "folder"),
            (json!({ "type": "sse", "url": "https://x.test/sse" }), "type"),
            (json!({ "type": null }), "type"),
            (json!({ "command": "" }), "command"),
            (json!({ "args": "-y" }), "args"),
            (json!({ "cwd": "sub" }), "cwd"),
            (json!({ "env": { "A=B": "1" } }), "env"),
            (json!({ "env": { "A": ["1"] } }), "env"),
            (json!({ "type": "http" }), "url"),
            (json!({ "type": "http", "url": "ftp://x.test" }), "url"),
            (json!({ "type": "http", "url": "https://x.test", "headers": { "Accept": "a" } }), "headers"),
            (json!({ "type": "http", "url": "https://x.test", "headers": { "a b": "a" } }), "headers"),
            (json!({ "type": "http", "url": "https://x.test", "local_files": true }), "local_files"),
            (json!({ "tools": { "a": "never" } }), "tools"),
            (json!({ "timeout_s": 0 }), "timeout_s"),
            (json!({ "enabled": 1 }), "enabled"),
            (json!({ "args": ["${secret:A B}"] }), ""),
        ] {
            assert_eq!(check(&program(over.clone())).unwrap_err().field, field, "{over}");
        }
        let e = check(&program(json!({ "env": { "T": "${secret:T}" }, "args": ["--k=${secret:K}"], "tools": { "a": "on", "b": "off" } }))).unwrap();
        assert_eq!(e.secrets().into_iter().collect::<Vec<_>>(), ["K", "T"]);
        assert!(e.mode("a") == Mode::On && e.mode("b") == Mode::Off && e.on_this_pc() && !e.blocked_offline());
    }

    #[test]
    fn where_it_runs() {
        let at = |url: &str| check(&program(json!({ "type": "http", "url": url }))).unwrap();
        assert!(at("http://127.0.0.1:9/mcp").on_this_pc() && !at("http://192.168.1.2/mcp").on_this_pc());
        // A host that only the secret knows counts as outside.
        for url in ["http://${secret:HOST}/mcp", "http://x.${secret:HOST}/mcp", "http://127.0.0.1:${secret:PORT}/mcp"] {
            assert!(check(&json!({ "name": "S", "folder": "*", "type": "http", "url": url })).is_err(), "{url}");
        }
        assert_eq!(at("https://api.x.test/mcp?k=${secret:K}").host().unwrap(), "api.x.test");
    }

    #[test]
    fn short_names() {
        let taken = HashSet::from(["github".to_string(), "a-very-long-name-ind".to_string()]);
        assert_eq!(new_slug("Unity (dev)", &taken), "unity-dev");
        assert_eq!(new_slug("GitHub", &taken), "github-2");
        assert_eq!(new_slug("A very long name indeed", &taken), "a-very-long-name-i-2");
        assert_eq!(new_slug("ñ!", &taken), "server");
    }

    #[test]
    fn pasting() {
        let p = parse_pasted(
            r#"{"mcpServers": {
                "gh": {"command": "npx", "args": ["-y", "srv", "--api-key", "abc123", "--token=def456"], "env": {"GITHUB_TOKEN": "ghp_x", "LEVEL": "info"}},
                "docs": {"type": "http", "url": "https://d.test/mcp", "headers": {"Authorization": "Bearer zzz", "X-Mode": "a"}},
                "old": {"type": "sse", "url": "https://o.test/sse"}
            }}"#,
        )
        .unwrap();
        let of = |name: &str| p.entries.iter().find(|e| e["name"] == name).unwrap();
        assert_eq!(of("gh")["env"], json!({ "GITHUB_TOKEN": "${secret:GITHUB_TOKEN}", "LEVEL": "info" }));
        assert_eq!(of("gh")["args"], json!(["-y", "srv", "--api-key", "${secret:API_KEY}", "--token=${secret:TOKEN}"]));
        assert_eq!(of("docs")["headers"]["Authorization"], "Bearer ${secret:AUTHORIZATION}");
        assert!(p.problems.len() == 1 && p.problems[0]["field"] == "type");
        let auth = p.secrets_found.iter().find(|f| f.name == "AUTHORIZATION").unwrap();
        assert_eq!((json!(auth.path), auth.start, auth.end), (json!(["mcpServers", "docs", "headers", "Authorization"]), 7, 10));
        assert!(!json!(p).to_string().contains("ghp_x") && !json!(p).to_string().contains("def456"));
        // In an address, and in a header given as an argument.
        let text = r#"{"mcpServers": {
            "web": {"url": "https://ñ.test/mcp?mode=a&tavilyApiKey=k-1&token=k-2#x"},
            "far": {"command": "npx", "args": ["mcp-remote", "https://r.test/?api_key=k-3", "--header", "Authorization: Bearer k-4", "-H", "X-Mode: a", "--header=X-Api-Key:k-5"]}
        }}"#;
        let p = parse_pasted(text).unwrap();
        let of = |name: &str| p.entries.iter().find(|e| e["name"] == name).unwrap();
        assert_eq!(of("web")["url"], "https://ñ.test/mcp?mode=a&tavilyApiKey=${secret:TAVILYAPIKEY}&token=${secret:TOKEN}#x");
        assert_eq!(
            of("far")["args"],
            json!(["mcp-remote", "https://r.test/?api_key=${secret:API_KEY}", "--header", "Authorization: Bearer ${secret:AUTHORIZATION}", "-H", "X-Mode: a", "--header=X-Api-Key:${secret:X_API_KEY}"])
        );
        assert!(!json!(p).to_string().contains("k-"), "not next to another key either");
        // Read back as the page does.
        let doc: Value = serde_json::from_str(text).unwrap();
        let mut keys: Vec<String> = p.secrets_found.iter().map(|f| {
            let whole = f.path.iter().fold(&doc, |v, k| k.as_u64().map_or_else(|| &v[k.as_str().unwrap()], |i| &v[i as usize]));
            let u: Vec<u16> = whole.as_str().unwrap().encode_utf16().collect();
            String::from_utf16(&u[f.start..f.end]).unwrap()
        }).collect();
        keys.sort();
        assert_eq!(keys, ["k-1", "k-2", "k-3", "k-4", "k-5"]);
        // One server alone, and text that is none.
        assert_eq!(parse_pasted(r#"{"command":"uvx","args":["m"]}"#).unwrap().entries[0]["name"], "uvx");
        assert!(parse_pasted("{").is_err() && parse_pasted(r#"{"a":1}"#).is_err());
    }
}
