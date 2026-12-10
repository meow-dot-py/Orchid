//! One Orchid per Home (02-architecture §1, decision 0030), against the real
//! binary in `--no-ui` mode: a second launch of the same Home starts nothing
//! and exits; another Home runs beside it on its own port; the lock never
//! goes stale after a crash.
use serde_json::Value;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn orchid(home: &Path, runtime: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_orchid"));
    c.arg("--no-ui").arg("--home").arg(home).arg("--runtime").arg(runtime).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

/// Wait for the Home's published instance and check its server is that one.
fn wait_instance(home: &Path) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(home.join(".orchid/instance.json")) {
            if let Ok(info) = serde_json::from_str::<Value>(&raw) {
                let url = format!("http://127.0.0.1:{}/api/system/instance", info["port"]);
                if let Ok(r) = reqwest::blocking::get(&url) {
                    if let Ok(live) = r.json::<Value>() {
                        if live["nonce"] == info["nonce"] {
                            return info;
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("Orchid never came up for {}", home.display());
}

fn sessions(port: &Value) -> usize {
    let v: Value = reqwest::blocking::get(format!("http://127.0.0.1:{port}/api/sessions")).unwrap().json().unwrap();
    v["sessions"].as_array().unwrap().len()
}

#[test]
fn one_orchid_per_home_and_homes_side_by_side() {
    let (home_a, home_b, rt_a, rt_b) = (TempDir::new().unwrap(), TempDir::new().unwrap(), TempDir::new().unwrap(), TempDir::new().unwrap());

    let first = Running(orchid(home_a.path(), rt_a.path()).spawn().unwrap());
    let a = wait_instance(home_a.path());
    assert_eq!(a["pid"], first.0.id());
    assert_eq!(a["mode"], "none");

    // Same Home again: finds the running one, starts nothing, exits cleanly.
    let t0 = Instant::now();
    let second = orchid(home_a.path(), rt_a.path()).status().unwrap();
    assert!(second.success(), "second launch exit: {second:?}");
    assert!(t0.elapsed() < Duration::from_secs(15));
    assert_eq!(wait_instance(home_a.path())["pid"], first.0.id(), "the first one still owns the Home");

    // Another Home runs beside it, on its own port, with its own chats.
    let other = Running(orchid(home_b.path(), rt_b.path()).spawn().unwrap());
    let b = wait_instance(home_b.path());
    assert_ne!(a["port"], b["port"]);
    assert_ne!(a["nonce"], b["nonce"]);
    let client = reqwest::blocking::Client::new();
    client.post(format!("http://127.0.0.1:{}/api/sessions", a["port"])).json(&serde_json::json!({ "title": "only in A" })).send().unwrap();
    assert_eq!(sessions(&a["port"]), 1);
    assert_eq!(sessions(&b["port"]), 0);

    // Killed without a clean exit: the OS frees the lock, so the next start
    // owns the Home (nothing stale to clear by hand).
    drop(first);
    let again = Running(orchid(home_a.path(), rt_a.path()).spawn().unwrap());
    let a2 = wait_instance(home_a.path());
    assert_eq!(a2["pid"], again.0.id());
    drop(other);
}
