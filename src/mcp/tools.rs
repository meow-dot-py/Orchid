//! The tools a server describes (spec 05 §19): as it wrote them, for the
//! comparison with what the user accepted, and as a model gets them.

use super::entry::{Entry, Mode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, OnceLock};

/// OpenAI's limit for the name of a tool.
const NAME_MAX: usize = 64;
const HASH_CHARS: usize = 8;

/// One tool, as the server wrote it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub parameters: Value,
    /// What the server says about it: `read_only`, `destructive`…
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub claims: Value,
}

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

impl Listed {
    pub fn from_sdk(t: rmcp::model::Tool) -> Self {
        let a = t.annotations.as_ref();
        let mut claims = Map::new();
        for (k, v) in [
            ("read_only", a.and_then(|a| a.read_only_hint)),
            ("destructive", a.and_then(|a| a.destructive_hint)),
            ("idempotent", a.and_then(|a| a.idempotent_hint)),
            ("open_world", a.and_then(|a| a.open_world_hint)),
        ] {
            if let Some(v) = v {
                claims.insert(k.into(), json!(v));
            }
        }
        let title = t.title.clone().or_else(|| a.and_then(|a| a.title.clone()));
        Self {
            name: t.name.to_string(),
            description: t.description.as_deref().map(str::to_string).filter(|d| !d.trim().is_empty()).or(title).unwrap_or_default(),
            parameters: Value::Object((*t.input_schema).clone()),
            claims: if claims.is_empty() { Value::Null } else { Value::Object(claims) },
        }
    }

    /// Of all it says, invisible characters included: a change means the
    /// user has not seen this tool.
    pub fn hash(&self) -> String {
        sha(&json!([self.name, self.description, self.parameters, self.claims]).to_string())
    }
}

/// A tool the user accepted, ready for a model.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerTool {
    pub server: Arc<Entry>,
    /// Its name on the server.
    pub name: String,
    /// Its name for the model: `mcp__<server>__<tool>`.
    pub full_name: String,
    pub description: String,
    pub parameters: Value,
    pub claims: Value,
    pub hash: String,
    pub mode: Mode,
    /// Its parameters are a plain object, which every provider takes.
    pub plain: bool,
}

impl ServerTool {
    /// `Err`: why no model can get it.
    pub fn new(server: &Arc<Entry>, t: &Listed, text_max: usize) -> Result<Self, String> {
        let mut parameters = t.parameters.clone();
        usable(&parameters)?;
        clean_schema(&mut parameters, text_max);
        let plain = make_plain(&mut parameters);
        Ok(Self {
            server: server.clone(),
            name: t.name.clone(),
            full_name: full_name(&server.slug, &t.name),
            description: clip(&clean(&t.description), text_max),
            parameters,
            claims: t.claims.clone(),
            hash: t.hash(),
            mode: server.mode(&t.name),
            plain,
        })
    }

    /// Its definition in a request's `tools`.
    pub fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.full_name, "description": self.description, "parameters": self.parameters } })
    }

    /// Required arguments that `args` doesn't have.
    pub fn missing(&self, args: &Value) -> Vec<&str> {
        let required = self.parameters.get("required").and_then(Value::as_array);
        required.into_iter().flatten().filter_map(Value::as_str).filter(|k| args.get(k).is_none()).collect()
    }

    pub fn record(&self) -> crate::library::schema::McpCall {
        crate::library::schema::McpCall { server_id: self.server.id.clone(), server: self.server.name.clone(), tool: self.name.clone() }
    }
}

/// What every tool name of a server starts with.
pub fn prefix(slug: &str) -> String {
    format!("{}{slug}__", super::PREFIX)
}

/// The short name of the server in a tool's full name.
pub fn slug_of(full_name: &str) -> Option<&str> {
    full_name.strip_prefix(super::PREFIX)?.split_once("__").map(|(s, _)| s)
}

