pub mod calc;
pub mod exec_web;
pub mod files;
pub mod recaps;

use crate::library::schema::SessionMeta;
use crate::mcp::{self, ServerTool};
use crate::permissions::{
    effective_permission, ExecutionController, PermissionLevel, PermissionMap,
};
use crate::platform::paths::RuntimePaths;
use crate::profile::config::load_config;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::sync::Arc;

/// Safety bounds for the configurable output firewall (`limits.tool_output_max_chars`):
/// data may tune the cap but never disable it or let a single result flood the context.
pub const TOOL_OUTPUT_CAP_BOUNDS: (usize, usize) = (1_000, 50_000);

/// A tool the model can call: one of Orchid's own, or one of an MCP server
/// the user added (05 §19).
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: Cow<'static, str>,
    /// Its permission group. For an MCP server's tool, `mcp:<server id>`.
    pub group: Cow<'static, str>,
    pub description: Cow<'static, str>,
    pub is_subprocess: bool,
    pub mcp: Option<Arc<ServerTool>>,
}

impl ToolDef {
    fn own(name: &'static str, group: &'static str, description: &'static str, is_subprocess: bool) -> Self {
        Self { name: name.into(), group: group.into(), description: description.into(), is_subprocess, mcp: None }
    }
}

impl ToolDef {
    /// Its group as people, hooks and models write it.
    pub fn group_name(&self) -> Cow<'static, str> {
        self.mcp.as_ref().map_or_else(|| self.group.clone(), |t| t.server.group_name().into())
    }
}

impl From<Arc<ServerTool>> for ToolDef {
    fn from(t: Arc<ServerTool>) -> Self {
        Self {
            name: t.full_name.clone().into(),
            group: t.server.group().into(),
            description: t.description.clone().into(),
            is_subprocess: false,
            mcp: Some(t),
        }
    }
}

