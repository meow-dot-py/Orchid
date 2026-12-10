//! Engines and devices (spec 04-inference §2.1): every `Home/engine/<name>/`
//! holding `llama-server` is an engine. Each is probed once with `--version`
//! and `--list-devices` and the result is kept in memory until Refresh.
//! Nothing here names a backend: a device ID is whatever llama.cpp prints
//! (`Vulkan0`, `CUDA0`, `ROCm0`, `SYCL0`, `MTL0`, …).

use crate::platform::paths::RuntimePaths;
use crate::profile::config::AppConfig;
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    /// The ID without its trailing digits (`CUDA0` → `CUDA`).
    pub backend: String,
    pub name: String,
    pub total_mb: u64,
    pub free_mb: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Engine {
    pub name: String,
    pub path: PathBuf,
    /// Build number from `--version`, when it prints one.
    pub build: Option<String>,
    pub devices: Vec<Device>,
    /// `--help` lists `--fit`: llama.cpp can fit the model to free memory
    /// (04-inference §2.2).
    #[serde(default)]
    pub fit: bool,
    /// Why the probe failed; such an engine is never picked automatically.
    pub error: Option<String>,
}

/// What a load uses: the binary, and either a device or the CPU.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Selection {
    pub engine: String,
    pub exe: PathBuf,
    /// `--device <id>`; `None` lets llama.cpp choose.
    pub device: Option<String>,
    /// `-ngl 0`: the user chose the CPU.
    pub cpu: bool,
    /// The engine understands `--fit` (04-inference §2.2).
    pub fit: bool,
}

pub const AUTO: &str = "auto";
pub const CPU: &str = "cpu";
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

pub fn exe_name() -> &'static str {
    if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    }
}

/// Backend of a device ID: the ID without trailing digits.
pub fn backend_of(id: &str) -> String {
    id.trim_end_matches(|c: char| c.is_ascii_digit()).to_string()
}

/// Device lines of `llama-server --list-devices`, from any backend:
/// `  <ID>: <name> (<total> MiB, <free> MiB free)`.
pub fn parse_devices(text: &str) -> Vec<Device> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^\s*([A-Za-z][A-Za-z_-]*\d+):\s+(.+?)\s+\((\d+)\s+MiB,\s+(\d+)\s+MiB\s+free\)\s*$").unwrap()
    });
    text.lines()
        .filter_map(|l| re.captures(l))
        .map(|c| Device {
            id: c[1].to_string(),
            backend: backend_of(&c[1]),
            name: c[2].trim().to_string(),
            total_mb: c[3].parse().unwrap_or(0),
            free_mb: c[4].parse().unwrap_or(0),
        })
        .collect()
}

/// `version: 1.1.1-dev (build 13056, commit …)` → `13056`.
pub fn parse_build(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)build\s+(\d+)").unwrap());
    re.captures(text).map(|c| c[1].to_string())
}

/// Folders under `Home/engine/` with a llama-server, plus `custom` when
/// `llama_server_path` points elsewhere. Sorted by name.
pub fn discover(paths: &RuntimePaths, cfg: &AppConfig) -> Vec<(String, PathBuf)> {
    let root = paths.home.join("engine");
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let exe = e.path().join(exe_name());
            exe.is_file().then(|| (e.file_name().to_string_lossy().into_owned(), exe))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    if !cfg.llama_server_path.trim().is_empty() {
        let p = paths.resolve_project_path(&cfg.llama_server_path);
        let inside = p.canonicalize().ok().zip(root.canonicalize().ok()).is_some_and(|(p, r)| p.starts_with(r));
        if p.is_file() && !inside {
            out.push(("custom".into(), p));
        }
    }
    out
}

/// Run `exe <arg>` with a timeout; stdout and stderr together.
fn run_probe(paths: &RuntimePaths, exe: &Path, arg: &str) -> Result<String, String> {
    let mut cmd = Command::new(exe);
    cmd.arg(arg).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    paths.configure_std_env(&mut cmd, true);
    let mut child = cmd.spawn().map_err(|e| format!("Could not run {}: {e}", exe.display()))?;
    // Read both pipes on threads so a chatty binary can't fill one and stall.
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let t1 = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = so.as_mut() {
            let _ = std::io::Read::read_to_string(p, &mut s);
        }
        s
    });
    let t2 = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = se.as_mut() {
            let _ = std::io::Read::read_to_string(p, &mut s);
        }
        s
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > PROBE_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} {arg} did not finish in {}s", exe.display(), PROBE_TIMEOUT.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(format!("{}\n{}", t1.join().unwrap_or_default(), t2.join().unwrap_or_default()))
}

