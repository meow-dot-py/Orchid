//! Test fixture: programs the model or the user may leave running (08 Phase
//! 8.7). `proc_stub <what> [arguments]`:
//!
//! * `serve <file>`: a web server that answers with the file; prints its
//!   address.
//! * `family <pids>`: starts a child of its own, writes both process ids to
//!   the file, and goes on. `leave <pids>`: the same, but ends at once.
//! * `say <text> <ms> …`: prints each text after its wait, then goes on;
//!   `say … end` ends.
//! * `lines <n>`, `bar`, `fail`: prints and ends.
//! * `write <file> <ms>`: writes the file after the wait, then goes on.
//! * `flood <pid>`: writes its process id to the file, then prints without
//!   a pause.
//! * `sleep`: goes on, without a word.
//!
//! Never shipped.

use std::io::{Read, Write};
use std::time::Duration;

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn say(text: &str) {
    let mut out = std::io::stdout();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

#[allow(clippy::zombie_processes)] // The child it leaves is the point.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    match arg(0) {
        "serve" => {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            say(&format!("Listening on http://{}\n", l.local_addr().unwrap()));
            for mut s in l.incoming().flatten() {
                let _ = s.read(&mut [0u8; 4096]);
                let body = std::fs::read_to_string(arg(1)).unwrap_or_default();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                say("GET /\n");
            }
        }
        "family" | "leave" => {
            let kid = std::process::Command::new(std::env::current_exe().unwrap()).arg("sleep").spawn().unwrap();
            std::fs::write(arg(1), format!("{} {}", std::process::id(), kid.id())).unwrap();
            say("started a child\n");
            if arg(0) == "leave" {
                return;
            }
        }
        "say" => {
            for pair in args[1..].chunks(2) {
                if pair[0] == "end" {
                    return;
                }
                sleep(pair[1].parse().unwrap());
                say(&format!("{}\n", pair[0]));
            }
        }
        "lines" => {
            let n: u64 = arg(1).parse().unwrap();
            let mut out = std::io::BufWriter::new(std::io::stdout());
            for i in 0..n {
                let _ = writeln!(out, "line {i} {}", "x".repeat(80));
            }
            return;
        }
        "bar" => {
            for i in 0..=100 {
                say(&format!("\r\x1b[32m{i:>3}%\x1b[0m"));
            }
            say("\ndone\n");
            return;
        }
        "fail" => {
            eprintln!("no such port");
            std::process::exit(3);
        }
        "write" => {
            sleep(arg(2).parse().unwrap());
            std::fs::write(arg(1), "from the background").unwrap();
            say("written\n");
        }
        "flood" => {
            std::fs::write(arg(1), std::process::id().to_string()).unwrap();
            let page = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\r\n".repeat(64);
            let mut out = std::io::stdout();
            while out.write_all(page.as_bytes()).is_ok() {}
        }
        _ => {}
    }
    loop {
        sleep(60_000);
    }
}