/// Orchid's own tools.
pub fn all_tool_defs() -> Vec<ToolDef> {
    vec![
        ToolDef::own(
            "calc",
            "calc",
            "Exact math and dates. Operators + - * / ** % and parentheses; sqrt, pow, factorial, sin, cos, tan, asin, acos, atan, log, ln, exp, floor, ceil, round, min, max, sum, pi. Dates: date(2026, 12, 10) + timedelta(days=90) (also weeks, hours, minutes, seconds). Separate several expressions with ';'. Symbolic algebra: use run_python.",
            false,
        ),
        ToolDef::own(
            "edit_file",
            "files_write",
            "Replace exact literal text in a workspace file (files/… or @/… for the linked folder): old_text/new_text for one change, or edits: [{old_text, new_text}, …] for several in one call (applied in order, each must match exactly once, all or nothing).",
            false,
        ),
        ToolDef::own(
            "fetch_url",
            "fetch_url",
            "Fetch a public HTTP/HTTPS URL and extract clean Markdown (GitHub /blob/ and /raw/ URLs auto-fetch raw content; plain text and JSON stay verbatim). Use this to read the full source page (docs, release notes, articles) when web_search snippets are not enough or when the user gives a URL. For large pages, pass offset (and optionally max_chars) to paginate.",
            false,
        ),
        ToolDef::own(
            "list_files",
            "files_read",
            "List workspace files: files/ (session files) and @/ (the linked folder, if any). Optional root (\"files\" or \"@\"), glob (e.g. \"**/*.rs\"), path (start below the root, e.g. \"src\") and max_depth (folder levels below path).",
            false,
        ),
        ToolDef::own(
            "list_recaps",
            "recaps",
            "List recaps (short summaries) of other sessions, with their ids.",
            false,
        ),
        ToolDef::own(
            "read_file",
            "files_read",
            "Read paginated lines of a workspace file, files/… or @/… (.txt, .md, code, .pdf, .docx, .xlsx, .pptx).",
            false,
        ),
        ToolDef::own(
            "read_recap",
            "recaps",
            "Read another session's full recap and its files listing, by session_id.",
            false,
        ),
        ToolDef::own(
            "run_command",
            "shell",
            "Execute a PowerShell command. It runs in the linked folder (@/) if one is linked, else inside files/: name paths from there, without the @/ or files/ prefix (python app.py, not python files/app.py). $env:ORCHID_FILES is the full path of files/. It is ended after {timeout}s.",
            true,
        ),
        ToolDef::own(
            crate::agent::processes::CHECK,
            "shell",
            "New output and state of a background command. Waits wait_s seconds (default 5, at most {max_wait}) unless it ends or prints wait_for first.",
            false,
        ),
        ToolDef::own(crate::agent::processes::STOP, "shell", "End a background command and all it started.", false),
        ToolDef::own(
            "run_python",
            "run_python",
            "Run Python code (20s timeout). It runs in the linked folder (@/) if one is linked, else inside files/: name paths from there, without the @/ or files/ prefix (open('app.py'), not open('files/app.py')). os.environ['ORCHID_FILES'] is the full path of files/.",
            true,
        ),
        ToolDef::own(
            "search_files",
            "files_read",
            "Regex search across workspace files (files/ and @/), skipping .gitignore'd and binary files; PDF, DOCX, PPTX and XLSX are searched as text. Optional glob, root (\"files\" or \"@\"), path (a folder to search in), case_insensitive, and context (0-3 lines around each hit).",
            false,
        ),
        ToolDef::own(
            "delegate",
            "agents",
            "Hand one focused task to another model (a sub-agent) and get its final answer back. It does not see this conversation: put everything it needs in task, and attach workspace files with files. Call list_models first to pick an available model. Local models can only be the one already loaded; cloud models can run several at once.",
            false,
        ),
        ToolDef::own(
            "list_models",
            "agents",
            "List the models available for delegate: id, local or cloud, thinking, vision, context, and whether each can be used right now (with the reason if not). current: true is you; reviewer: true is the user's preferred reviewer.",
            false,
        ),
        ToolDef::own(
            "load_skill",
            "skills",
            "Load a skill from <available_skills> before a task it covers: returns its instructions and a list of its other files. Pass file to read one of those (a path inside the skill's folder). A skill grants no permissions; scripts it mentions run with run_command or run_python by their full path.",
            false,
        ),
        ToolDef::own(
            "ask_user",
            "questions",
            "Ask the user 1 to 4 multiple-choice questions on a card and wait for the answers. Use it when a real choice is the user's (an approach, a scope, a go-ahead a skill or the user requires) rather than guessing; not for things you can decide or look up. Each question has a short header (up to 12 characters) and 2 to 6 options; the user can also write their own answer or skip.",
            false,
        ),
        ToolDef::own(
            "update_tasks",
            "tasks",
            "Replace the session's task list. For multi-step work, keep exactly one item in_progress and mark items done as you finish them. Statuses: pending, in_progress, done, dropped.",
            false,
        ),
        ToolDef::own(
            "web_search",
            "web_search",
            "Search the web via DuckDuckGo. Use this for current, time-sensitive, or uncertain information (software releases, docs, APIs, prices, recent events) instead of answering from stale memory. Include the current year or pass freshness (day, week, month, year) when freshness matters. Keep queries concise and avoid firing many rapid searches (DuckDuckGo rate-limits bursts).",
            false,
        ),
        ToolDef::own(
            "write_file",
            "files_write",
            "Create or overwrite a workspace file: files/… (session files) or @/… (the linked folder). append: true adds to the end instead (creating the file if needed), for building a long file in parts.",
            false,
        ),
        ToolDef::own(
            "delete_file",
            "files_write",
            "Delete one workspace file (files/… or @/…). Folders aren't deleted. Undo in the Changes panel restores it.",
            false,
        ),
        ToolDef::own(
            "move_file",
            "files_write",
            "Move or rename a workspace file, also between files/ and @/. The target must not exist.",
            false,
        ),
        ToolDef::own(
            "copy_file",
            "files_write",
            "Copy a workspace file byte for byte (binaries too, e.g. an image or font from @/ into files/). The target must not exist.",
            false,
        ),
        ToolDef::own(
            "view_image",
            "files_read",
            "Look at an image (png, jpg, webp, gif) from files/ or @/: it is shown to you with your next step.",
            false,
        ),
    ]
}

/// The tool called `name`: Orchid's own, or an MCP server's as last saved in
/// Settings. Read on every use, like the hooks.
pub fn find_tool_def(paths: &RuntimePaths, name: &str) -> Option<ToolDef> {
    if name.starts_with(mcp::PREFIX) {
        return mcp::servers(paths).iter().find_map(|s| s.tool(name)).map(ToolDef::from);
    }
    if name == mcp::DESCRIBE {
        return Some(ToolDef::own(mcp::DESCRIBE, mcp::DESCRIBE, "Read the descriptions and parameters of MCP servers' tools.", false));
    }
    all_tool_defs().into_iter().find(|t| t.name == name)
}

