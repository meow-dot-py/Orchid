//! Asking before a cloud model sees a private file (spec 05 §5.1, decision
//! 0049): which files a call would send out, the part of the approval card
//! about them, and what the user lets the chat remember.

use super::turn::TurnCtx;
use crate::library::private::{allow, Allowed, Checker, PrivateFile, Why};
use crate::library::get_meta;
use crate::profile::config::load_config;
use crate::profile::hooks::Hook;
use crate::tools::files::WhyClosed;
use serde_json::{json, Value};
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// The private files of a call, not yet allowed in this chat.
pub(super) struct Ask {
    pub(super) files: Vec<PrivateFile>,
    /// Ids of the providers the content would go to.
    providers: Vec<String>,
    /// What the card can offer to remember.
    pub(super) offers: Vec<&'static str>,
}

/// The chat can't be read, so nothing says which files are private.
struct Blind;

/// The checker of this chat, unless nothing leaves this PC or the guard is
/// off.
fn checker(ctx: &TurnCtx<'_>, providers: &[String]) -> Result<Option<Checker>, Blind> {
    if providers.is_empty() || !load_config(ctx.paths).unwrap_or_default().guards.ask_on_private_files {
        return Ok(None);
    }
    let meta = get_meta(ctx.paths, ctx.session_id).map_err(|_| Blind)?;
    Ok(Some(Checker::new(ctx.paths, &meta, &ctx.turn_id, providers)))
}

/// Which private files a call would send, and to whom. `args`: after their
/// cleanup. `providers`: of the model that gets the result, and for a
/// sub-agent also of the main one, which gets its answer.
/// Stop ends the wait; the call is then cancelled, not run.
pub(super) async fn ask_for(ctx: &TurnCtx<'_>, name: &str, args: &Value, providers: &[String], stop: &CancellationToken) -> Option<Ask> {
    // A check that broke asks: it can't say that nothing is private.
    let unknown = || vec![PrivateFile { shown: "(Orchid could not check which files this reads)".into(), why: Why::Named, abs: None, is_dir: false, folder: None }];
    let c = match checker(ctx, providers) {
        Ok(c) => c?,
        Err(Blind) => return Some(Ask { files: unknown(), providers: providers.to_vec(), offers: Vec::new() }),
    };
    let (tool, args) = (name.to_string(), args.clone());
    // It reads rule files, and for a command looks for every word on disk.
    let looking = tokio::task::spawn_blocking(move || files_of(&c, &tool, &args));
    let files = tokio::select! {
        _ = stop.cancelled() => return None,
        found = looking => found.unwrap_or_else(|_| unknown()),
    };
    if files.is_empty() {
        return None;
    }
    let mut offers = Vec::new();
    let can_remember = matches!(name, "read_file" | "view_image" | "edit_file" | "copy_file" | "move_file" | "run_command" | "run_python") || name.starts_with(crate::mcp::PREFIX);
    if let ([f], true) = (files.as_slice(), can_remember) {
        if let Some(abs) = &f.abs {
            offers.push("file");
            if f.folder.as_ref().is_some_and(|d| d != abs) {
                offers.push("folder");
            }
        }
    }
    Some(Ask { files, providers: providers.to_vec(), offers })
}

/// Every text in a call's arguments, at any depth, names included.
fn texts<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| texts(x, out)),
        Value::Object(o) => o.iter().for_each(|(k, x)| {
            out.push(k);
            texts(x, out);
        }),
        _ => {}
    }
}

