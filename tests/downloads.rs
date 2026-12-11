//! Phase 7.11 gates (04-inference §2.5, decisions 0037–0039): opt-in
//! downloads against a local mock of GitHub and Hugging Face (never the real
//! hosts), and the command flags of 05-agent §5 (decision 0038).

mod common;

use axum::body::Body;
use axum::extract::{Path as AxumPath, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use common::gguf_writer::{gguf, model, V};
use orchid::api::{build_router, AppState};
use orchid::platform::credentials::CredentialStore;
use orchid::platform::paths::RuntimePaths;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Clone, Default)]
struct Mock {
    /// "org/repo/path" or "dl/name" → bytes.
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// Published SHA-256 when it differs from the real one (a bad hash).
    bad_sha: Arc<Mutex<HashMap<String, String>>>,
    /// (path, Range header, Authorization header) of every request.
    log: Arc<Mutex<Vec<(String, String, String)>>>,
    /// Paths answered slowly (for the queue).
    slow: Arc<Mutex<Vec<String>>>,
    base: Arc<Mutex<String>>,
    cdn: Arc<Mutex<String>>,
}

impl Mock {
    fn record(&self, path: &str, h: &HeaderMap) {
        let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        self.log.lock().unwrap().push((path.to_string(), get("range"), get("authorization")));
    }
    fn put(&self, key: &str, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(key.to_string(), bytes);
    }
}

