//! Model downloads from Hugging Face (04-inference §2.5): a repo's GGUF
//! files, a file's header read remotely before anything is downloaded, the
//! download itself, the starter catalog and the token for gated repos.

use super::{After, Download, FileJob, Sources, State};
use crate::api::AppState;
use crate::inference::gguf;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Credential store key of the Hugging Face token.
pub const TOKEN_KEY: &str = "huggingface";
/// Error code when a repo needs a token (401/403).
pub const TOKEN_REQUIRED: &str = "hf_token_required";

#[derive(Debug, Clone, Deserialize)]
struct Lfs {
    #[serde(default)]
    oid: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    lfs: Option<Lfs>,
}

/// One remote file: path in the repo, size, SHA-256 (LFS).
#[derive(Debug, Clone)]
pub struct RemoteFile {
    pub path: String,
    pub size: u64,
    pub sha256: Option<String>,
}

/// `org/repo`, from the name or a pasted URL.
pub fn parse_repo(input: &str) -> Option<String> {
    let s = input.trim().trim_end_matches('/');
    let s = s.split("huggingface.co/").last().unwrap_or(s);
    let mut parts = s.split('/');
    let (org, name) = (parts.next()?, parts.next()?);
    let ok = |p: &str| !p.is_empty() && p.len() <= 96 && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && p != "." && p != "..";
    (ok(org) && ok(name)).then(|| format!("{org}/{name}"))
}

fn http(state: &AppState, s: &Sources) -> (reqwest::Client, Option<String>) {
    (super::client(s, Some(Duration::from_secs(30))), state.creds.get(TOKEN_KEY).filter(|t| !t.is_empty()))
}

fn status_error(status: u16) -> String {
    match status {
        401 | 403 => TOKEN_REQUIRED.to_string(),
        404 => "That repository doesn't exist (or is private).".to_string(),
        429 => "Hugging Face is limiting requests right now; try again in a minute (a token raises the limit).".to_string(),
        s => format!("Hugging Face answered HTTP {s}"),
    }
}

async fn tree(state: &AppState, repo: &str, dir: &str) -> Result<Vec<Entry>, String> {
    let s = Sources::load(&state.paths);
    let (http, token) = http(state, &s);
    let path = if dir.is_empty() { String::new() } else { format!("/{dir}") };
    let url = format!("{}/api/models/{repo}/tree/main{path}", s.huggingface.trim_end_matches('/'));
    let mut req = http.get(&url);
    if let Some(t) = &token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.map_err(|e| format!("Hugging Face: {}", super::err_text(&e)))?;
    if !resp.status().is_success() {
        return Err(status_error(resp.status().as_u16()));
    }
    resp.json().await.map_err(|e| format!("Hugging Face: {e}"))
}

/// Every `.gguf` in the repo: the root and one level of folders (where
/// repos keep split quantizations).
pub async fn files(state: &AppState, repo: &str) -> Result<Vec<RemoteFile>, String> {
    let mut out = Vec::new();
    let root = tree(state, repo, "").await?;
    for e in &root {
        if e.kind == "directory" {
            for f in tree(state, repo, &e.path).await? {
                if f.kind == "file" && f.path.to_ascii_lowercase().ends_with(".gguf") {
                    out.push(RemoteFile { sha256: f.lfs.and_then(|l| l.oid), path: f.path, size: f.size });
                }
            }
        } else if e.kind == "file" && e.path.to_ascii_lowercase().ends_with(".gguf") {
            out.push(RemoteFile { path: e.path.clone(), size: e.size, sha256: e.lfs.clone().and_then(|l| l.oid) });
        }
    }
    Ok(out)
}

fn shard_re() -> regex::Regex {
    regex::Regex::new(r"(?i)-(\d{5})-of-(\d{5})\.gguf$").expect("static regex")
}

fn quant_of(name: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?i)((?:UD-)?(?:I?Q\d(?:_[A-Z0-9]+)*|BF16|F16|F32|MXFP4))").expect("static regex");
    let base = Path::new(name).file_name()?.to_string_lossy().to_string();
    re.captures_iter(&base).last().map(|c| c[1].to_string())
}

