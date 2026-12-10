//! Shipped defaults (spec 02-architecture §5): the `defaults/` folder is
//! embedded into the binary. The code holds mechanisms; every default value,
//! prompt and model-family rule lives in these data files.

use rust_embed::RustEmbed;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::borrow::Cow;
use std::sync::OnceLock;

#[derive(RustEmbed)]
#[folder = "defaults/"]
struct DefaultFiles;

/// Raw bytes of an embedded default file (`rel` uses `/`, e.g. `presets/code.md`).
pub fn file(rel: &str) -> Option<Cow<'static, [u8]>> {
    DefaultFiles::get(rel).map(|f| f.data)
}

/// UTF-8 text of an embedded default file. Panics only if the binary was
/// built without it, which `tests/defaults.rs` rules out.
pub fn text(rel: &str) -> String {
    let bytes = file(rel).unwrap_or_else(|| panic!("embedded default missing: {rel}"));
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Every embedded file path under `dir/` (e.g. `presets`), sorted.
pub fn list(dir: &str) -> Vec<String> {
    let prefix = format!("{}/", dir.trim_end_matches('/'));
    let mut out: Vec<String> = DefaultFiles::iter()
        .filter(|p| p.starts_with(&prefix))
        .map(|p| p.into_owned())
        .collect();
    out.sort();
    out
}

fn parse_embedded(rel: &str) -> Value {
    serde_json::from_str(&text(rel)).unwrap_or_else(|e| panic!("defaults/{rel} is invalid JSON: {e}"))
}

/// Parsed `defaults/config.json` (user-overridable app config).
pub fn config_value() -> &'static Value {
    static V: OnceLock<Value> = OnceLock::new();
    V.get_or_init(|| parse_embedded("config.json"))
}

/// Parsed `defaults/field-defaults.json` (defaults for omitted fields in
/// models.json entries, sampler objects and preset frontmatter).
pub fn field_defaults_value() -> &'static Value {
    static V: OnceLock<Value> = OnceLock::new();
    V.get_or_init(|| parse_embedded("field-defaults.json"))
}

/// Deserialize one top-level section of an embedded JSON document.
pub fn section<T: DeserializeOwned>(doc: &Value, key: &str) -> T {
    let section = doc
        .get(key)
        .unwrap_or_else(|| panic!("embedded defaults lack `{key}`"))
        .clone();
    serde_json::from_value(section)
        .unwrap_or_else(|e| panic!("embedded defaults `{key}` is invalid: {e}"))
}

/// Recursively overlay `over` onto `base`: objects merge key by key,
/// any other value replaces. Used so a user's partial `config.json` is
/// completed from the shipped defaults.
pub fn merge_json(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(slot) => merge_json(slot, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}
