//! Vision per model (spec 04-inference §2.4, decision 0036): whether a model
//! can see images, when a local projector loads, and the one effective rule
//! every caller (load, fit estimate, mentions, `view_image`, `list_models`)
//! follows.

use crate::inference::providers::{is_cloud, presets, provider_of};
use crate::platform::paths::RuntimePaths;
use crate::profile::config::{AppConfig, ModelProfile};

pub const ALWAYS: &str = "always";
pub const WHEN_NEEDED: &str = "when_needed";

/// What a turn may do with images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Vision {
    /// The model can see images at all (a projector, or *Sees images*).
    pub can_see: bool,
    /// Images are sent this turn.
    pub on: bool,
}

/// The provider preset's `model_vision` for this kind (off when unknown).
fn preset_vision(kind: &str) -> bool {
    presets()["presets"]
        .as_array()
        .and_then(|a| a.iter().find(|p| p["kind"] == kind))
        .and_then(|p| p["model_vision"].as_bool())
        .unwrap_or(false)
}

/// Can `model` see images? Local: its projector file exists. Otherwise its
/// `vision` field, else the provider preset's default.
pub fn can_see(paths: &RuntimePaths, model: &ModelProfile) -> bool {
    if !is_cloud(model) {
        return model
            .mmproj_path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .is_some_and(|p| paths.resolve_project_path(p).is_file());
    }
    model.vision.unwrap_or_else(|| provider_of(paths, model).is_some_and(|p| preset_vision(&p.kind)))
}

/// `always` or `when_needed`: the model's own, else the config default.
pub fn load_mode<'a>(model: &'a ModelProfile, cfg: &'a AppConfig) -> &'a str {
    match model.vision_load.as_deref().filter(|v| !v.is_empty()).unwrap_or(&cfg.vision_load_default) {
        WHEN_NEEDED => WHEN_NEEDED,
        _ => ALWAYS,
    }
}

/// The turn's vision: a cloud model that sees images always gets them; a
/// local one follows the chat's `/vision` choice, else its load mode.
pub fn effective(paths: &RuntimePaths, cfg: &AppConfig, model: &ModelProfile, chat: Option<bool>) -> Vision {
    let can = can_see(paths, model);
    let on = can && (is_cloud(model) || chat.unwrap_or(load_mode(model, cfg) == ALWAYS));
    Vision { can_see: can, on }
}
