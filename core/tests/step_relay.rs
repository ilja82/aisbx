//! The relay of `aisbx step` against a fake ACP adapter (src/bin/aisbx-fake-acp.rs): a local
//! child in place of `sbx exec`, so these run without a sandbox, on every platform. They are
//! acceptance criteria 3 to 8 of the step protocol (docs/step-protocol.md, *The pipe*).

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aisbx_core::step::Emitter;
use aisbx_core::step_relay::{
    relay, Adapter, Config, LocalAdapter, Outcome, ADAPTER_STDERR_LIMIT, RAW_LOG_LIMIT, WARN_LINES,
};
use serde_json::{json, Value};

const FAKE: &str = env!("CARGO_BIN_EXE_aisbx-fake-acp");
/// How long a caller waits for an event before the test fails.
const PATIENCE: Duration = Duration::from_secs(20);

/// The caller's side, on a thread: lines to aisbx's stdin, events from its stdout.
struct Caller {
    stdin: Option<std::io::PipeWriter>,
    /// Every line written to aisbx's stdin, for the fixtures.
    sent: Arc<Mutex<Vec<String>>>,
    events: mpsc::Receiver<Value>,
    interrupts: Arc<AtomicU32>,
}

impl Caller {
    fn send_raw(&mut self, bytes: &[u8]) {
        // A write fails once the session is over and aisbx's stdin is gone; that is no error.
        self.sent
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(bytes).into_owned());
        let stdin = self.stdin.as_mut().expect("stdin is open");
        let _ = stdin
            .write_all(bytes)
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush());
    }

    fn send(&mut self, msg: &str) {
        self.send_raw(format!(r#"{{"kind": "acp", "msg": {msg}}}"#).as_bytes());
    }

    fn close(&mut self) {
        self.stdin = None;
    }

    /// The next event that matches, skipping the others.
    fn wait_for(&mut self, what: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + PATIENCE;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let event = self.events.recv_timeout(left).expect("the event came");
            if what(&event) {
                return event;
            }
        }
    }

    /// The adapter's reply to request `id`.
    fn reply(&mut self, id: u64) -> Value {
        self.wait_for(|e| e["kind"] == "acp" && e["msg"]["id"] == id)
    }

    fn ctrl_c(&self) {
        self.interrupts.fetch_add(1, Ordering::SeqCst);
    }
}

/// Every event line, and each one to the caller as it is written.
struct Sink {
    /// How long the first write waits: a caller that is slow once.
    stall: Option<Duration>,
    partial: Vec<u8>,
    all: Arc<Mutex<Vec<Value>>>,
    text: Arc<Mutex<String>>,
    tx: mpsc::Sender<Value>,
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(stall) = self.stall.take() {
            std::thread::sleep(stall);
        }
        self.partial.extend_from_slice(buf);
        while let Some(i) = self.partial.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=i).collect();
            self.text
                .lock()
                .unwrap()
                .push_str(std::str::from_utf8(&line).expect("events are UTF-8"));
            let event: Value = serde_json::from_slice(&line).expect("an event is one JSON line");
            self.all.lock().unwrap().push(event.clone());
            let _ = self.tx.send(event);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A sink that never takes a byte: a caller that stops reading stdout.
struct Stuck;

impl Write for Stuck {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        loop {
            std::thread::park();
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Session {
    outcome: Outcome,
    events: Vec<Value>,
    /// The lines the caller wrote, and aisbx's stdout and `acp.ndjson` as written.
    stdin_text: Vec<String>,
    stdout_text: String,
    log_text: String,
    /// `acp.ndjson`.
    log: Vec<Value>,
    /// What the adapter read on its stdin, line by line.
    record: Vec<String>,
    /// `acp-stderr.txt`.
    stderr_text: String,
    elapsed: Duration,
}

impl Session {
    fn kinds(&self) -> Vec<&str> {
        self.events
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect()
    }

    fn warnings(&self, prefix: &str) -> Vec<String> {
        self.events
            .iter()
            .filter(|e| e["kind"] == "warn")
            .map(|e| e["message"].as_str().unwrap().to_string())
            .filter(|m| m.starts_with(prefix))
            .collect()
    }

