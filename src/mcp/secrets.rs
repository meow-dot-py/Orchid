//! The keys a server's entry names with `${secret:NAME}` (spec 05 §19,
//! *Secrets*): where they live, putting them in, and taking them out of
//! whatever a server sends.

use super::entry::{secret_ref, Entry, Place};
use super::tools::map_texts;
use crate::platform::credentials::CredentialStore;
use serde_json::Value;
use std::collections::BTreeMap;

/// Where a server's secret is in the credential store.
fn place(id: &str, name: &str) -> String {
    format!("mcp/{id}/{name}")
}

pub fn is_set(creds: &CredentialStore, id: &str, name: &str) -> bool {
    creds.has(&place(id, name))
}

pub fn set(creds: &CredentialStore, id: &str, name: &str, value: &str) -> Result<(), String> {
    creds.set(&place(id, name), value)
}

pub fn delete(creds: &CredentialStore, id: &str, name: &str) {
    let _ = creds.delete(&place(id, name));
}

/// Why a value can't be kept.
pub fn problem(name: &str, value: &str) -> Option<String> {
    let max = super::shipped().secret_max_bytes;
    if value.is_empty() {
        return Some(format!("The secret `{name}` has no value."));
    }
    if value.contains(['\0', '\n', '\r']) {
        return Some(format!("The secret `{name}` must be on one line."));
    }
    (value.len() > max).then(|| format!("The secret `{name}` has {} bytes; Windows keeps at most {max}.", value.len()))
}

/// The values one start of a server uses.
#[derive(Clone, Default)]
pub struct Secrets {
    values: BTreeMap<String, String>,
    /// What to take out of its texts, longest first.
    blank: Vec<(String, String)>,
}

impl Secrets {
    /// `given` first, then the stored ones. `Err`: the names without a value.
    pub fn of(entry: &Entry, id: &str, creds: &CredentialStore, given: &BTreeMap<String, String>) -> Result<Self, Vec<String>> {
        let (mut values, mut missing) = (BTreeMap::new(), Vec::new());
        for name in entry.secrets() {
            let stored = || (!id.is_empty()).then(|| creds.get(&place(id, &name))).flatten();
            match given.get(&name).cloned().or_else(stored).filter(|v| !v.is_empty()) {
                Some(v) => _ = values.insert(name, v),
                None => missing.push(name),
            }
        }
        if !missing.is_empty() {
            return Err(missing);
        }
        let mut blank: Vec<(String, String)> = Vec::new();
        for (name, v) in values.iter().filter(|(_, v)| v.chars().count() >= super::shipped().secret_min_chars) {
            let shown = format!("[secret {name}]");
            // An address in an error has it encoded.
            let encoded: String = url::form_urlencoded::byte_serialize(v.as_bytes()).collect();
            blank.push((v.clone(), shown.clone()));
            blank.push((encoded, shown));
        }
        blank.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.cmp(b)));
        blank.dedup();
        Ok(Self { values, blank })
    }

    pub fn fill(&self, text: &str) -> String {
        secret_ref().replace_all(text, |c: &regex::Captures| self.values.get(&c[1]).cloned().unwrap_or_default()).into_owned()
    }

    /// Where the entry says to go, with the values in it.
    pub fn filled(&self, place: &Place) -> Place {
        let pairs = |l: &[(String, String)]| l.iter().map(|(k, v)| (k.clone(), self.fill(v))).collect();
        match place {
            Place::Program { command, args, cwd, env } => {
                Place::Program { command: self.fill(command), args: args.iter().map(|a| self.fill(a)).collect(), cwd: self.fill(cwd), env: pairs(env) }
            }
            Place::Address { url, headers } => Place::Address { url: self.fill(url), headers: pairs(headers) },
        }
    }

    /// `text` with `[secret NAME]` where a value was.
    pub fn blank(&self, text: &str) -> String {
        self.blank.iter().fold(text.to_string(), |t, (v, shown)| if t.contains(v.as_str()) { t.replace(v.as_str(), shown) } else { t })
    }

    pub fn blank_in(&self, v: &Value) -> Value {
        if self.blank.is_empty() { v.clone() } else { map_texts(v, &|t| self.blank(t)) }
    }

    pub fn same_values(&self, other: &Self) -> bool {
        self.values == other.values
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn in_and_out() {
        let creds = CredentialStore::new(true);
        let e = super::super::entry::check(&json!({ "name": "S", "folder": "*", "type": "http", "url": "https://x.test/${secret:PATH}", "headers": { "A": "Bearer ${secret:KEY}", "B": "${secret:PIN}" } })).unwrap();
        assert_eq!(Secrets::of(&e, "ID", &creds, &BTreeMap::new()).err().unwrap(), ["KEY", "PATH", "PIN"]);
        set(&creds, "ID", "KEY", "abc 123").unwrap();
        set(&creds, "ID", "PIN", "1234").unwrap();
        let given = BTreeMap::from([("PATH".to_string(), "abc 123-long".to_string())]);
        let s = Secrets::of(&e, "ID", &creds, &given).ok().unwrap();
        let Place::Address { url, headers } = s.filled(&e.place) else { panic!() };
        assert_eq!((url.as_str(), headers[0].1.as_str()), ("https://x.test/abc 123-long", "Bearer abc 123"));
        // The longer one first; a short one stays, or half of a text would go.
        assert_eq!(s.blank("abc 123-long, abc 123, abc+123, 1234"), "[secret PATH], [secret KEY], [secret KEY], 1234");
        assert_eq!(s.blank_in(&json!({ "a abc 123": ["abc 123", 5] })), json!({ "a [secret KEY]": ["[secret KEY]", 5] }));
        assert!(problem("A", &"x".repeat(2561)).unwrap().contains("2560") && problem("A", "").is_some() && problem("A", "x").is_none());
    }
}