fn files_of(c: &Checker, name: &str, args: &Value) -> Vec<PrivateFile> {
    let arg = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
    match name {
        "read_file" | "view_image" | "edit_file" => c.check(arg("path")).into_iter().collect(),
        // The copy's new name may not be private.
        "copy_file" | "move_file" => c.check(arg("from")).into_iter().collect(),
        "run_command" => c.in_command(arg("command"), false),
        "run_python" => c.in_command(arg("code"), true),
        // A server on this PC, which may open what the arguments name.
        n if n.starts_with(crate::mcp::PREFIX) => {
            let (mut all, mut out): (Vec<&str>, Vec<PrivateFile>) = Default::default();
            texts(args, &mut all);
            for t in all {
                for f in c.in_text(t) {
                    if !out.iter().any(|o| o.shown == f.shown) {
                        out.push(f);
                    }
                }
            }
            out
        }
        "delegate" => {
            let files = args.get("files").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
            let mut out: Vec<PrivateFile> = Vec::new();
            for f in files.filter_map(|f| c.check(f)) {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
            out
        }
        // The user switched this skill on; only its secrets ask.
        "load_skill" => {
            let Some(real) = crate::profile::skills::file_asked_for(c.paths(), c.meta(), args) else { return Vec::new() };
            if !c.names().is_secret(arg("file")) && !c.names().is_secret(&real.to_string_lossy()) {
                return Vec::new();
            }
            let shown = format!("{}/{}", arg("name").trim(), arg("file").trim());
            vec![PrivateFile { shown, why: Why::Named, abs: None, is_dir: false, folder: None }]
        }
        _ => Vec::new(),
    }
}

impl Ask {
    /// `preview.private` of the card (06 §3).
    pub(super) fn preview(&self, ctx: &TurnCtx<'_>) -> Value {
        let known = crate::inference::providers::load_providers(ctx.paths).map(|f| f.providers).unwrap_or_default();
        let label = |id: &String| known.iter().find(|p| p.id == *id).map(|p| p.label.trim()).filter(|l| !l.is_empty()).unwrap_or(id).to_string();
        let mut v = json!({ "private": {
            "files": self.files.iter().map(|f| json!({ "path": f.shown, "why": f.why })).collect::<Vec<_>>(),
            "providers": self.providers.iter().map(label).collect::<Vec<_>>(),
            "remember": self.offers,
        } });
        // Always allow would promise what this file doesn't let it keep.
        v["always_allow"] = Value::Null;
        v
    }

    /// Keep the user's "in this chat" in `session.json`.
    pub(super) async fn remember(&self, ctx: &TurnCtx<'_>, what: &str) {
        let Some(f) = self.files.first() else { return };
        let (path, folder) = match what {
            "folder" => (f.folder.as_deref(), true),
            _ => (f.abs.as_deref(), f.is_dir),
        };
        let Some(path) = path else { return };
        let entries = entries(path, folder, &self.providers);
        ctx.with_meta(|m| allow(m, entries)).await;
    }
}

fn entries(path: &Path, folder: bool, providers: &[String]) -> Vec<Allowed> {
    providers.iter().map(|p| Allowed { path: path.to_string_lossy().into_owned(), folder, provider: p.clone() }).collect()
}

/// A file the user mentions goes without asking, and is allowed from then on
/// like **Allow in this chat**.
pub(super) async fn allow_mentioned(ctx: &TurnCtx<'_>, mentions: &[String]) {
    let Ok(Some(c)) = checker(ctx, &ctx.model.sends_to) else { return };
    let mut more = Vec::new();
    for raw in mentions {
        let t = raw.trim().trim_start_matches('@').trim();
        let path = if t.starts_with('/') { format!("@{t}") } else { t.to_string() };
        if let Some(PrivateFile { abs: Some(abs), is_dir: false, .. }) = c.check(&path) {
            more.extend(entries(&abs, false, &ctx.model.sends_to));
        }
    }
    if !more.is_empty() {
        ctx.with_meta(|m| allow(m, more)).await;
    }
}

/// Files a search must not read: private ones for this model, and those a
/// hook of the user's closes.
pub(super) struct ClosedFiles {
    private: Result<Option<Checker>, Blind>,
    hooks: Vec<Hook>,
}

impl ClosedFiles {
    pub(super) fn of(ctx: &TurnCtx<'_>) -> Self {
        Self { private: checker(ctx, &ctx.model.sends_to), hooks: super::hooks::closing(ctx.paths, ctx.session_id, "search_files") }
    }
}

const PRIVATE_LINE: &str = "Skipped {n} private {files}: {names}. Use read_file to ask the user for one.";

impl crate::tools::files::Closed for ClosedFiles {
    fn in_root<'a>(&'a self, root: &'static str, dir: &Path) -> WhyClosed<'a> {
        let private = self.private.as_ref().map(|c| c.as_ref().map(|c| c.for_root(root, dir)));
        let prefix = if root == "linked" { "@" } else { root };
        Box::new(move |rel| {
            if let Some(h) = self.hooks.iter().find(|h| h.matches_file(&[format!("{prefix}/{rel}")])) {
                return Some(format!("Skipped {{n}} {{files}} closed by the user's hook \"{}\": {{names}}.", h.name));
            }
            let closed = match &private {
                Ok(p) => p.as_ref().is_some_and(|p| p.is_private(rel)),
                Err(Blind) => true,
            };
            closed.then(|| PRIVATE_LINE.to_string())
        })
    }
}