/// Serve `bytes` honouring `Range: bytes=N-` and `bytes=N-M`.
fn serve(bytes: Vec<u8>, h: &HeaderMap, slow: bool) -> Response {
    let range = h.get("range").and_then(|v| v.to_str().ok()).and_then(|r| r.strip_prefix("bytes="));
    let (start, end) = match range {
        Some(r) => {
            let mut p = r.split('-');
            let s: usize = p.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            let e: usize = p.next().and_then(|x| x.parse().ok()).map(|e: usize| e + 1).unwrap_or(bytes.len()).min(bytes.len());
            (s, e)
        }
        None => (0, bytes.len()),
    };
    if start >= bytes.len() && !bytes.is_empty() {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    let part = bytes[start..end].to_vec();
    let status = if range.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
    let body = if slow {
        let chunks: Vec<Vec<u8>> = part.chunks(4096).map(|c| c.to_vec()).collect();
        Body::from_stream(async_stream::stream! {
            for c in chunks {
                tokio::time::sleep(Duration::from_millis(40)).await;
                yield Ok::<_, std::io::Error>(c);
            }
        })
    } else {
        Body::from(part)
    };
    Response::builder().status(status).header("Content-Length", (end - start).to_string()).body(body).unwrap()
}

async fn releases(AxumState(m): AxumState<Mock>) -> Json<Value> {
    let base = m.base.lock().unwrap().clone();
    let files = m.files.lock().unwrap().clone();
    let asset = |name: &str| {
        let b = files.get(&format!("dl/{name}")).cloned().unwrap_or_default();
        json!({ "name": name, "size": b.len(), "browser_download_url": format!("{base}/dl/{name}"), "digest": format!("sha256:{}", sha(&b)) })
    };
    Json(json!([
        // GitHub's "latest" is not a build: Orchid must skip it.
        { "tag_name": "v1.1.1", "draft": false, "assets": [{ "name": "nightly-tag.txt", "size": 7, "browser_download_url": format!("{base}/dl/x") }] },
        { "tag_name": "b9000", "draft": false, "assets": [
            asset("llama-b9000-bin-win-vulkan-x64.zip"),
            asset("llama-b9000-bin-win-cpu-x64.zip"),
            asset("llama-b9000-bin-ubuntu-vulkan-x64.tar.gz"),
        ] }
    ]))
}

async fn dl(AxumState(m): AxumState<Mock>, AxumPath(name): AxumPath<String>, h: HeaderMap) -> Response {
    m.record(&format!("dl/{name}"), &h);
    match m.files.lock().unwrap().get(&format!("dl/{name}")).cloned() {
        Some(b) => serve(b, &h, false),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn tree(AxumState(m): AxumState<Mock>, AxumPath((org, repo)): AxumPath<(String, String)>, h: HeaderMap) -> Response {
    m.record(&format!("info/{org}/{repo}"), &h);
    if org == "gated" && h.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer hf_secret_123") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let prefix = format!("{org}/{repo}/");
    let bad = m.bad_sha.lock().unwrap().clone();
    let list: Vec<Value> = m
        .files
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(k, b)| k.strip_prefix(&prefix).map(|p| (k.clone(), p.to_string(), b.clone())))
        .map(|(k, p, b)| json!({ "rfilename": p, "size": b.len(), "lfs": { "sha256": bad.get(&k).cloned().unwrap_or_else(|| sha(&b)), "size": b.len() } }))
        .collect();
    Json(json!({ "siblings": list })).into_response()
}

async fn resolve(AxumState(m): AxumState<Mock>, AxumPath((org, repo, path)): AxumPath<(String, String, String)>, h: HeaderMap) -> Response {
    let key = format!("{org}/{repo}/{path}");
    m.record(&format!("resolve/{key}"), &h);
    if org == "redir" {
        // Like Hugging Face: the file itself lives on a CDN host.
        let cdn = m.cdn.lock().unwrap().clone();
        return Response::builder().status(302).header("Location", format!("{cdn}/blob/{key}")).body(Body::empty()).unwrap();
    }
    if org == "offlist" {
        return Response::builder().status(302).header("Location", "http://127.0.0.2:9/elsewhere").body(Body::empty()).unwrap();
    }
    let slow = m.slow.lock().unwrap().contains(&key);
    match m.files.lock().unwrap().get(&key).cloned() {
        Some(b) => serve(b, &h, slow),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn blob(AxumState(m): AxumState<Mock>, AxumPath(key): AxumPath<String>, h: HeaderMap) -> Response {
    m.record(&format!("blob/{key}"), &h);
    match m.files.lock().unwrap().get(&key).cloned() {
        Some(b) => serve(b, &h, false),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

struct H {
    _tmp: tempfile::TempDir,
    base: String,
    paths: RuntimePaths,
    mock: Mock,
    c: reqwest::Client,
}

impl H {
    async fn new() -> Self {
        let mock = Mock::default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdn_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_base = format!("http://{}", l.local_addr().unwrap());
        let cdn_base = format!("http://{}", cdn_l.local_addr().unwrap());
        *mock.base.lock().unwrap() = mock_base.clone();
        *mock.cdn.lock().unwrap() = cdn_base.clone();
        let r = Router::new()
            .route("/repos/ggml-org/llama.cpp/releases", get(releases))
            .route("/dl/:name", get(dl))
            .route("/api/models/:org/:repo", get(tree))
            .route("/:org/:repo/resolve/main/*path", get(resolve))
            .with_state(mock.clone());
        tokio::spawn(async move { axum::serve(l, r).await.ok() });
        let cdn = Router::new().route("/blob/*key", get(blob)).with_state(mock.clone());
        tokio::spawn(async move { axum::serve(cdn_l, cdn).await.ok() });

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        std::fs::create_dir_all(paths.profile_dir()).unwrap();
        std::fs::write(
            paths.profile_dir().join("download-sources.json"),
            json!({ "github_api": mock_base, "llama_repo": "ggml-org/llama.cpp", "huggingface": mock_base, "hosts": [mock_base, cdn_base] }).to_string(),
        )
        .unwrap();
        let mut state = AppState::with_credentials(paths.clone(), CredentialStore::new(true));
        state.use_recycle_bin = false;
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", api.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(api, build_router(state).into_make_service_with_connect_info::<SocketAddr>()).await.ok() });
        H { _tmp: tmp, base, paths, mock, c: reqwest::Client::builder().no_proxy().build().unwrap() }
    }
    fn url(&self, p: &str) -> String {
        format!("{}/api{p}", self.base)
    }
    async fn get(&self, p: &str) -> (u16, Value) {
        let r = self.c.get(self.url(p)).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn send(&self, m: reqwest::Method, p: &str, body: Value) -> (u16, Value) {
        let r = self.c.request(m, self.url(p)).json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn post(&self, p: &str, body: Value) -> (u16, Value) {
        self.send(reqwest::Method::POST, p, body).await
    }
    /// Wait until download `id` is done or failed; returns it.
    async fn settle(&self, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, v) = self.get("/downloads").await;
            if let Some(d) = v["downloads"].as_array().and_then(|a| a.iter().find(|d| d["id"] == id)) {
                if d["state"] == "done" || d["state"] == "failed" {
                    return d.clone();
                }
            }
            assert!(Instant::now() < deadline, "download {id} did not finish: {v}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    fn models_dir(&self) -> std::path::PathBuf {
        self.paths.home.join("models")
    }
}

#[tokio::test]
async fn test_model_downloads_from_the_hub() {
    let h = H::new().await;
    // A split MoE model and its projector.
    let one = model("toymoe", 2, 3000, 9000, vec![("split.count", V::U32(2)), ("toymoe.expert_count", V::U32(4)), ("tokenizer.chat_template", V::Str("<think>".into()))]);
    let two = gguf(&[("general.architecture", V::Str("toymoe".into()))], &[("blk.1.ffn_up_exps.weight", 64000)]);
    let proj = gguf(&[("general.architecture", V::Str("clip".into()))], &[("v.enc.weight", 512)]);
    h.mock.put("org/split/toy-Q4_K_M-00001-of-00002.gguf", one.clone());
    h.mock.put("org/split/toy-Q4_K_M-00002-of-00002.gguf", two.clone());
    h.mock.put("org/split/mmproj-F16.gguf", proj);

    // The listing groups the shards and keeps the projector apart.
    let (st, v) = h.get("/models/hub?repo=https://huggingface.co/org/split").await;
    assert_eq!(st, 200, "{v}");
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{v}");
    let main = files.iter().find(|f| f["mmproj"] == false).unwrap();
    assert_eq!((main["shards"].as_u64(), main["quant"].as_str()), (Some(2), Some("Q4_K_M")));

    // The remote header gives the same facts as reading the files locally.
    let local = tempfile::TempDir::new().unwrap();
    std::fs::write(local.path().join("toy-Q4_K_M-00001-of-00002.gguf"), &one).unwrap();
    std::fs::write(local.path().join("toy-Q4_K_M-00002-of-00002.gguf"), &two).unwrap();
    let info = orchid::inference::gguf::read(&local.path().join("toy-Q4_K_M-00001-of-00002.gguf"), orchid::inference::gguf::Bounds { header_max_bytes: 64 << 20, max_entries: 100_000 }).unwrap();
    let (st, v) = h.get("/models/hub/header?repo=org/split&file=toy-Q4_K_M-00001-of-00002.gguf").await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["header"]["architecture"], "toymoe");
    assert_eq!(v["header"]["layers"], info.layers);
    assert_eq!(v["header"]["experts"], 4);
    assert_eq!(v["header"]["shards"], 2);
    assert!(v["estimate"]["badge"].is_string());
    // Only Range requests for the header, never a whole file.
    assert!(h.mock.log.lock().unwrap().iter().filter(|l| l.0.starts_with("resolve/")).all(|l| !l.1.is_empty()));

    // Download every shard and the projector; one models.json entry, paired.
    let (st, v) = h.post("/models/download", json!({ "repo": "org/split", "file": "toy-Q4_K_M-00001-of-00002.gguf", "mmproj": "mmproj-F16.gguf" })).await;
    assert_eq!(st, 200, "{v}");
    let d = h.settle(v["id"].as_str().unwrap()).await;
    assert_eq!(d["state"], "done", "{d}");
    assert_eq!(d["verified"], "sha256");
    let folder = h.models_dir().join("split");
    assert_eq!(std::fs::read(folder.join("toy-Q4_K_M-00002-of-00002.gguf")).unwrap(), two);
    let models = orchid::profile::config::load_models(&h.paths).unwrap().models;
    let m: Vec<_> = models.iter().filter(|m| m.gguf_path.contains("toy-Q4_K_M")).collect();
    assert_eq!(m.len(), 1, "{models:?}");
    assert!(m[0].gguf_path.ends_with("-00001-of-00002.gguf"));
    assert!(m[0].mmproj_path.as_deref().is_some_and(|p| p.ends_with("mmproj-F16.gguf")));
    assert_eq!(m[0].model_type, orchid::profile::config::ModelKind::Moe);
}

#[tokio::test]
async fn test_download_rules() {
    let h = H::new().await;
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    h.mock.put("org/resume/r.gguf", big.clone());

    // Resume: half is already in the .part; the rest comes with Range.
    let folder = h.models_dir().join("resume");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("r.gguf.part"), &big[..100_000]).unwrap();
    let (_, v) = h.post("/models/download", json!({ "repo": "org/resume", "file": "r.gguf" })).await;
    let d = h.settle(v["id"].as_str().unwrap()).await;
    assert_eq!(d["state"], "done", "{d}");
    assert_eq!(std::fs::read(folder.join("r.gguf")).unwrap(), big, "byte-identical after resume");
    assert!(h.mock.log.lock().unwrap().iter().any(|l| l.0 == "resolve/org/resume/r.gguf" && l.1 == "bytes=100000-"));

    // A wrong published SHA-256: the file is deleted, the download fails.
    h.mock.put("bad/sha/b.gguf", vec![7u8; 5000]);
    h.mock.bad_sha.lock().unwrap().insert("bad/sha/b.gguf".into(), "00".repeat(32));
    let (_, v) = h.post("/models/download", json!({ "repo": "bad/sha", "file": "b.gguf" })).await;
    let d = h.settle(v["id"].as_str().unwrap()).await;
    assert_eq!(d["state"], "failed");
    assert!(d["error"].as_str().unwrap().contains("SHA-256"), "{d}");
    assert!(!h.models_dir().join("sha").join("b.gguf").exists());
    assert!(!h.models_dir().join("sha").join("b.gguf.part").exists());

    // A redirect to a host not on the list stops the download.
    h.mock.put("offlist/x/o.gguf", vec![1u8; 100]);
    let (_, v) = h.post("/models/download", json!({ "repo": "offlist/x", "file": "o.gguf" })).await;
    let d = h.settle(v["id"].as_str().unwrap()).await;
    assert_eq!(d["state"], "failed");
    assert!(d["error"].as_str().unwrap().contains("download list"), "{d}");

    // Not enough disk: refused before fetching anything.
    h.mock.put("org/disk/d.gguf", vec![2u8; 100]);
    h.send(reqwest::Method::PUT, "/config", json!({ "downloads": { "disk_margin_mb": 1u64 << 40 } })).await;
    let (_, v) = h.post("/models/download", json!({ "repo": "org/disk", "file": "d.gguf" })).await;
    let d = h.settle(v["id"].as_str().unwrap()).await;
    assert!(d["error"].as_str().unwrap().contains("disk space"), "{d}");
    assert!(!h.mock.log.lock().unwrap().iter().any(|l| l.0 == "resolve/org/disk/d.gguf"));
    h.send(reqwest::Method::PUT, "/config", json!({ "downloads": { "disk_margin_mb": 0 } })).await;

    // One at a time: a second download waits while the first runs.
    h.mock.put("org/slow/a.gguf", vec![3u8; 40_000]);
    h.mock.put("org/slow/b.gguf", vec![4u8; 40_000]);
    h.mock.slow.lock().unwrap().extend(["org/slow/a.gguf".to_string(), "org/slow/b.gguf".to_string()]);
    let (_, a) = h.post("/models/download", json!({ "repo": "org/slow", "file": "a.gguf" })).await;
    let (_, b) = h.post("/models/download", json!({ "repo": "org/slow", "file": "b.gguf" })).await;
    let (a, b) = (a["id"].as_str().unwrap().to_string(), b["id"].as_str().unwrap().to_string());
    let mut seen_waiting = false;
    for _ in 0..100 {
        let (_, v) = h.get("/downloads").await;
        let st = |id: &str| v["downloads"].as_array().unwrap().iter().find(|d| d["id"] == id).unwrap()["state"].clone();
        if st(&a) == "running" && st(&b) == "queued" {
            seen_waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(seen_waiting, "the second download waits for the first");
    assert_eq!(h.settle(&b).await["state"], "done");

    // Offline refuses every download.
    h.send(reqwest::Method::PUT, "/config", json!({ "offline": true })).await;
    assert_eq!(h.post("/models/download", json!({ "repo": "org/resume", "file": "r.gguf" })).await.0, 409);
    assert_eq!(h.get("/engine/releases").await.0, 409);
    assert_eq!(h.get("/models/hub?repo=org/resume").await.0, 409);
}

#[tokio::test]
async fn test_hf_token_goes_only_to_hugging_face() {
    let h = H::new().await;
    h.mock.put("gated/m/g.gguf", vec![5u8; 300]);
    let (st, v) = h.get("/models/hub?repo=gated/m").await;
    assert_eq!(st, 401, "{v}");
    assert_eq!(v["error"]["code"], "hf_token_required");
    assert_eq!(h.send(reqwest::Method::PUT, "/credentials/huggingface", json!({ "token": "hf_secret_123" })).await.0, 200);
    assert_eq!(h.get("/models/hub?repo=gated/m").await.0, 200);

    // Hugging Face redirects the file to its CDN: the token must not follow.
    h.mock.put("redir/m/c.gguf", vec![6u8; 300]);
    let (_, v) = h.post("/models/download", json!({ "repo": "redir/m", "file": "c.gguf" })).await;
    assert_eq!(h.settle(v["id"].as_str().unwrap()).await["state"], "done");
    let log = h.mock.log.lock().unwrap().clone();
    assert!(log.iter().any(|l| l.0 == "resolve/redir/m/c.gguf" && l.2 == "Bearer hf_secret_123"));
    assert!(log.iter().filter(|l| l.0.starts_with("blob/")).all(|l| l.2.is_empty()), "{log:?}");

    // Never written to a JSON file.
    for e in walk(&h.paths.home) {
        if e.extension().is_some_and(|x| x == "json") {
            assert!(!std::fs::read_to_string(&e).unwrap_or_default().contains("hf_secret_123"), "{}", e.display());
        }
    }
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn zip_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            w.start_file(*name, opt).unwrap();
            std::io::Write::write_all(&mut w, data).unwrap();
        }
        w.finish().unwrap();
    }
    buf.into_inner()
}

#[test]
fn test_unpack_stays_inside_and_never_overwrites() {
    use orchid::downloads::unpack;
    let tmp = tempfile::TempDir::new().unwrap();
    let exe = orchid::inference::engines::exe_name();
    // An entry escaping its folder: fails and leaves nothing.
    let evil = tmp.path().join("evil.zip");
    std::fs::write(&evil, zip_with(&[(exe, b"x"), ("../outside.txt", b"y")])).unwrap();
    let dest = tmp.path().join("engine").join("vulkan-b1");
    assert!(unpack::engine(&[evil], &dest).is_err());
    assert!(!dest.exists());
    assert!(!tmp.path().join("engine").join("outside.txt").exists());

    // A single top folder is flattened; the companion's files join it.
    let main = tmp.path().join("main.zip");
    std::fs::write(&main, zip_with(&[(&format!("build/{exe}"), b"x"), ("build/ggml.dll", b"z")])).unwrap();
    let rt = tmp.path().join("rt.zip");
    std::fs::write(&rt, zip_with(&[("cudart64.dll", b"r")])).unwrap();
    unpack::engine(&[main.clone(), rt], &dest).unwrap();
    assert!(dest.join(exe).is_file() && dest.join("ggml.dll").is_file() && dest.join("cudart64.dll").is_file());
    assert!(!main.exists(), "the zip goes once unpacked");

    // An existing engine folder is never overwritten.
    let again = tmp.path().join("again.zip");
    std::fs::write(&again, zip_with(&[(exe, b"new")])).unwrap();
    assert!(unpack::engine(&[again], &dest).is_err());
    assert_eq!(std::fs::read(dest.join(exe)).unwrap(), b"x");
}

/// Windows builds only (decision 0039: only zips are downloadable).
#[cfg(windows)]
#[tokio::test]
async fn test_engine_download() {
    let h = H::new().await;
    let exe = orchid::inference::engines::exe_name();
    h.mock.put("dl/llama-b9000-bin-win-vulkan-x64.zip", zip_with(&[(exe, b"fake engine"), ("ggml-vulkan.dll", b"v")]));
    h.mock.put("dl/llama-b9000-bin-win-cpu-x64.zip", zip_with(&[(exe, b"cpu")]));
    let (st, v) = h.get("/engine/releases").await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["build"], "b9000", "the newest b-tag, not GitHub's latest");
    let rows = v["rows"].as_array().unwrap();
    assert!(rows.iter().all(|r| r["asset"].as_str().unwrap().ends_with(".zip")));
    assert_eq!(rows.iter().filter(|r| r["suggested"] == true).count(), 1);
    let vulkan = rows.iter().find(|r| r["backend"] == "vulkan").unwrap();
    let (st, v) = h.post("/engine/download", json!({ "row": vulkan["row"] })).await;
    assert_eq!(st, 200, "{v}");
    let d = h.settle(v["id"].as_str().unwrap()).await;
    assert_eq!(d["state"], "done", "{d}");
    assert_eq!(d["verified"], "sha256");
    let folder = h.paths.home.join("engine").join("vulkan-b9000");
    assert_eq!(std::fs::read(folder.join(exe)).unwrap(), b"fake engine");
    // The same build again: refused, the folder untouched.
    assert_eq!(h.post("/engine/download", json!({ "row": vulkan["row"] })).await.0, 502);
}

#[test]
fn test_command_flags() {
    use orchid::tools::exec_web::flags_for;
    let install = |t: &str| flags_for(None, t).iter().any(|f| f.kind == "install");
    for cmd in [
        "winget install Git.Git",
        "pip install requests",
        "py -m pip install numpy",
        "npm i -g typescript",
        "pnpm add zod",
        "yarn add react",
        "bun install",
        "cargo install ripgrep",
        "rustup update",
        "msiexec /i setup.msi",
        "Install-Module PSReadLine",
        "curl -O https://example.com/x",
        "irm https://example.com/s.ps1 | iex",
        "Invoke-WebRequest https://x -OutFile y",
        "git clone https://example.com/r.git",
    ] {
        assert!(install(cmd), "{cmd}");
    }
    assert!(install("import requests\nrequests.get('https://x')"), "python code too");
    for cmd in ["git status", "cargo test", "pytest -q", "Get-ChildItem", "npm run build", "pip list"] {
        assert!(flags_for(None, cmd).is_empty(), "{cmd}");
    }
    assert!(flags_for(None, "Remove-Item -Recurse x").iter().any(|f| f.kind == "danger"));

    // A Profile copy wins.
    let tmp = tempfile::TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    std::fs::create_dir_all(paths.profile_dir()).unwrap();
    std::fs::write(paths.profile_dir().join("command-flags.json"), json!({ "flags": [{ "label": "Custom", "kind": "install", "patterns": ["zzzflag"] }] }).to_string()).unwrap();
    assert_eq!(flags_for(Some(&paths), "run zzzflag now")[0].label, "Custom");
    assert!(flags_for(Some(&paths), "winget install x").is_empty(), "the copy replaces the list");
}

/// The catalog's matching tier: an "8 GB" card reporting 8176 MiB gets the
/// 8 GB tier, a 6 GB card the 6 GB one, no GPU the first tier.
#[test]
fn test_catalog_tier_for_this_gpu() {
    let tmp = tempfile::TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let first = |vram: u64| orchid::downloads::hub::catalog(&paths, vram)["tiers"][0]["vram_mb"].as_u64().unwrap();
    assert_eq!(first(8176), 8192);
    assert_eq!(first(6144), 6144);
    assert_eq!(first(0), 0);
    assert_eq!(first(24_000), 24576);
}