    /// The `msg`s of the `acp` events, as the caller got them.
    fn replies(&self) -> Vec<&Value> {
        self.events
            .iter()
            .filter(|e| e["kind"] == "acp")
            .map(|e| &e["msg"])
            .collect()
    }
}

fn scratch(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aisbx-relay-{}-{}-{name}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Setup {
    mode: &'static str,
    /// From the start to the timeout's `stopping`.
    stop_in: Duration,
    grace: Duration,
    /// A caller that never reads stdout.
    stuck: bool,
    /// A caller that takes nothing from stdout for this long, once.
    stall: Option<Duration>,
    /// A stop that waits for the adapter to end by itself, as one in a sandbox does after its
    /// TERM; it kills only after [`POLITE`].
    polite: bool,
}

/// How long a polite stop waits before it kills.
const POLITE: Duration = Duration::from_secs(10);

/// [`LocalAdapter`] with a stop that waits up to [`POLITE`] for the adapter to end.
struct PoliteAdapter(LocalAdapter);

impl Adapter for PoliteAdapter {
    fn spawn(&mut self) -> std::io::Result<std::process::Child> {
        self.0.spawn()
    }

    fn stop(&mut self, child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
        let end = Instant::now() + POLITE;
        while Instant::now() < end {
            if let Ok(Some(status)) = child.try_wait() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.0.stop(child)
    }
}

impl Setup {
    fn new(mode: &'static str) -> Self {
        Self {
            mode,
            stop_in: Duration::from_secs(60),
            grace: Duration::from_secs(5),
            stuck: false,
            stall: None,
            polite: false,
        }
    }
}

/// Run one session against the fake adapter in `setup.mode`, the caller driven by `script`.
fn session(setup: Setup, script: impl FnOnce(&mut Caller) + Send + 'static) -> Session {
    let dir = scratch(setup.mode);
    let record = dir.join("record.txt");
    let (stdin_rx, stdin_tx) = std::io::pipe().unwrap();
    let (tx, rx) = mpsc::channel();
    let all = Arc::new(Mutex::new(Vec::new()));
    let text = Arc::new(Mutex::new(String::new()));
    let mut emit = match setup.stuck {
        true => Emitter::new(Box::new(Stuck)),
        false => Emitter::new(Box::new(Sink {
            stall: setup.stall,
            partial: Vec::new(),
            all: Arc::clone(&all),
            text: Arc::clone(&text),
            tx,
        })),
    };
    let interrupts = Arc::new(AtomicU32::new(0));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut caller = Caller {
        stdin: Some(stdin_tx),
        sent: Arc::clone(&sent),
        events: rx,
        interrupts: Arc::clone(&interrupts),
    };
    let script = std::thread::spawn(move || {
        script(&mut caller);
        // Keep stdin as the script left it until the session is over.
        std::thread::sleep(Duration::from_secs(600));
        drop(caller);
    });
    let local = LocalAdapter {
        argv: vec![
            FAKE.to_string(),
            setup.mode.to_string(),
            record.display().to_string(),
        ],
    };
    let mut adapter: Box<dyn Adapter> = match setup.polite {
        true => Box::new(PoliteAdapter(local)),
        false => Box::new(local),
    };
    let config = Config {
        stop_at: Instant::now() + setup.stop_in,
        grace: setup.grace,
        log: dir.join("acp.ndjson"),
        stderr: dir.join("acp-stderr.txt"),
    };
    let start = Instant::now();
    let outcome = relay(
        adapter.as_mut(),
        Box::new(stdin_rx),
        &mut emit,
        &interrupts,
        &config,
    );
    let elapsed = start.elapsed();
    let finished = emit.finish_within(match setup.stall {
        Some(stall) => stall + Duration::from_secs(5),
        None => Duration::from_millis(200),
    });
    assert_eq!(
        finished, !setup.stuck,
        "only a stuck caller leaves events unwritten"
    );
    drop(script);
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let log = read("acp.ndjson")
        .lines()
        .map(|l| serde_json::from_str(l).expect("acp.ndjson is JSON lines"))
        .collect();
    let record = read("record.txt").lines().map(str::to_string).collect();
    let events: Vec<Value> = all.lock().unwrap().clone();
    let stdout_text = text.lock().unwrap().clone();
    let log_text = read("acp.ndjson");
    let stderr_text = read("acp-stderr.txt");
    let _ = std::fs::remove_dir_all(&dir);
    let stdin_text = sent.lock().unwrap().clone();
    Session {
        outcome,
        events,
        stdin_text,
        stdout_text,
        log_text,
        log,
        record,
        stderr_text,
        elapsed,
    }
}

/// With `AISBX_STEP_FIXTURES=<folder>` (tests/step), write a session's golden files there:
/// `<name>.ndjson` (the events on stdout), `<name>-stdin.ndjson` (the caller's lines) and
/// `<name>-acp.ndjson` (the wire log). `step::tests::the_golden_fixtures_follow_the_protocol`
/// checks them.
fn record(name: &str, s: &Session) {
    let Some(dir) = std::env::var_os("AISBX_STEP_FIXTURES") else {
        return;
    };
    let dir = PathBuf::from(dir);
    let stdin: String = s.stdin_text.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(dir.join(format!("{name}.ndjson")), &s.stdout_text).unwrap();
    std::fs::write(dir.join(format!("{name}-stdin.ndjson")), stdin).unwrap();
    std::fs::write(dir.join(format!("{name}-acp.ndjson")), &s.log_text).unwrap();
}

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}"#;
const NEW: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/w","mcpServers":[]}}"#;

fn prompt(id: u64, n: u64) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"session/prompt","params":{{"sessionId":"s","n":{n},"prompt":[{{"type":"text","text":"turn {n}"}}]}}}}"#
    )
}