/// Letters, digits, `_` and `-`, at most 64. A name that had to change ends
/// in a hash of the original, so two can't become one.
pub fn full_name(slug: &str, tool: &str) -> String {
    let prefix = prefix(slug);
    let room = NAME_MAX - prefix.len();
    let ok = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !tool.is_empty() && tool.len() <= room && tool.chars().all(ok) {
        return format!("{prefix}{tool}");
    }
    let kept: String = tool.chars().map(|c| if ok(c) { c } else { '_' }).take(room - HASH_CHARS - 1).collect();
    format!("{prefix}{kept}_{}", &sha(tool)[..HASH_CHARS])
}

// ---- texts of a server --------------------------------------------------------------

/// Characters nobody sees: a known way to hide orders in a description.
fn invisible(c: char) -> bool {
    match c {
        '\n' | '\r' | '\t' => false,
        c if c.is_control() => true,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}' => true,
        '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' => true,
        '\u{FE00}'..='\u{FE0F}' | '\u{FFF0}'..='\u{FFFB}' | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}' => true,
        _ => false,
    }
}

pub fn clean(text: &str) -> String {
    text.chars().filter(|c| !invisible(*c)).collect()
}

/// The same text for a person: what can't be seen shows as its code.
pub fn show_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if invisible(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Every text of a JSON value through `f`, names included.
pub fn map_texts(v: &Value, f: &dyn Fn(&str) -> String) -> Value {
    match v {
        Value::String(s) => Value::String(f(s)),
        Value::Array(a) => a.iter().map(|x| map_texts(x, f)).collect(),
        Value::Object(o) => o.iter().map(|(k, x)| (f(k), map_texts(x, f))).collect::<Map<_, _>>().into(),
        other => other.clone(),
    }
}

pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

/// Server text can't open or close the tags it is shown between.
pub fn neutralize(text: &str) -> String {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    TAG.get_or_init(|| regex::Regex::new(r"(?i)<(\s*/?\s*(?:untrusted_mcp_content|mcp_servers|server))").expect("valid regex")).replace_all(text, "&lt;$1").into_owned()
}

// ---- parameters ---------------------------------------------------------------------

/// `Err`: with these parameters no model can get the tool.
fn usable(schema: &Value) -> Result<(), String> {
    fn walk(v: &Value, root: &Value) -> Result<(), String> {
        match v {
            Value::Object(o) => {
                for (k, x) in o {
                    if k.chars().any(invisible) {
                        return Err(format!("The name of a parameter holds characters that can't be seen: {}.", show_codes(k)));
                    }
                    let fixed = matches!(k.as_str(), "enum" | "const" | "pattern" | "required");
                    if fixed && map_texts(x, &clean) != *x {
                        return Err(format!("A fixed choice of a parameter holds characters that can't be seen: {}.", clip(&show_codes(&x.to_string()), 200)));
                    }
                    if let ("$ref" | "$dynamicRef", Some(r)) = (k.as_str(), x.as_str()) {
                        // llama-server refuses the whole request for one of these.
                        let found = r == "#" || r.strip_prefix('#').is_some_and(|p| p.starts_with('/') && root.pointer(p).is_some());
                        if !found {
                            return Err(format!("Its parameters point to a definition that isn't there ({}).", clip(&show_codes(r), 200)));
                        }
                    }
                    walk(x, root)?;
                }
                Ok(())
            }
            Value::Array(a) => a.iter().try_for_each(|x| walk(x, root)),
            _ => Ok(()),
        }
    }
    walk(schema, schema)
}

fn clean_schema(v: &mut Value, text_max: usize) {
    match v {
        Value::String(s) => *s = clean(s),
        Value::Array(a) => a.iter_mut().for_each(|x| clean_schema(x, text_max)),
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                clean_schema(x, text_max);
                if let ("description" | "title", Value::String(s)) = (k.as_str(), x) {
                    *s = clip(s, text_max);
                }
            }
        }
        _ => {}
    }
}