/// One of Orchid's own tools.
pub fn is_own(name: &str) -> bool {
    all_tool_defs().iter().any(|t| t.name == name)
}

/// The level of a group in a chat. An MCP server is named by its id
/// (`mcp:<id>`) or, as people and models write it, its short name.
pub fn level_of(paths: &RuntimePaths, meta: &SessionMeta, group: &str, plan_mode: bool) -> PermissionLevel {
    match group.strip_prefix(mcp::GROUP) {
        Some(server) => mcp::servers(paths)
            .iter()
            .find(|s| s.entry.id == server || s.entry.slug == server)
            .map_or(PermissionLevel::Off, |s| s.entry.level_in(meta, plan_mode)),
        // It only tells about tools the chat can use.
        None if group == mcp::DESCRIBE => PermissionLevel::Auto,
        None => effective_permission(group, &meta.permissions, plan_mode),
    }
}

fn tool_parameters(name: &str) -> Value {
    match name {
        "calc" => json!({
            "type": "object",
            "properties": {
                "expression": { "type": "string", "description": "Math or date expression" }
            },
            "required": ["expression"]
        }),
        "edit_file" => json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "old_text": { "type": "string", "description": "For one change" },
                "new_text": { "type": "string" },
                "edits": {
                    "type": "array",
                    "description": "Several changes in one call, applied in order",
                    "items": {
                        "type": "object",
                        "properties": { "old_text": { "type": "string" }, "new_text": { "type": "string" } },
                        "required": ["old_text", "new_text"]
                    }
                }
            },
            "required": ["path"]
        }),
        "delete_file" | "view_image" => json!({
            "type": "object",
            "properties": { "path": { "type": "string", "description": "files/… or @/…" } },
            "required": ["path"]
        }),
        "move_file" | "copy_file" => json!({
            "type": "object",
            "properties": {
                "from": { "type": "string", "description": "files/… or @/…" },
                "to": { "type": "string", "description": "files/… or @/…; must not exist" }
            },
            "required": ["from", "to"]
        }),
        "fetch_url" => json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "offset": { "type": "integer", "default": 0, "description": "Character offset into extracted content for paginating large pages" },
                "max_chars": { "type": "integer", "description": "Optional max characters to return (capped to fit output firewall)" }
            },
            "required": ["url"]
        }),
        "list_recaps" | "list_models" => json!({ "type": "object", "properties": {} }),
        "load_skill" => json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "A name from <available_skills>" },
                "file": { "type": "string", "description": "Optional: a file inside the skill's folder, as listed when it was loaded" }
            },
            "required": ["name"]
        }),
        "ask_user" => json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array", "minItems": 1, "maxItems": 4,
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": { "type": "string", "description": "The full question" },
                            "header": { "type": "string", "description": "Short label, up to 12 characters" },
                            "options": {
                                "type": "array", "minItems": 2, "maxItems": 6,
                                "items": { "type": "object", "properties": { "label": { "type": "string" }, "description": { "type": "string" } }, "required": ["label"] }
                            },
                            "multi_select": { "type": "boolean", "default": false }
                        },
                        "required": ["question", "header", "options"]
                    }
                }
            },
            "required": ["questions"]
        }),
        "list_files" => json!({
            "type": "object",
            "properties": {
                "root": { "type": "string", "description": "\"files\" or \"@\"; both when omitted" },
                "glob": { "type": "string", "description": "e.g. **/*.md" },
                "path": { "type": "string", "description": "folder to start in, inside the root, e.g. src" },
                "max_depth": { "type": "integer", "description": "folder levels below path; 0 = only that folder" }
            }
        }),
        "delegate" => json!({
            "type": "object",
            "properties": {
                "model_id": { "type": "string", "description": "A model id from list_models" },
                "task": { "type": "string", "description": "What to do and what to return. The sub-agent sees nothing else." },
                "effort": { "type": "string", "description": "Optional reasoning effort level supported by the target model (see list_models effort_levels)" },
                "instructions": { "type": "string", "description": "Optional extra system prompt (role, style)" },
                "tools": { "type": "array", "items": { "type": "string" }, "description": "Tool groups it may use, e.g. [\"files_read\", \"calc\"]; default read-only. An MCP server is mcp:<server>, only when named. Never more than this chat allows." },
                "files": { "type": "array", "items": { "type": "string" }, "description": "Workspace paths to attach: files/… or @/…" },
                "changes": { "type": "string", "enum": ["turn", "chat"], "description": "For a review: attaches the real diff, as Orchid recorded it. turn: since the user's last message. chat: everything this chat changed." }
            },
            "required": ["model_id", "task"]
        }),
        "update_tasks" => json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "text": { "type": "string" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "done", "dropped"] }
                        },
                        "required": ["text", "status"]
                    }
                }
            },
            "required": ["items"]
        }),
        "search_files" => json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression" },
                "glob": { "type": "string", "description": "Only files matching this glob" },
                "root": { "type": "string", "description": "\"files\" or \"@\"; both when omitted" },
                "path": { "type": "string", "description": "Only inside this folder, e.g. src" },
                "case_insensitive": { "type": "boolean" },
                "context": { "type": "integer", "description": "Lines before and after each hit, 0-3" }
            },
            "required": ["pattern"]
        }),
        "read_file" => json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "start_line": { "type": "integer", "default": 1 },
                "end_line": { "type": "integer", "default": 150 }
            },
            "required": ["path"]
        }),
        "read_recap" => json!({
            "type": "object",
            "properties": { "session_id": { "type": "string" } },
            "required": ["session_id"]
        }),
        "run_command" => json!({
            "type": "object",
            "properties": { "command": { "type": "string" } },
            "required": ["command"]
        }),
        crate::agent::processes::CHECK => json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "wait_s": { "type": "integer" },
                "wait_for": { "type": "string", "description": "Plain text" },
                "offset": { "type": "integer", "description": "Read again from this position" }
            },
            "required": ["id"]
        }),
        crate::agent::processes::STOP => json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] }),
        "run_python" => json!({
            "type": "object",
            "properties": { "code": { "type": "string" } },
            "required": ["code"]
        }),
        "web_search" => json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "max_results": { "type": "integer", "default": 5 },
                "freshness": { "type": "string", "enum": ["day", "week", "month", "year"], "description": "Optional recency filter (day, week, month, year)" }
            },
            "required": ["query"]
        }),
        "write_file" => json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" },
                "append": { "type": "boolean", "description": "Add to the end instead of overwriting" }
            },
            "required": ["path", "content"]
        }),
        _ => json!({ "type": "object", "properties": {} }),
    }
}