/// Criterion 3: a session without a prompt, ended by the caller.
#[test]
fn a_session_without_a_prompt_ends_when_the_caller_closes_stdin() {
    let s = session(Setup::new("echo"), |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.send(NEW);
        c.reply(1);
        c.close();
    });
    let o = &s.outcome;
    assert_eq!(o.error, None);
    assert_eq!(
        (o.started, o.exit, o.stopped, o.closed_by, o.forced),
        (true, Some(0), None, Some("caller"), false)
    );
    assert_eq!((o.messages_out, o.messages_in), (2, 2));
    assert!(!s.kinds().contains(&"acp_closed"), "{:?}", s.kinds());
}

/// Criterion 3: a caller that closes stdin before it sends anything ends cleanly.
#[test]
fn a_caller_that_closes_stdin_at_once_ends_cleanly() {
    let s = session(Setup::new("echo"), |c| c.close());
    let o = &s.outcome;
    assert_eq!(o.error, None);
    assert_eq!(
        (o.started, o.exit, o.closed_by, o.forced),
        (false, Some(0), Some("caller"), false)
    );
    assert!(s.log.is_empty() && s.record.is_empty());
}

/// Criterion 4: two prompts, in order both ways, each message once in acp.ndjson.
#[test]
fn two_prompts_pass_in_order_and_the_log_holds_each_message_once() {
    let sent = [
        INITIALIZE.to_string(),
        NEW.to_string(),
        prompt(2, 1),
        prompt(3, 2),
    ];
    let script_sent = sent.clone();
    let s = session(Setup::new("echo"), move |c| {
        c.send(&script_sent[0]);
        c.send(&script_sent[1]);
        c.reply(1);
        c.send(&script_sent[2]);
        c.reply(2);
        c.send(&script_sent[3]);
        c.reply(3);
        c.close();
    });
    assert_eq!(s.outcome.error, None);
    record("relay-session", &s);
    assert_eq!(
        s.record, sent,
        "the adapter read every message unchanged, in order"
    );
    let replies: Vec<String> = s
        .replies()
        .iter()
        .map(|m| match m.get("id") {
            Some(id) => format!("reply {id}"),
            None => format!("update {}", m["params"]["update"]["prompt"]),
        })
        .collect();
    assert_eq!(
        replies,
        ["reply 0", "reply 1", "update 1", "reply 2", "update 2", "reply 3"]
    );
    let o = &s.outcome;
    assert_eq!((o.messages_out, o.messages_in), (4, 6));
    assert_eq!(s.log.len(), 10, "every message once");
    let dirs = |d: &str| s.log.iter().filter(|l| l["dir"] == d).count();
    assert_eq!((dirs("out"), dirs("in")), (4, 6));
    let bytes: u64 = sent.iter().map(|m| m.len() as u64).sum();
    assert_eq!(o.bytes_out, bytes);
    // Every event is numbered, the envelopes too.
    for (i, e) in s.events.iter().enumerate() {
        assert_eq!(e["seq"], i as u64 + 1);
        assert_eq!(e["phase"], "work");
        assert!(e["t"].is_string());
    }
}