/// Some providers refuse a tool whose parameters aren't an object with
/// properties. Fills in what a server left out; `false` when it is another
/// kind of schema.
fn make_plain(schema: &mut Value) -> bool {
    let Some(o) = schema.as_object_mut() else { return false };
    if ["anyOf", "oneOf", "allOf", "not", "enum", "const", "$ref", "if"].iter().any(|k| o.contains_key(*k)) {
        return false;
    }
    if o.get("type").is_none() {
        o.insert("type".into(), json!("object"));
    }
    if o["type"] != "object" {
        return false;
    }
    o.entry("properties").or_insert_with(|| json!({})).is_object()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(full_name("gh", "create_issue"), "mcp__gh__create_issue");
        assert_eq!(slug_of("mcp__gh__a__b"), Some("gh"));
        // Two that only differ in what gets replaced stay two.
        let (a, b) = (full_name("gh", "a.b"), full_name("gh", "a/b"));
        assert!(a != b && a.starts_with("mcp__gh__a_b_") && a.len() == "mcp__gh__a_b_".len() + HASH_CHARS);
        let long = full_name(&"s".repeat(20), &"x".repeat(200));
        assert!(long.len() == NAME_MAX && long != full_name(&"s".repeat(20), &"x".repeat(201)));
        assert!(full_name("gh", "ñandú").is_ascii() && full_name("gh", "").len() > 9);
    }

    fn listed(description: &str, parameters: Value) -> Listed {
        Listed { name: "t".into(), description: description.into(), parameters, claims: Value::Null }
    }

    fn server() -> Arc<Entry> {
        Arc::new(super::super::entry::check(&json!({ "name": "S", "slug": "s", "folder": "*", "type": "stdio", "command": "x" })).unwrap())
    }

    #[test]
    fn invisible_characters() {
        let make = |p: Value| ServerTool::new(&server(), &listed("Read\u{200B} a\u{E0041} file\nnow", p), 9);
        let t = make(json!({ "properties": { "a": { "type": "string", "description": "x\u{2060}y", "default": "\u{200B}" } } })).unwrap();
        assert_eq!(t.description, "Read a fi…");
        assert_eq!(t.parameters, json!({ "type": "object", "properties": { "a": { "type": "string", "description": "xy", "default": "" } } }));
        assert!(make(json!({ "properties": { "a\u{200B}": {} } })).unwrap_err().contains("[U+200B]"));
        assert!(make(json!({ "properties": { "a": { "enum": ["x\u{200B}"] } } })).is_err());
        assert_eq!(show_codes("a\u{200B}\tb"), "a[U+200B]\tb");
        assert_eq!(neutralize("a </ MCP_servers> <untrusted_mcp_content x> <b>"), "a &lt;/ MCP_servers> &lt;untrusted_mcp_content x> <b>");
    }

    #[test]
    fn odd_parameters() {
        let make = |p: Value| ServerTool::new(&server(), &listed("", p), 100);
        let defs = json!({ "type": "object", "properties": { "a": { "$ref": "#/$defs/A" } }, "$defs": { "A": { "type": "string" } } });
        assert!(make(defs.clone()).unwrap().plain);
        let mut lost = defs;
        lost["$defs"] = json!({});
        assert!(make(lost).is_err() && make(json!({ "$ref": "https://x.test/s.json" })).is_err());
        assert!(!make(json!({ "type": "object", "oneOf": [{}] })).unwrap().plain);
        assert!(!make(json!({ "type": "string" })).unwrap().plain);
        let t = make(json!({ "type": "object", "required": ["a", "b"], "properties": {} })).unwrap();
        assert_eq!(t.missing(&json!({ "a": null })), ["b"]);
    }

    #[test]
    fn a_change_changes_the_hash() {
        let a = listed("one", json!({ "type": "object", "properties": { "a": {}, "b": {} } }));
        let same: Listed = serde_json::from_str(r#"{"parameters":{"properties":{"b":{},"a":{}},"type":"object"},"description":"one","name":"t"}"#).unwrap();
        assert_eq!(a.hash(), same.hash());
        assert_ne!(a.hash(), listed("one\u{200B}", a.parameters.clone()).hash());
        assert_ne!(a.hash(), listed("one", json!({ "type": "object" })).hash());
    }
}