/// What `run_command` says about the background, when the model has it.
const BACKGROUND_HINT: &str = " For a server, a watcher or anything longer, pass background: true: it returns an id (p1) and goes on.";

/// The tools a model gets. `sub_agent`: without background processes.
pub fn get_active_schemas(session_perms: &PermissionMap, plan_mode: bool, limits: &crate::profile::config::Limits, sub_agent: bool) -> Vec<Value> {
    let background = !sub_agent && limits.background_max > 0;
    let mut defs = all_tool_defs();
    defs.sort_by(|a, b| a.name.cmp(&b.name));
    defs.into_iter()
        .filter(|td| {
            effective_permission(&td.group, session_perms, plan_mode) != PermissionLevel::Off
        })
        .filter(|td| background || !matches!(&*td.name, crate::agent::processes::CHECK | crate::agent::processes::STOP))
        .map(|td| {
            let mut description = td.description.replace("{timeout}", &limits.run_command_timeout_s.to_string()).replace("{max_wait}", &limits.background_max_wait_s.to_string());
            let mut parameters = tool_parameters(&td.name);
            if background && td.name == "run_command" {
                description.push_str(BACKGROUND_HINT);
                parameters["properties"]["background"] = json!({ "type": "boolean" });
            }
            json!({
                "type": "function",
                "function": {
                    "name": td.name,
                    "description": description,
                    "parameters": parameters,
                }
            })
        })
        .collect()
}

pub fn truncate_output(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let omitted = count - max_chars;
    let clipped: String = text.chars().take(max_chars).collect();
    format!(
        "{clipped}\n\n[TRUNCATED: {} chars omitted (~{} tokens) by Orchid context firewall. Narrow your range or query.]",
        format_with_commas(omitted),
        format_with_commas(omitted / 4),
    )
}

