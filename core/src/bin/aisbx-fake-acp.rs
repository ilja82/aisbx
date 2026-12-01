//! A fake ACP adapter for the relay tests (core/tests/step_relay.rs): a local program in place of
//! `sbx exec … aisbx-acp` that answers a scripted dialogue. It is never shipped: the release builds
//! only the `aisbx` and `aisbx-ui` packages.
//!
//! `aisbx-fake-acp <mode> [record-file]`. Every line it reads goes to the record file as it came.
//! The modes:
//!
//! - `echo`: answers each request with `{"result": {"method": …}}`, a `session/prompt` with a
//!   `session/update` notification first; exits 0 at the end of stdin.
//! - `garbage`: first a non-JSON line, a non-object, a line without `jsonrpc` and a line that is
//!   not UTF-8, then as `echo`.
//! - `huge`: one valid notification, then a 70 MiB line, then waits.
//! - `quit:N`: answers the first request, then exits N.
//! - `mute:N`: reads one line, then exits N without a word.
//! - `deaf`: never reads stdin; waits.
//! - `flood`: writes notifications until it is stopped.
//! - `burst`: writes 12 MiB of notifications without reading stdin, then exits 0.
//! - `gone:N`: exits N at once, without reading or writing.
//! - `stubborn`: as `echo`, but stays after the end of stdin.
//! - `junk`: first 6000 lines of 1000 bytes that are not JSON, then as `echo`.
//! - `noisy`: first 6 MiB on stderr, then as `echo`.
//! - `parting`: one 5 MiB notification and ten small ones, then exits 0 without reading stdin.

use std::io::{BufRead, Write};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().cloned().unwrap_or_else(|| "echo".into());
    let mut record = args.get(1).map(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .expect("the record file")
    });
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let (mode, code) = match mode.split_once(':') {
        Some((m, c)) => (m.to_string(), c.parse::<i32>().unwrap_or(1)),
        None => (mode, 0),
    };
    let wait = || std::thread::sleep(Duration::from_secs(120));
    match mode.as_str() {
        "garbage" => {
            out.write_all(b"not json at all\n[1, 2]\n{\"id\": 1}\n\xff\xfe{}\n")
                .unwrap();
            out.flush().unwrap();
        }
        "huge" => {
            writeln!(out, r#"{{"jsonrpc":"2.0","method":"fake/hello"}}"#).unwrap();
            let line = vec![b'x'; 70 << 20];
            let _ = out.write_all(&line);
            let _ = out.write_all(b"\n");
            let _ = out.flush();
            wait();
            return;
        }
        "deaf" => {
            wait();
            return;
        }
        "gone" => std::process::exit(code),
        "junk" => {
            let line = "j".repeat(999);
            for _ in 0..6000 {
                writeln!(out, "{line}").unwrap();
            }
            out.flush().unwrap();
        }
        "noisy" => {
            let line = "e".repeat(1023);
            let mut err = std::io::stderr().lock();
            for _ in 0..6 * 1024 {
                writeln!(err, "{line}").unwrap();
            }
        }
        "parting" => {
            let pad = "p".repeat(5 << 20);
            writeln!(
                out,
                r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"n":0,"pad":"{pad}"}}}}"#
            )
            .unwrap();
            for n in 1..=10 {
                writeln!(
                    out,
                    r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"n":{n}}}}}"#
                )
                .unwrap();
            }
            out.flush().unwrap();
            return;
        }
        "burst" => {
            let pad = "p".repeat(1000);
            for n in 0..12 * 1024 {
                let line = format!(
                    r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"n":{n},"pad":"{pad}"}}}}"#
                );
                if writeln!(out, "{line}").is_err() {
                    std::process::exit(1);
                }
            }
            let _ = out.flush();
            return;
        }
        "flood" => {
            let mut n = 0u64;
            loop {
                n += 1;
                let line = format!(
                    r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"n":{n},"pad":"{}"}}}}"#,
                    "p".repeat(1000)
                );
                if writeln!(out, "{line}").is_err() {
                    return;
                }
            }
        }
        _ => {}
    }
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if let Some(file) = &mut record {
            writeln!(file, "{line}").unwrap();
        }
        if mode == "mute" {
            std::process::exit(code);
        }
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let (Some(id), Some(method)) = (msg.get("id"), msg["method"].as_str()) else {
            continue;
        };
        if method == "session/prompt" {
            let update = serde_json::json!({"jsonrpc": "2.0", "method": "session/update",
                "params": {"update": {"sessionUpdate": "agent_message_chunk", "prompt": msg["params"]["n"]}}});
            writeln!(out, "{update}").unwrap();
        }
        let reply = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {"method": method}});
        writeln!(out, "{reply}").unwrap();
        out.flush().unwrap();
        if mode == "quit" {
            std::process::exit(code);
        }
    }
    if mode == "stubborn" {
        wait();
    }
    std::process::exit(code);
}