/// Criterion 5: what the adapter sends that is not one JSON-RPC message is one warning each,
/// logged raw, and never forwarded.
#[test]
fn bad_adapter_lines_are_one_warning_each_and_not_forwarded() {
    let s = session(Setup::new("garbage"), |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.close();
    });
    record("relay-adapter-hygiene", &s);
    assert_eq!(s.outcome.error, None);
    let warned = s.warnings("adapter:");
    assert_eq!(warned.len(), 4, "{warned:?}");
    for (w, want) in warned
        .iter()
        .zip(["not JSON", "not a JSON object", "jsonrpc", "not UTF-8"])
    {
        assert!(w.contains(want), "{w}");
    }
    assert_eq!(s.replies().len(), 1, "only the reply");
    let raw: Vec<&Value> = s.log.iter().filter(|l| l.get("msg").is_none()).collect();
    assert_eq!(raw.len(), 4);
    assert_eq!(raw[0]["raw"], "not json at all");
    assert_eq!(raw[3]["raw_b64"], "//57fQ==");
    assert!(raw.iter().all(|l| l["dir"] == "in"));
}

/// Criterion 5: a line over 64 MiB from the adapter loses the framing and ends the work.
#[test]
fn an_adapter_line_over_64_mib_ends_the_work() {
    let s = session(Setup::new("huge"), |_| {});
    let o = &s.outcome;
    assert!(
        o.error.as_deref().unwrap().contains("framing is lost"),
        "{o:?}"
    );
    assert!(o.forced && o.started);
    assert_eq!(s.replies().len(), 1, "the notification before it");
    assert_eq!(o.closed_by, None, "the adapter did not end the session");
    assert!(!s.kinds().contains(&"acp_closed"), "{:?}", s.kinds());
}

/// Criterion 5: what the caller sends that is not an envelope with one JSON-RPC message is one
/// warning each, and nothing reaches the adapter but the good lines.
#[test]
fn bad_caller_lines_are_one_warning_each() {
    let s = session(Setup::new("echo"), |c| {
        c.send_raw(b"garbage");
        c.send_raw(b"[1]");
        c.send_raw(br#"{"kind": "cancel"}"#);
        c.send(r#"{"id": 9, "method": "x"}"#);
        c.send(r#"[1, 2]"#);
        c.send_raw(b"\xff\xfe{}");
        let mut long = br#"{"kind": "acp", "msg": {"jsonrpc": "2.0", "pad": ""#.to_vec();
        long.extend(std::iter::repeat_n(b'x', 17 << 20));
        long.extend(br#""}}"#);
        c.send_raw(&long);
        c.send(INITIALIZE);
        c.reply(0);
        c.close();
    });
    assert_eq!(s.outcome.error, None);
    let warned = s.warnings("stdin:");
    assert_eq!(warned.len(), 7, "{warned:?}");
    assert!(warned[5].contains("not UTF-8") && warned[6].contains("over 16 MiB"));
    assert_eq!(s.record, [INITIALIZE]);
    assert_eq!(s.outcome.messages_out, 1);
    assert_eq!(s.log.len(), 2);
}

/// Criterion 6: a method aisbx has never seen passes unchanged, byte for byte.
#[test]
fn an_unknown_method_passes_unchanged() {
    let odd = r#"{"jsonrpc":"2.0", "id": 7, "method": "_vendor/never_seen",  "params": {"z": 1, "a": [1.50, 1e3, "é"]}}"#;
    let s = session(Setup::new("echo"), move |c| {
        c.send(odd);
        c.reply(7);
        c.close();
    });
    assert_eq!(s.record, [odd]);
    assert_eq!(s.log[0]["msg"]["method"], "_vendor/never_seen");
    assert_eq!(
        s.replies()[0]["result"],
        json!({"method": "_vendor/never_seen"})
    );
}

/// Criterion 7: the adapter ends first: `acp_closed` with its exit code.
#[test]
fn an_adapter_that_ends_first_is_acp_closed_with_its_exit_code() {
    let s = session(Setup::new("quit:3"), |c| {
        c.send(INITIALIZE);
    });
    record("relay-adapter-closed", &s);
    let o = &s.outcome;
    assert_eq!(o.error, None);
    assert_eq!(
        (o.exit, o.closed_by, o.forced),
        (Some(3), Some("adapter"), false)
    );
    let closed = s.events.iter().find(|e| e["kind"] == "acp_closed").unwrap();
    assert_eq!(closed["exit"], 3);
    assert_eq!(s.kinds().last(), Some(&"acp_closed"));
}

/// An adapter that ends without a word after the caller spoke is an ACP failure.
#[test]
fn an_adapter_that_ends_before_its_first_message_is_an_acp_error() {
    let s = session(Setup::new("mute:4"), |c| c.send(INITIALIZE));
    let o = &s.outcome;
    assert!(
        o.error
            .as_deref()
            .unwrap()
            .contains("before its first message"),
        "{o:?}"
    );
    assert_eq!((o.started, o.exit), (false, Some(4)));
}

/// An adapter that ends without a word before the caller spoke is an ACP failure too.
#[test]
fn an_adapter_that_ends_at_once_is_an_acp_error() {
    let s = session(Setup::new("gone:1"), |_| {});
    let o = &s.outcome;
    assert!(
        o.error
            .as_deref()
            .unwrap()
            .contains("before its first message"),
        "{o:?}"
    );
    assert_eq!(
        (o.started, o.exit, o.closed_by, o.messages_out),
        (false, Some(1), Some("adapter"), 0)
    );
}

/// An adapter that cannot start is an ACP failure.
#[test]
fn an_adapter_that_cannot_start_is_an_acp_error() {
    let dir = scratch("missing");
    let (rx, _tx) = std::io::pipe().unwrap();
    let mut emit = Emitter::into_buffer(Arc::new(Mutex::new(Vec::new())));
    let o = relay(
        &mut LocalAdapter {
            argv: vec![dir.join("no-such-adapter").display().to_string()],
        },
        Box::new(rx),
        &mut emit,
        &AtomicU32::new(0),
        &Config {
            stop_at: Instant::now() + Duration::from_secs(9),
            grace: Duration::from_secs(1),
            log: dir.join("acp.ndjson"),
            stderr: dir.join("acp-stderr.txt"),
        },
    );
    assert!(o.error.unwrap().contains("did not start"));
    assert!(!o.launched);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Criterion 8: Ctrl-C opens the grace window; a caller that cancels and closes in it ends the
/// session without a stop.
#[test]
fn ctrl_c_opens_the_window_and_the_caller_ends_the_session_in_it() {
    let s = session(Setup::new("echo"), |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.ctrl_c();
        c.wait_for(|e| e["kind"] == "stopping");
        c.send(r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}}"#);
        c.close();
    });
    record("relay-interrupt", &s);
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.closed_by, o.forced, o.error.clone()),
        (Some("interrupt"), Some("caller"), false, None)
    );
    let stopping = s.events.iter().find(|e| e["kind"] == "stopping").unwrap();
    assert_eq!(stopping["reason"], "interrupt");
    assert_eq!(stopping["grace_seconds"], 5);
    assert_eq!(
        s.record.last().unwrap(),
        r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}}"#
    );
    assert!(s.elapsed < Duration::from_secs(4), "{:?}", s.elapsed);
}