pub(crate) fn format_with_commas(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn build_approval_preview(
    paths: &RuntimePaths,
    session_id: &str,
    name: &str,
    args: &Value,
) -> Value {
    match name {
        "edit_file" => files::preview_edit_file(paths, session_id, args),
        "write_file" => files::preview_write_file(args),
        "delete_file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            json!({ "kind": "generic", "args": args, "note": format!("Deletes {p}. Undo in the Changes panel restores it.") })
        }
        "move_file" | "copy_file" => {
            let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("");
            let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("");
            let verb = if name == "move_file" { "Moves" } else { "Copies" };
            json!({ "kind": "generic", "args": args, "note": format!("{verb} {from} to {to}.") })
        }
        "run_command" | "run_python" => {
            let (kind, key) = if name == "run_command" { ("shell", "command") } else { ("python", "code") };
            let text = args.get(key).and_then(|v| v.as_str()).unwrap_or("");
            // Every matching flag; installs and downloads also as a badge
            // (05-agent §5, decision 0038).
            let flags = exec_web::flags_for(Some(paths), text);
            let of = |install: bool| flags.iter().filter(|f| (f.kind == "install") == install).map(|f| f.label.clone()).collect::<Vec<_>>();
            let mut v = json!({ "kind": kind, "risky": of(false), "installs": of(true) });
            v[key] = json!(text);
            if crate::agent::processes::in_background(name, args) {
                v["background"] = json!(true);
            }
            if name == "run_command" {
                // The entry Always allow would save, if it can (05 §5).
                let r = exec_web::allow_list::rules(Some(paths));
                v["always_allow"] = match r.suggest_entry(Some(paths), text) {
                    Some(entry) => json!({ "entry": entry, "folder": exec_web::allow_list::chat_folder(paths, session_id) }),
                    None => Value::Null,
                };
            }
            v
        }
        "delegate" => {
            let model_id = crate::agent::delegate_target(args);
            let provider = crate::profile::config::get_model_by_id(paths, model_id).ok().flatten().map(|m| m.provider).unwrap_or_default();
            let note = if provider.is_empty() || provider == crate::inference::providers::LOCAL {
                "Runs on the local engine.".to_string()
            } else {
                let what = match crate::agent::sends_changes(args) {
                    true => "the task, attached files and the changes listed here, removed lines included,",
                    false => "the task and attached files",
                };
                format!("Sends {what} to the cloud provider '{provider}'.")
            };
            json!({ "kind": "generic", "args": args, "note": note })
        }
        _ => json!({ "kind": "generic", "args": args }),
    }
}

pub async fn dispatch_tool(
    paths: &RuntimePaths,
    session_id: &str,
    name: &str,
    args: &Value,
    ctrl: &ExecutionController,
) -> Value {
    dispatch_tool_with(paths, session_id, name, args, ctrl, None).await
}

