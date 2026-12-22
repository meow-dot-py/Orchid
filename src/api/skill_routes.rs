//! Settings → Skills (05-agent §15, 07 §6): list, read, write and remove the
//! user's skills. Only `Profile/skills/` is written; other folders are read-only.

use super::{api_code, api_err, ApiResult, AppState};
use crate::platform::paths::write_text_atomic;
use crate::platform::trash;
use crate::profile::config::load_config;
use crate::profile::skills::{self, SKILL_FILE};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub(crate) struct SkillsQuery {
    session_id: Option<String>,
}

fn found(state: &AppState, session_id: Option<&str>) -> ApiResult<skills::Found> {
    let cfg = load_config(&state.paths).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let meta = session_id.and_then(|id| crate::library::get_meta(&state.paths, id).ok());
    let mut f = skills::find(&state.paths, &cfg, meta.as_ref());
    // For a chat: without the skills its permissions leave no use for.
    if let Some(meta) = &meta {
        let (able, unable): (Vec<_>, Vec<_>) = f.skills.into_iter().partition(|s| skills::has_what_it_needs(&state.paths, s, meta));
        f.skills = able;
        f.skipped.extend(unable.into_iter().map(|s| skills::Skipped {
            reason: format!("Needs the permission \"{}\", which is off in this chat", s.needs.unwrap_or_default()),
            folder: s.folder,
        }));
    }
    Ok(f)
}

fn one(state: &AppState, name: &str) -> ApiResult<skills::Skill> {
    found(state, None)?
        .skills
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| api_code(StatusCode::NOT_FOUND, "not_found", format!("No skill \"{name}\"")))
}

/// Every skill, with where it comes from, warnings and on/off, plus those
/// left out with the reason. `session_id` adds the linked folder's.
pub(crate) async fn list_skills_ep(State(state): State<AppState>, Query(q): Query<SkillsQuery>) -> ApiResult<Json<Value>> {
    let f = found(&state, q.session_id.as_deref())?;
    Ok(Json(json!({ "skills": f.skills, "skipped": f.skipped, "folder": state.paths.skills_dir() })))
}

pub(crate) async fn get_skill_ep(State(state): State<AppState>, AxumPath(name): AxumPath<String>) -> ApiResult<Json<Value>> {
    let s = one(&state, &name)?;
    let content = std::fs::read_to_string(s.folder.join(SKILL_FILE)).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "skill": s, "content": content, "editable": s.source == "profile" })))
}

#[derive(Deserialize)]
pub(crate) struct SkillBody {
    /// Missing: a new skill from the template.
    content: Option<String>,
}

/// Create or edit `Profile/skills/<name>/SKILL.md`. The text must parse and
/// have a description.
pub(crate) async fn put_skill_ep(State(state): State<AppState>, AxumPath(name): AxumPath<String>, Json(body): Json<SkillBody>) -> ApiResult<Json<Value>> {
    if !skills::valid_name(&name) {
        return Err(api_code(StatusCode::BAD_REQUEST, "bad_name", "Skill names use lowercase letters, digits and single hyphens, up to 64"));
    }
    if let Ok(existing) = one(&state, &name) {
        if existing.source != "profile" {
            return Err(api_code(StatusCode::CONFLICT, "read_only", format!("\"{name}\" comes from {}, which Orchid doesn't write", existing.folder.display())));
        }
    }
    let folder = state.paths.skills_dir().join(&name);
    let content = body.content.unwrap_or_else(|| skills::template(&name));
    // Checked first, so a broken edit never replaces a working skill.
    skills::parse_skill(&content, &folder, "profile").map_err(|e| api_code(StatusCode::BAD_REQUEST, "invalid_skill", e))?;
    std::fs::create_dir_all(&folder)
        .and_then(|_| write_text_atomic(&folder.join(SKILL_FILE), &content))
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "skill": one(&state, &name)? })))
}

/// Move a Profile skill's folder to the Recycle Bin. One that comes with
/// Orchid is there again at once, as shipped.
pub(crate) async fn delete_skill_ep(State(state): State<AppState>, AxumPath(name): AxumPath<String>) -> ApiResult<Json<Value>> {
    let s = one(&state, &name)?;
    if s.source != "profile" {
        return Err(api_code(StatusCode::CONFLICT, "read_only", "Only skills in Profile/skills can be removed here"));
    }
    let recycle = state.use_recycle_bin;
    let folder = s.folder.clone();
    tokio::task::spawn_blocking(move || if recycle { trash::move_to_trash(&folder) } else { trash::remove_now(&folder) })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()))
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if s.shipped {
        crate::profile::presets::ensure_defaults_seeded(&state.paths).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    Ok(Json(json!({ "removed": name, "restored": s.shipped })))
}

/// Open a skill's folder, or `Profile/skills/` with `_` as the name.
pub(crate) async fn open_skill_folder_ep(State(state): State<AppState>, AxumPath(name): AxumPath<String>) -> ApiResult<Json<Value>> {
    let folder = if name == "_" { state.paths.skills_dir() } else { one(&state, &name)?.folder };
    std::fs::create_dir_all(&folder).ok();
    crate::platform::open::open_target(folder.as_os_str(), true).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "opened": folder })))
}