/// Criterion 8: a caller that does nothing in the window gets the stop when it ends.
#[test]
fn ctrl_c_with_a_silent_caller_stops_the_adapter_after_the_window() {
    let mut setup = Setup::new("echo");
    setup.grace = Duration::from_secs(1);
    let s = session(setup, |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.ctrl_c();
    });
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.closed_by, o.forced),
        (Some("interrupt"), Some("interrupt"), true)
    );
    assert!(s.elapsed >= Duration::from_secs(1), "{:?}", s.elapsed);
    let first_stop = s.kinds().iter().position(|k| *k == "stopping").unwrap();
    assert!(!s.kinds()[first_stop..].contains(&"acp_closed"));
}

/// Criterion 8: a second Ctrl-C skips the window.
#[test]
fn a_second_ctrl_c_skips_the_window() {
    let mut setup = Setup::new("echo");
    setup.grace = Duration::from_secs(60);
    let s = session(setup, |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.ctrl_c();
        c.wait_for(|e| e["kind"] == "stopping");
        c.ctrl_c();
    });
    let o = &s.outcome;
    assert_eq!((o.stopped, o.forced), (Some("interrupt"), true));
    assert!(s.elapsed < Duration::from_secs(20), "{:?}", s.elapsed);
}

/// In the timeout's window the first Ctrl-C skips it; the stop stays the timeout's.
#[test]
fn ctrl_c_skips_the_timeout_window() {
    let mut setup = Setup::new("echo");
    setup.stop_in = Duration::from_millis(300);
    setup.grace = Duration::from_secs(60);
    let s = session(setup, |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.wait_for(|e| e["kind"] == "stopping" && e["reason"] == "timeout");
        c.ctrl_c();
    });
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.closed_by, o.forced),
        (Some("timeout"), Some("timeout"), true)
    );
    assert_eq!(
        s.kinds().iter().filter(|k| **k == "stopping").count(),
        1,
        "{:?}",
        s.kinds()
    );
    assert!(s.elapsed < Duration::from_secs(20), "{:?}", s.elapsed);
}