/// Group a repo's files: a split model is one entry named by its first shard.
pub fn group(files: &[RemoteFile]) -> Vec<Value> {
    let re = shard_re();
    let mut groups: BTreeMap<String, (u64, u32)> = BTreeMap::new();
    for f in files {
        let key = match re.captures(&f.path) {
            Some(c) => format!("{}-00001-of-{}.gguf", &f.path[..c.get(0).unwrap().start()], &c[2]),
            None => f.path.clone(),
        };
        let g = groups.entry(key).or_default();
        g.0 += f.size;
        g.1 += 1;
    }
    groups
        .into_iter()
        .map(|(name, (size, shards))| {
            let low = name.to_ascii_lowercase();
            json!({ "name": name, "size": size, "shards": shards, "quant": quant_of(&name), "mmproj": low.contains("mmproj") })
        })
        .collect()
}

/// The files of the entry named `name` (every shard of a split model).
fn members<'a>(files: &'a [RemoteFile], name: &str) -> Vec<&'a RemoteFile> {
    let re = shard_re();
    match re.captures(name) {
        Some(c) => {
            let prefix = &name[..c.get(0).unwrap().start()];
            let mut v: Vec<&RemoteFile> = files.iter().filter(|f| re.captures(&f.path).is_some_and(|fc| &f.path[..fc.get(0).unwrap().start()] == prefix)).collect();
            v.sort_by(|a, b| a.path.cmp(&b.path));
            v
        }
        None => files.iter().filter(|f| f.path == name).collect(),
    }
}

fn resolve_url(s: &Sources, repo: &str, path: &str) -> String {
    // Encode each path part, keeping the characters file names use.
    const PART: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'.').remove(b'-').remove(b'_').remove(b'~');
    let enc: Vec<String> = path.split('/').map(|p| percent_encoding::utf8_percent_encode(p, PART).to_string()).collect();
    format!("{}/{repo}/resolve/main/{}", s.huggingface.trim_end_matches('/'), enc.join("/"))
}

/// Read a remote file's header from its first bytes (`GET /models/hub/header`):
/// fetch a growing prefix of every shard until the reader has what it needs.
pub async fn header(state: &AppState, repo: &str, name: &str) -> Result<gguf::GgufInfo, String> {
    let all = files(state, repo).await?;
    let parts = members(&all, name);
    if parts.is_empty() {
        return Err(format!("{name} is not in {repo}"));
    }
    let cfg = crate::profile::config::load_config(&state.paths).map_err(|e| e.to_string())?;
    let bounds = gguf::bounds(&cfg);
    let s = Sources::load(&state.paths);
    let (http, token) = http(state, &s);
    let dir = std::env::temp_dir().join(format!("orchid-header-{}", super::new_id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut want = 4u64 << 20;
    let res = loop {
        let mut prefixes = Vec::new();
        for (i, f) in parts.iter().enumerate() {
            let url = resolve_url(&s, repo, &f.path);
            let mut req = http.get(&url).header(reqwest::header::RANGE, format!("bytes=0-{}", want.min(f.size.max(1)) - 1));
            if let Some(t) = &token {
                req = req.bearer_auth(t);
            }
            let resp = req.send().await.map_err(|e| format!("Hugging Face: {}", super::err_text(&e)))?;
            if !resp.status().is_success() {
                break;
            }
            // At most what was asked for, even if the server ignores Range.
            let limit = want.min(f.size.max(1)) as usize;
            let mut bytes: Vec<u8> = Vec::with_capacity(limit.min(8 << 20));
            let mut stream = resp.bytes_stream();
            use futures_util::StreamExt;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| e.to_string())?;
                let take = chunk.len().min(limit - bytes.len());
                bytes.extend_from_slice(&chunk[..take]);
                if bytes.len() >= limit {
                    break;
                }
            }
            let p = dir.join(format!("{i}.gguf"));
            std::fs::write(&p, &bytes).map_err(|e| e.to_string())?;
            prefixes.push((p, f.size));
        }
        if prefixes.len() != parts.len() {
            break Err("Couldn't read the start of the file from Hugging Face.".to_string());
        }
        match gguf::read_prefixes(&prefixes, bounds) {
            Ok(info) => break Ok(info),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && want < bounds.header_max_bytes => want = (want * 4).min(bounds.header_max_bytes),
            Err(e) => break Err(format!("The file's header can't be read: {e}")),
        }
    };
    let _ = std::fs::remove_dir_all(&dir);
    res
}