pub fn probe(paths: &RuntimePaths, name: &str, exe: &Path) -> Engine {
    let mut e = Engine { name: name.to_string(), path: exe.to_path_buf(), build: None, devices: Vec::new(), fit: false, error: None };
    match run_probe(paths, exe, "--version") {
        Ok(v) => e.build = parse_build(&v),
        Err(err) => {
            e.error = Some(err);
            return e;
        }
    }
    match run_probe(paths, exe, "--list-devices") {
        Ok(d) => e.devices = parse_devices(&d),
        Err(err) => e.error = Some(err),
    }
    // A build without `--fit` simply loads the old way.
    e.fit = run_probe(paths, exe, "--help").is_ok_and(|h| supports_fit(&h));
    e
}

/// `--help` text lists the `--fit` flag (not only `--fit-target`).
pub fn supports_fit(help: &str) -> bool {
    help.contains("--fit ") || help.contains("--fit,") || help.contains("--fit\t")
}

type CacheKey = (PathBuf, String);
fn cache() -> &'static Mutex<HashMap<CacheKey, Vec<Engine>>> {
    static C: OnceLock<Mutex<HashMap<CacheKey, Vec<Engine>>>> = OnceLock::new();
    C.get_or_init(Mutex::default)
}

/// Every engine, probed (cached per Home and manual path). Blocking.
pub fn catalog(paths: &RuntimePaths, cfg: &AppConfig) -> Vec<Engine> {
    let key = (paths.home.clone(), cfg.llama_server_path.clone());
    if let Some(hit) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return hit.clone();
    }
    let found: Vec<Engine> = discover(paths, cfg).iter().map(|(n, p)| probe(paths, n, p)).collect();
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, found.clone());
    found
}

/// Forget the probes (Settings → Engine → Refresh) and probe again.
pub fn refresh(paths: &RuntimePaths, cfg: &AppConfig) -> Vec<Engine> {
    cache().lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| k.0 != paths.home);
    catalog(paths, cfg)
}

fn preference_rank(cfg: &AppConfig, backend: &str) -> usize {
    cfg.engine_preference
        .iter()
        .position(|b| b.eq_ignore_ascii_case(backend))
        .unwrap_or(cfg.engine_preference.len())
}

/// Pick engine and device from the catalog and `config.json` (§2.1.2).
pub fn select(engines: &[Engine], cfg: &AppConfig) -> Result<Selection, String> {
    if engines.is_empty() {
        return Err(format!(
            "No llama.cpp engine found. Put a llama.cpp build in Home/engine/<name>/ (for example engine/vulkan/{}).",
            exe_name()
        ));
    }
    let want_engine = cfg.engine.trim();
    let want_device = cfg.engine_device.trim();
    let pool: Vec<&Engine> = if want_engine.is_empty() || want_engine.eq_ignore_ascii_case(AUTO) {
        engines.iter().collect()
    } else {
        let e = engines
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(want_engine))
            .ok_or_else(|| format!("Engine '{want_engine}' is not in Home/engine/. Pick another in Settings → Engine."))?;
        vec![e]
    };
    let pick = |e: &Engine, device: Option<String>, cpu: bool| Selection { engine: e.name.clone(), exe: e.path.clone(), device, cpu, fit: e.fit };

    if want_device.eq_ignore_ascii_case(CPU) {
        let e = pool.iter().find(|e| e.error.is_none()).or(pool.first()).unwrap();
        return Ok(pick(e, None, true));
    }
    if !want_device.is_empty() && !want_device.eq_ignore_ascii_case(AUTO) {
        // Two builds of one backend can list the same ID: the first (by name) wins.
        let e = pool
            .iter()
            .find(|e| e.devices.iter().any(|d| d.id.eq_ignore_ascii_case(want_device))).ok_or_else(|| format!("Device '{want_device}' was not found. Refresh or pick another in Settings → Engine."))?;
        let id = e.devices.iter().find(|d| d.id.eq_ignore_ascii_case(want_device)).unwrap().id.clone();
        return Ok(pick(e, Some(id), false));
    }
    // auto: the device with the most free memory; ties by engine_preference.
    let best = pool
        .iter()
        .filter(|e| e.error.is_none())
        .flat_map(|e| e.devices.iter().map(move |d| (*e, d)))
        .max_by(|(_, a), (_, b)| {
            a.free_mb
                .cmp(&b.free_mb)
                .then_with(|| preference_rank(cfg, &b.backend).cmp(&preference_rank(cfg, &a.backend)))
        });
    if let Some((e, d)) = best {
        return Ok(pick(e, Some(d.id.clone()), false));
    }
    // No device listed (a CPU-only build, or an old build): let llama.cpp
    // decide; a working engine first.
    let e = pool.iter().find(|e| e.error.is_none()).or(pool.first()).unwrap();
    Ok(pick(e, None, false))
}