/// Criterion 8: the timeout's `stopping`, then the caller ends the session in the window.
#[test]
fn the_timeout_opens_the_window_and_the_caller_ends_the_session_in_it() {
    let mut setup = Setup::new("echo");
    setup.stop_in = Duration::from_millis(500);
    let s = session(setup, |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.wait_for(|e| e["kind"] == "stopping" && e["reason"] == "timeout");
        c.close();
    });
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.closed_by, o.forced),
        (Some("timeout"), Some("caller"), false)
    );
}

/// Criterion 8: the timeout with a silent caller stops the adapter after the window.
#[test]
fn the_timeout_with_a_silent_caller_stops_the_adapter_after_the_window() {
    let mut setup = Setup::new("stubborn");
    setup.stop_in = Duration::from_millis(300);
    setup.grace = Duration::from_millis(700);
    let s = session(setup, |c| c.send(INITIALIZE));
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.closed_by, o.forced),
        (Some("timeout"), Some("timeout"), true)
    );
    assert!(s.elapsed >= Duration::from_secs(1), "{:?}", s.elapsed);
    assert!(s.elapsed < Duration::from_secs(10), "{:?}", s.elapsed);
}

/// A caller that closes stdin while the adapter stays gets the stop after the grace window.
#[test]
fn an_adapter_that_stays_after_the_caller_closed_is_stopped_after_the_grace() {
    let mut setup = Setup::new("stubborn");
    setup.grace = Duration::from_millis(500);
    let s = session(setup, |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.close();
    });
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.closed_by, o.forced, o.error.clone()),
        (None, Some("caller"), true, None)
    );
}

/// Criterion 8: a caller that stops reading stdout does not delay the timeout.
#[test]
fn a_caller_that_stops_reading_does_not_delay_the_timeout() {
    let mut setup = Setup::new("flood");
    setup.stop_in = Duration::from_millis(500);
    setup.grace = Duration::from_millis(500);
    setup.stuck = true;
    let s = session(setup, |_| {});
    let o = &s.outcome;
    assert_eq!((o.stopped, o.forced), (Some("timeout"), true));
    assert!(s.elapsed < Duration::from_secs(8), "{:?}", s.elapsed);
}

/// While a stop waits for the adapter to end, its stdout is read on: an adapter blocked on a full
/// pipe, behind a caller that stopped reading, can still end by itself.
#[test]
fn a_stop_reads_the_adapter_on_so_that_it_can_end() {
    let mut setup = Setup::new("burst");
    setup.stop_in = Duration::from_millis(500);
    setup.grace = Duration::ZERO;
    setup.stuck = true;
    setup.polite = true;
    let s = session(setup, |_| {});
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.forced, o.exit),
        (Some("timeout"), true, Some(0))
    );
    assert!(s.elapsed < POLITE, "{:?}", s.elapsed);
}

/// An adapter that stops reading does not delay the timeout either.
#[test]
fn an_adapter_that_stops_reading_does_not_delay_the_timeout() {
    let mut setup = Setup::new("deaf");
    setup.stop_in = Duration::from_millis(500);
    setup.grace = Duration::from_millis(500);
    let big = format!(
        r#"{{"jsonrpc":"2.0","method":"x","params":"{}"}}"#,
        "y".repeat(1 << 20)
    );
    let s = session(setup, move |c| {
        for _ in 0..200 {
            c.send(&big);
        }
    });
    let o = &s.outcome;
    assert_eq!((o.stopped, o.forced), (Some("timeout"), true));
    assert!(s.elapsed < Duration::from_secs(8), "{:?}", s.elapsed);
}

/// A stop that comes before the adapter's first message is the stop, not an ACP failure.
#[test]
fn a_timeout_before_the_first_message_is_a_timeout_not_an_acp_error() {
    let mut setup = Setup::new("deaf");
    setup.stop_in = Duration::from_millis(300);
    setup.grace = Duration::from_millis(300);
    let s = session(setup, |c| c.send(INITIALIZE));
    let o = &s.outcome;
    assert_eq!(
        (o.started, o.stopped, o.closed_by, o.forced, o.error.clone()),
        (false, Some("timeout"), Some("timeout"), true, None)
    );
}