/// `POST /models/download`: queue a model (every shard) and, optionally, a
/// projector, into `models/<repo-name>/`.
pub async fn download(state: &AppState, repo: &str, name: &str, mmproj: Option<&str>) -> Result<String, String> {
    let all = files(state, repo).await?;
    let mut picked: Vec<&RemoteFile> = members(&all, name);
    if picked.is_empty() {
        return Err(format!("{name} is not in {repo}"));
    }
    if let Some(m) = mmproj {
        picked.extend(members(&all, m));
    }
    let s = Sources::load(&state.paths);
    let cfg = crate::profile::config::load_config(&state.paths).map_err(|e| e.to_string())?;
    let models_dir = state.paths.resolve_project_path(&cfg.models_dir);
    let repo_name = repo.split('/').nth(1).unwrap_or(repo);
    let folder = models_dir.join(super::safe_relative(repo_name).ok_or("bad repository name")?);
    let mut files = Vec::new();
    for f in picked {
        // Keep only the file name: a repo's subfolders don't matter here.
        let file_name = Path::new(&f.path).file_name().map(|n| n.to_string_lossy().to_string()).ok_or("bad file name")?;
        let rel = super::safe_relative(&file_name).ok_or("bad file name")?;
        files.push(FileJob { name: file_name, url: resolve_url(&s, repo, &f.path), dest: folder.join(rel), size: f.size, sha256: f.sha256.clone(), done: 0 });
    }
    let d = Download {
        id: super::new_id(),
        kind: "model".into(),
        label: format!("{repo} · {}", quant_of(name).unwrap_or_else(|| name.to_string())),
        files,
        state: State::Queued,
        error: None,
        verified: None,
        after: After::Model { folder },
    };
    Ok(state.downloads.enqueue(state, d))
}

/// After a model download: scan its folder and add what's new to
/// `models.json` (header facts, projector paired).
pub fn register_models(paths: &crate::platform::paths::RuntimePaths, folder: &Path) -> Result<(), String> {
    use crate::profile::config::{load_models, save_models, scan_models_dir};
    let found = scan_models_dir(paths, &folder.to_string_lossy()).map_err(|e| e.to_string())?;
    let mut reg = load_models(paths).map_err(|e| e.to_string())?;
    let norm = |p: &str| paths.resolve_project_path(p).to_string_lossy().replace('\\', "/").to_lowercase();
    for mut m in found {
        if reg.models.iter().any(|x| norm(&x.gguf_path) == norm(&m.gguf_path)) {
            continue;
        }
        while reg.models.iter().any(|x| x.id == m.id) {
            m.id = format!("{}-dl", m.id);
        }
        reg.models.push(m);
    }
    save_models(paths, reg).map_err(|e| e.to_string())?;
    Ok(())
}

/// `GET /models/catalog`: the starter list, the tier for this GPU first.
pub fn catalog(paths: &crate::platform::paths::RuntimePaths, vram_mb: u64) -> Value {
    let parse = |t: &str| serde_json::from_str::<Value>(t).ok();
    let doc = std::fs::read_to_string(paths.profile_dir().join("catalog.json"))
        .ok()
        .and_then(|t| parse(&t))
        .or_else(|| parse(&crate::profile::defaults::text("catalog.json")))
        .unwrap_or(Value::Null);
    let mut tiers: Vec<Value> = doc["tiers"].as_array().cloned().unwrap_or_default();
    // The largest tier this GPU reaches goes first.
    let fits = |t: &Value| t["vram_mb"].as_u64().unwrap_or(0) <= vram_mb.max(1);
    let best = tiers.iter().enumerate().filter(|(_, t)| fits(t)).max_by_key(|(_, t)| t["vram_mb"].as_u64().unwrap_or(0)).map(|(i, _)| i);
    if let Some(i) = best {
        let t = tiers.remove(i);
        tiers.insert(0, t);
    }
    json!({ "vram_mb": vram_mb, "tiers": tiers, "matched": best.is_some() })
}

/// Where a downloaded model ends up (for the UI's "already here" check).
pub fn folder_for(paths: &crate::platform::paths::RuntimePaths, models_dir: &str, repo: &str) -> Option<PathBuf> {
    let name = repo.split('/').nth(1)?;
    Some(paths.resolve_project_path(models_dir).join(super::safe_relative(name)?))
}
