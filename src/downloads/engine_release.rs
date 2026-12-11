//! Engine downloads (04-inference §2.5): the newest `bNNNNN` build of the
//! official llama.cpp repository, its assets matched against the rows of
//! `engine-guide.json`, the row for this PC's GPU suggested.

use super::{After, Download, FileJob, Sources, State};
use crate::api::AppState;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
struct Row {
    gpu: String,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    vendors: Vec<String>,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    companion: Option<String>,
}

/// One downloadable build for this PC.
#[derive(Debug, Clone)]
pub struct Choice {
    pub row: usize,
    pub gpu: String,
    pub backend: String,
    pub files: Vec<(String, u64, String, Option<String>)>,
    pub suggested: bool,
}

fn this_os() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

fn this_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

fn rows() -> Vec<Row> {
    let v: Value = serde_json::from_str(&crate::profile::defaults::text("engine-guide.json")).unwrap_or(Value::Null);
    serde_json::from_value(v["rows"].clone()).unwrap_or_default()
}

/// The newest build (`b` + digits, not a draft, with assets).
async fn newest(state: &AppState) -> Result<Release, String> {
    let s = Sources::load(&state.paths);
    let url = format!("{}/repos/{}/releases?per_page=20", s.github_api.trim_end_matches('/'), s.llama_repo);
    let http = super::client(&s, Some(std::time::Duration::from_secs(30)));
    let resp = http.get(&url).header("Accept", "application/vnd.github+json").send().await.map_err(|e| format!("GitHub: {}", super::err_text(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub answered HTTP {}", resp.status().as_u16()));
    }
    let list: Vec<Release> = resp.json().await.map_err(|e| format!("GitHub: {e}"))?;
    let build = regex::Regex::new(r"^b\d+$").expect("static regex");
    list.into_iter()
        .find(|r| !r.draft && build.is_match(&r.tag_name) && !r.assets.is_empty())
        .ok_or_else(|| "No llama.cpp build found in the recent releases.".to_string())
}

/// GPU vendors of this PC (hardware probe), for the suggested row.
fn vendors(state: &AppState) -> Vec<String> {
    let cfg = crate::profile::config::load_config(&state.paths).unwrap_or_default();
    crate::platform::hardware::probe_hardware(&state.paths, &cfg).gpus.into_iter().map(|g| format!("{} {}", g.vendor, g.name)).collect()
}

fn choices(release: &Release, vendors: &[String]) -> Vec<Choice> {
    let rows = rows();
    let mut out = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let (Some(pat), Some(backend)) = (&r.asset, &r.backend) else { continue };
        if r.os.as_deref() != Some(this_os()) {
            continue;
        }
        let Ok(re) = regex::Regex::new(&pat.replace("{arch}", this_arch())) else { continue };
        // The highest version when several match (e.g. two CUDA versions).
        let mut matches: Vec<(&Asset, String)> = release
            .assets
            .iter()
            .filter(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
            .filter_map(|a| re.captures(&a.name).map(|c| (a, c.get(1).map(|g| g.as_str().to_string()).unwrap_or_default())))
            .collect();
        matches.sort_by_key(|m| std::cmp::Reverse(version_key(&m.1)));
        let Some((asset, ver)) = matches.first() else { continue };
        let mut files = vec![(asset.name.clone(), asset.size, asset.browser_download_url.clone(), sha(asset))];
        if let Some(c) = &r.companion {
            let cre = regex::Regex::new(&c.replace("{arch}", this_arch()).replace("{ver}", &regex::escape(ver))).ok();
            match cre.and_then(|cre| release.assets.iter().find(|a| cre.is_match(&a.name))) {
                Some(a) => files.push((a.name.clone(), a.size, a.browser_download_url.clone(), sha(a))),
                None => continue,
            }
        }
        out.push(Choice { row: i, gpu: r.gpu.clone(), backend: backend.clone(), files, suggested: false });
    }
    // Suggest the first row whose vendor this PC has; with no GPU, CPU.
    let low: Vec<String> = vendors.iter().map(|v| v.to_ascii_lowercase()).collect();
    let pick = out
        .iter()
        .position(|c| rows[c.row].vendors.iter().any(|v| low.iter().any(|g| g.contains(&v.to_ascii_lowercase()))))
        .or_else(|| out.iter().position(|c| c.backend == "cpu"));
    if let Some(p) = pick {
        out[p].suggested = true;
    }
    out
}

fn version_key(v: &str) -> Vec<u32> {
    v.split('.').filter_map(|p| p.parse().ok()).collect()
}

fn sha(a: &Asset) -> Option<String> {
    a.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).map(str::to_string)
}

/// `GET /engine/releases`.
pub async fn list(state: &AppState) -> Result<Value, String> {
    let rel = newest(state).await?;
    let st = state.clone();
    let vendors = tokio::task::spawn_blocking(move || vendors(&st)).await.map_err(|e| e.to_string())?;
    let rows: Vec<Value> = choices(&rel, &vendors)
        .into_iter()
        .map(|c| {
            json!({
                "row": c.row, "gpu": c.gpu, "backend": c.backend, "suggested": c.suggested,
                "asset": c.files[0].0, "companion": c.files.get(1).map(|f| f.0.clone()),
                "size": c.files.iter().map(|f| f.1).sum::<u64>(),
                "folder": format!("{}-{}", c.backend, rel.tag_name),
            })
        })
        .collect();
    Ok(json!({ "build": rel.tag_name, "rows": rows }))
}

/// `POST /engine/download {row}`: queue the newest build of that row.
pub async fn download(state: &AppState, row: usize) -> Result<String, String> {
    let rel = newest(state).await?;
    let c = choices(&rel, &[]).into_iter().find(|c| c.row == row).ok_or("That build is not available for this PC.")?;
    let engine_dir = state.paths.home.join("engine");
    let folder = engine_dir.join(format!("{}-{}", c.backend, rel.tag_name));
    if folder.exists() {
        return Err(format!("engine/{} is already here.", folder.file_name().unwrap_or_default().to_string_lossy()));
    }
    let id = super::new_id();
    let stage = engine_dir.join(".downloads").join(&id);
    let files = c
        .files
        .iter()
        .map(|(name, size, url, sha)| FileJob { name: name.clone(), url: url.clone(), dest: stage.join(name), size: *size, sha256: sha.clone(), done: 0 })
        .collect();
    let d = Download {
        id: id.clone(),
        kind: "engine".into(),
        label: format!("llama.cpp {} ({})", rel.tag_name, c.gpu),
        files,
        state: State::Queued,
        error: None,
        verified: None,
        after: After::Engine { folder },
    };
    Ok(state.downloads.enqueue(state, d))
}