/// A caller that closed stdin before the timeout ended the session: no `stopping`, no timeout.
#[test]
fn the_timeout_does_not_stop_a_session_the_caller_already_ended() {
    let mut setup = Setup::new("stubborn");
    setup.stop_in = Duration::from_millis(800);
    setup.grace = Duration::from_millis(700);
    let s = session(setup, |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.close();
    });
    let o = &s.outcome;
    assert_eq!(
        (o.stopped, o.closed_by, o.forced),
        (None, Some("caller"), true)
    );
    assert!(!s.kinds().contains(&"stopping"), "{:?}", s.kinds());
    assert!(s.elapsed < Duration::from_secs(10), "{:?}", s.elapsed);
}

/// With `stop_grace_seconds: 0` an adapter that ends at the caller's EOF still ends by itself.
#[test]
fn a_grace_of_0_still_lets_the_adapter_end_after_the_caller_closed() {
    let mut setup = Setup::new("echo");
    setup.grace = Duration::ZERO;
    let s = session(setup, |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.close();
    });
    let o = &s.outcome;
    assert_eq!(
        (o.exit, o.closed_by, o.forced, o.error.clone()),
        (Some(0), Some("caller"), false, None)
    );
}

/// Junk from the adapter gives [`WARN_LINES`] warnings and one count, so that a caller that does
/// not read stderr cannot block the loop on it, and `acp.ndjson` keeps [`RAW_LOG_LIMIT`] of it.
#[test]
fn junk_from_the_adapter_gives_a_few_warnings_and_a_count() {
    let s = session(Setup::new("junk"), |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.close();
    });
    let each = s.warnings("adapter: a line was not forwarded");
    assert_eq!(each.len() as u64, WARN_LINES, "{each:?}");
    let more = s.warnings("adapter: 5990 more lines were not forwarded");
    assert_eq!(more.len(), 1, "{:?}", s.warnings(""));
    let cut = s.warnings("adapter: acp.ndjson keeps 4 MiB");
    assert_eq!(cut.len(), 1, "{:?}", s.warnings(""));
    let raw = s.log.iter().filter(|m| m.get("raw").is_some()).count();
    assert!(raw > 0 && raw < 6000, "{raw}");
    assert!(
        s.log_text.len() <= RAW_LOG_LIMIT + 4096,
        "{}",
        s.log_text.len()
    );
    assert_eq!(s.replies().len(), 1, "the session still works");
    assert_eq!(s.outcome.closed_by, Some("caller"));
}

/// `acp-stderr.txt` keeps [`ADAPTER_STDERR_LIMIT`] and says how much it left out.
#[test]
fn the_adapters_stderr_is_cut_at_its_limit() {
    let s = session(Setup::new("noisy"), |c| {
        c.send(INITIALIZE);
        c.reply(0);
        c.close();
    });
    let limit = ADAPTER_STDERR_LIMIT as usize;
    assert!(
        s.stderr_text.len() > limit && s.stderr_text.len() < limit + 200,
        "{}",
        s.stderr_text.len()
    );
    assert!(
        s.stderr_text
            .ends_with("of the adapter's stderr; 2097152 more bytes are not in it]\n"),
        "{}",
        &s.stderr_text[limit..]
    );
    assert_eq!(s.replies().len(), 1, "the session still works");
}

/// Lines the adapter sent before it ended, which stdout did not take in time, are counted in a
/// `warn`, never lost without a word.
#[test]
fn lines_left_when_the_adapter_ended_are_counted() {
    let mut setup = Setup::new("parting");
    setup.stall = Some(Duration::from_secs(5));
    let s = session(setup, |_| {});
    let forwarded = s.replies().len() as u64;
    let left: u64 = s
        .warnings("adapter: ")
        .iter()
        .filter_map(|w| {
            w.strip_suffix(
                " lines were not forwarded: stdout took no more before the session ended",
            )
        })
        .map(|n| n.trim_start_matches("adapter: ").parse::<u64>().unwrap())
        .sum();
    assert_eq!(forwarded + left, 11, "{:?}", s.warnings(""));
    assert!(left > 0, "the caller's stall left lines over");
    assert_eq!(s.outcome.closed_by, Some("adapter"));
}
