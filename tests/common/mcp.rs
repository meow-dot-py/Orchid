//! The misbehaving MCP server of `examples/mcp_stub.rs`, and Settings → MCP
//! servers through the API.

use super::api::H;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

// ---- a server to talk to ----------------------------------------------------------

/// A stub with its config and its log.
pub struct Stub {
    pub dir: tempfile::TempDir,
    /// Over HTTP: the process and its port.
    pub http: Option<(std::process::Child, u16)>,
}

impl Drop for Stub {
    fn drop(&mut self) {
        if let Some((child, _)) = &mut self.http {
            let _ = child.kill();
        }
    }
}

pub fn tool(name: &str) -> Value {
    json!({ "name": name, "description": format!("Does {name}."), "inputSchema": { "type": "object", "properties": {} } })
}

pub fn tools(names: &[&str]) -> Value {
    names.iter().map(|n| tool(n)).collect()
}

impl Stub {
    pub fn new(config: Value) -> Self {
        let s = Self { dir: tempfile::TempDir::new().unwrap(), http: None };
        s.set(json!({ "log": s.path("log.txt"), "tools": tools(&["echo"]) }));
        s.set(config);
        s
    }

    pub fn http(config: Value) -> Self {
        use std::io::BufRead;
        let mut s = Self::new(config);
        let mut child = std::process::Command::new(super::mcp_stub_exe()).arg(s.path("config.json")).arg("--http").stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        s.http = Some((child, line.trim().parse().unwrap()));
        s
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Change its config, also while it runs.
    pub fn set(&self, more: Value) {
        let p = self.path("config.json");
        let mut c: Value = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        std::fs::write(&p, c.to_string()).unwrap();
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.http.as_ref().unwrap().1)
    }

    pub fn entry(&self, name: &str) -> Value {
        match &self.http {
            Some(_) => json!({ "name": name, "folder": "*", "type": "http", "url": self.url() }),
            None => json!({ "name": name, "folder": "*", "type": "stdio", "command": super::mcp_stub_exe(), "args": [self.path("config.json")] }),
        }
    }

    pub fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(self.path("log.txt")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    pub fn starts(&self) -> Vec<u32> {
        self.log().iter().filter_map(|l| l["start"].as_u64()).map(|p| p as u32).collect()
    }
}

#[allow(async_fn_in_trait)]
pub trait Mcp {
    async fn attempt(&self, entry: &Value, more: Value) -> (u16, Value);
    async fn put(&self, body: Value) -> (u16, Value);
    async fn add(&self, entry: Value) -> Value;
    async fn server(&self, name: &str) -> Value;
    async fn act(&self, id: &str, what: &str) -> (u16, Value);
}

pub async fn answered(r: reqwest::Response) -> (u16, Value) {
    (r.status().as_u16(), r.json().await.unwrap())
}

impl Mcp for H {
    async fn attempt(&self, entry: &Value, more: Value) -> (u16, Value) {
        let mut body = json!({ "entry": entry });
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        answered(self.post("/mcp/try", body).await).await
    }

    async fn put(&self, body: Value) -> (u16, Value) {
        answered(self.c.put(self.url("/mcp")).json(&body).send().await.unwrap()).await
    }

    /// Connect and save; returns the entry as saved.
    async fn add(&self, entry: Value) -> Value {
        let (status, t) = self.attempt(&entry, json!({})).await;
        assert_eq!(status, 200, "{t}");
        let (status, s) = self.put(json!({ "was": null, "entry": entry, "try_id": t["try_id"] })).await;
        assert_eq!(status, 200, "{s}");
        s["server"]["entry"].clone()
    }

    async fn server(&self, name: &str) -> Value {
        let l = self.get("/mcp").await;
        l["servers"].as_array().unwrap().iter().find(|s| s["entry"]["name"] == name).unwrap_or_else(|| panic!("no {name} in {l}")).clone()
    }

    async fn act(&self, id: &str, what: &str) -> (u16, Value) {
        answered(self.post(&format!("/mcp/{id}/{what}"), json!({})).await).await
    }
}

pub fn id(entry: &Value) -> &str {
    entry["id"].as_str().unwrap()
}

pub fn names(list: &Value) -> Vec<&str> {
    list.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect()
}

pub fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    }
    #[cfg(unix)]
    {
        // A dead one that nobody has reaped yet doesn't count.
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z"))
    }
}

pub async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Orchid's copies of a server, in every Home of this Runtime.
pub fn copies(h: &H, id: &str) -> Vec<PathBuf> {
    let homes = std::fs::read_dir(h.paths.runtime.join("mcp-saved")).unwrap();
    homes.flatten().map(|d| d.path().join(format!("{id}.json"))).filter(|p| p.is_file()).collect()
}

/// Add a server that uses the secret `MY_TOKEN`; returns the entry and where
/// the secret is kept.
pub async fn add_with_secret(h: &H, entry: Value) -> (Value, String) {
    let mut e = entry;
    e["env"] = json!({ "MY_TOKEN": "${secret:MY_TOKEN}" });
    let (status, t) = h.attempt(&e, json!({ "secrets": { "MY_TOKEN": "zq9-very-secret-0451" } })).await;
    assert_eq!(status, 200, "{t}");
    let (status, s) = h.put(json!({ "was": null, "entry": e, "try_id": t["try_id"] })).await;
    assert_eq!(status, 200, "{s}");
    let saved = s["server"]["entry"].clone();
    let place = format!("mcp/{}/MY_TOKEN", id(&saved));
    assert!(h.state.creds.has(&place));
    (saved, place)
}

pub fn write_file(h: &H, change: impl FnOnce(&mut Value)) {
    let p = h.paths.profile_dir().join("mcp.json");
    let mut doc: Value = std::fs::read_to_string(&p).ok().map(|t| serde_json::from_str(&t).unwrap()).unwrap_or(json!({ "format": 1, "servers": [] }));
    change(&mut doc);
    std::fs::write(&p, doc.to_string()).unwrap();
}

pub async fn limit(h: &H, field: &str, value: Value) {
    let r = h.c.put(h.url("/config")).json(&json!({ "limits": { field: value } })).send().await.unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
}