/// Catalog + choice in one step (engine load, `/engine/engines`).
pub fn resolve(paths: &RuntimePaths, cfg: &AppConfig) -> Result<Selection, String> {
    select(&catalog(paths, cfg), cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from a Vulkan build (13056); the GPU name is replaced.
    const VULKAN: &str = "Available devices:\n  Vulkan0: Example GPU (8176 MiB, 7359 MiB free)\n";
    /// The same line format from the other backends (llama.cpp prints every
    /// device through one function), plus log noise that must not match.
    const MIXED: &str = "ggml_vulkan: Found 1 Vulkan devices:\nggml_vulkan: 0 = Example GPU (proprietary driver) | uma: 0 | fp16: 1\nload_backend: loaded CUDA backend from ggml-cuda.dll\nAvailable devices:\n  CUDA0: NVIDIA GeForce RTX 4070 (12281 MiB, 11000 MiB free)\n  ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 24000 MiB free)\n  SYCL0: Intel(R) Arc(TM) A770 Graphics (16225 MiB, 15000 MiB free)\n  MTL0: Apple M2 Pro (21845 MiB, 21845 MiB free)\n";

    fn eng(name: &str, devs: &str) -> Engine {
        Engine { name: name.into(), path: PathBuf::from(name), build: Some("1".into()), devices: parse_devices(devs), fit: false, error: None }
    }

    fn cfg(engine: &str, device: &str) -> AppConfig {
        AppConfig { engine: engine.into(), engine_device: device.into(), ..AppConfig::default() }
    }

    #[test]
    fn parses_every_backend_and_ignores_log_noise() {
        let v = parse_devices(VULKAN);
        assert_eq!(v, vec![Device { id: "Vulkan0".into(), backend: "Vulkan".into(), name: "Example GPU".into(), total_mb: 8176, free_mb: 7359 }]);
        let ids: Vec<String> = parse_devices(MIXED).into_iter().map(|d| d.backend).collect();
        assert_eq!(ids, ["CUDA", "ROCm", "SYCL", "MTL"]);
        assert_eq!(parse_build("version: 1.1.1-dev (build 13056, commit d7e1e799b)"), Some("13056".into()));
        assert!(parse_devices("Available devices:\n").is_empty(), "a CPU-only build lists none");
    }

    #[test]
    fn auto_takes_the_most_free_memory_and_respects_choices() {
        let engines = vec![eng("cuda", "  CUDA0: NVIDIA (12281 MiB, 11000 MiB free)\n"), eng("vulkan", VULKAN)];
        let s = select(&engines, &cfg("auto", "auto")).unwrap();
        assert_eq!((s.engine.as_str(), s.device.as_deref(), s.cpu), ("cuda", Some("CUDA0"), false));
        let s = select(&engines, &cfg("vulkan", "auto")).unwrap();
        assert_eq!(s.device.as_deref(), Some("Vulkan0"));
        let s = select(&engines, &cfg("auto", "vulkan0")).unwrap();
        assert_eq!((s.engine.as_str(), s.device.as_deref()), ("vulkan", Some("Vulkan0")));
        let s = select(&engines, &cfg("auto", "cpu")).unwrap();
        assert!(s.cpu && s.device.is_none());
        assert!(select(&engines, &cfg("rocm", "auto")).unwrap_err().contains("not in Home/engine"));
        assert!(select(&engines, &cfg("auto", "CUDA7")).unwrap_err().contains("not found"));
        assert!(select(&[], &cfg("auto", "auto")).unwrap_err().contains("No llama.cpp engine"));
    }

    #[test]
    fn ties_follow_engine_preference_and_broken_engines_are_skipped() {
        let same = "  Vulkan0: GPU (8000 MiB, 7000 MiB free)\n";
        let mut engines = vec![eng("vulkan", same), eng("cuda", "  CUDA0: GPU (8000 MiB, 7000 MiB free)\n")];
        let mut c = cfg("auto", "auto");
        c.engine_preference = vec!["CUDA".into(), "Vulkan".into()];
        assert_eq!(select(&engines, &c).unwrap().engine, "cuda");
        engines[1].error = Some("crashed".into());
        assert_eq!(select(&engines, &c).unwrap().engine, "vulkan");
        let cpu_only = vec![eng("cpu", "Available devices:\n")];
        let s = select(&cpu_only, &c).unwrap();
        assert_eq!((s.device, s.cpu), (None, false), "no devices: llama.cpp decides");
    }
}