/// `closed`: files `search_files` must leave out (05 §5.1).
pub async fn dispatch_tool_with(
    paths: &RuntimePaths,
    session_id: &str,
    name: &str,
    args: &Value,
    ctrl: &ExecutionController,
    closed: Option<std::sync::Arc<dyn files::Closed>>,
) -> Value {
    let cfg = load_config(paths).unwrap_or_default();
    let limits = cfg.limits;
    let github_raw = cfg.guards.fetch_github_raw;
    let output_cap = limits
        .tool_output_max_chars
        .clamp(TOOL_OUTPUT_CAP_BOUNDS.0, TOOL_OUTPUT_CAP_BOUNDS.1);
    let res: Result<Value, String> = match name {
        "calc" => {
            let expr = args
                .get("expression")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            calc::run_calc(expr, limits.calc_timeout_s).await
        }
        "list_recaps" => Ok(recaps::run_list_recaps(paths, session_id)),
        "read_recap" => {
            let sid = args
                .get("session_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            recaps::run_read_recap(paths, sid)
        }
        "list_files" => {
            let root = args.get("root").and_then(|v| v.as_str());
            let glob = args.get("glob").and_then(|v| v.as_str());
            let path = args.get("path").and_then(|v| v.as_str());
            let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).map(|d| d as usize);
            files::run_list_files(paths, session_id, root, glob, path, max_depth)
        }
        "update_tasks" => {
            let items: Vec<crate::library::tasks::TaskItem> = args
                .get("items")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .map(|i| crate::library::tasks::TaskItem {
                            id: i.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            text: i.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            status: i.get("status").and_then(|v| v.as_str()).unwrap_or("pending").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            crate::library::tasks::write_tasks(paths, session_id, items, "agent").map(|t| {
                let done = t.items.iter().filter(|i| i.status == "done").count();
                json!({ "output": format!("Task list updated: {} items, {done} done.", t.items.len()), "tasks": t })
            })
        }
        "search_files" => {
            let p = paths.clone();
            let sid = session_id.to_string();
            let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let s = |k: &str| args.get(k).and_then(|v| v.as_str()).map(str::to_string);
            let (glob, root, path) = (s("glob"), s("root"), s("path"));
            let case_insensitive = args.get("case_insensitive").and_then(|v| v.as_bool()).unwrap_or(false);
            let context = args.get("context").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            tokio::task::spawn_blocking(move || {
                let o = files::SearchOpts { glob: glob.as_deref(), root: root.as_deref(), path: path.as_deref(), case_insensitive, context, closed: closed.as_deref() };
                files::run_search_files_opts(&p, &sid, &pattern, &o)
            })
                .await
                .unwrap_or_else(|e| Err(format!("search_files task panic: {e}")))
        }
        "read_file" => {
            let p = paths.clone();
            let sid = session_id.to_string();
            let rel = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let start = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let end = args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(150) as usize;
            tokio::task::spawn_blocking(move || files::run_read_file(&p, &sid, &rel, start, end))
                .await
                .unwrap_or_else(|e| Err(format!("read_file task panic: {e}")))
        }
        "write_file" => {
            let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let append = args.get("append").and_then(|v| v.as_bool()).unwrap_or(false);
            files::run_write_file_mode(paths, session_id, rel, content, append)
        }
        "edit_file" => {
            let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            files::run_edit_file_many(paths, session_id, rel, &files::edits_from_args(args))
        }
        "delete_file" => files::run_delete_file(paths, session_id, args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
        "move_file" | "copy_file" => {
            let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("");
            let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("");
            if name == "move_file" {
                files::run_move_file(paths, session_id, from, to)
            } else {
                files::run_copy_file(paths, session_id, from, to)
            }
        }
        "view_image" => files::check_view_image(paths, session_id, args.get("path").and_then(|v| v.as_str()).unwrap_or(""))
            .map(|(shown, _, _)| json!({ "output": format!("Showing {shown}: you'll see it with your next step.") })),
        "run_python" => {
            let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
            exec_web::run_python_tool(paths, session_id, code, ctrl).await
        }
        "run_command" => {
            let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            exec_web::run_command_tool(paths, session_id, command, ctrl).await
        }
        "web_search" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let max_r = args
                .get("max_results")
                .and_then(|v| v.as_u64())
                .unwrap_or(5) as usize;
            let freshness = args.get("freshness").and_then(|v| v.as_str());
            exec_web::run_web_search_opts(q, max_r, freshness, &limits).await
        }
        "fetch_url" => {
            let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let offset = match args.get("offset") {
                None | Some(Value::Null) => Ok(0usize),
                Some(v) => v
                    .as_u64()
                    .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
                    .ok_or_else(|| {
                        "Error [invalid_arg]: offset must be a non-negative integer. Hint: pass 0 or a positive character offset."
                            .to_string()
                    }),
            };
            let max_chars = match args.get("max_chars") {
                None | Some(Value::Null) => Ok(None),
                Some(v) => match v.as_u64() {
                    Some(0) | None => Err(
                        "Error [invalid_arg]: max_chars must be a positive integer (>= 1). Hint: omit max_chars or pass a positive integer."
                            .to_string(),
                    ),
                    Some(n) => Ok(Some(usize::try_from(n).unwrap_or(usize::MAX))),
                },
            };
            match (offset, max_chars) {
                (Ok(off), Ok(mc)) => {
                    exec_web::run_fetch_url_opts(url, off, mc, output_cap, &limits, github_raw).await
                }
                (Err(e), _) | (_, Err(e)) => Err(e),
            }
        }
        // Run by the turn itself (it needs the engine, keys and events).
        "load_skill" => crate::profile::skills::load_skill_tool(paths, session_id, args).map(|text| json!({ "output": text })),
        "list_models" | "delegate" | "ask_user" | crate::agent::processes::CHECK | crate::agent::processes::STOP => return json!({ "output": format!("{name} runs inside the turn"), "error": true }),
        _ => return json!({ "output": format!("Unknown tool: {name}"), "error": true }),
    };

    match res {
        Ok(mut val) => {
            let out = val
                .get("output")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // Said even when the rest was cut.
            let note = val.get("note").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "output".to_string(),
                    Value::String(truncate_output(&out, output_cap) + &note),
                );
            }
            val
        }
        Err(exc) => {
            let formatted = if exc.starts_with("Error [") {
                format!("{name}: {exc}")
            } else {
                format!("Tool error ({name}): {exc}")
            };
            json!({
                "output": truncate_output(&formatted, output_cap),
                "error": true,
            })
        }
    }
}
