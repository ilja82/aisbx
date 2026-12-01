//! The pipe of an agent step: the caller's ACP client on aisbx's stdio, the harness's ACP adapter
//! on the other end (docs/step-protocol.md, *The pipe*). aisbx speaks no ACP. It frames, checks and
//! forwards whole JSON-RPC lines, logs them, and decides only what is its own: when the session
//! ends, the grace window of a stop, and the stop itself.
//!
//! Nothing here may block a stop. Each direction has a reader thread behind a bounded queue, the
//! adapter's stdin has a writer thread behind a bounded queue, and stdout has the [`Emitter`]'s
//! writer thread. The loop in [`relay`] only moves lines between queues, and stops pulling from a
//! side whose other end is full. A caller or an adapter that stops reading therefore slows the
//! other side down, but never the timeout, Ctrl-C or the grace window.
//!
//! [`Adapter`] is the seam: `aisbx step` starts `aisbx-acp` with `sbx exec -i`, the tests start a
//! fake adapter as a local child.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::time::{Duration, Instant};

use crate::step::{now_rfc3339, Emitter};

/// The longest line the adapter may send. A longer one means the framing is lost: the work ends
/// with `error_kind: "acp"`.
pub const ADAPTER_LINE_LIMIT: usize = 64 << 20;
/// The longest line the caller may send. A longer one is refused with a `warn`.
pub const CALLER_LINE_LIMIT: usize = 16 << 20;
/// Lines a reader thread may read ahead of the loop.
const LINES_AHEAD: usize = 16;
/// Lines that may wait for the adapter's stdin.
const TO_ADAPTER: usize = 16;
/// Bytes of events that may wait for stdout before the loop stops pulling from the adapter.
pub const STDOUT_AHEAD: usize = 4 << 20;
/// How long the loop sleeps when nothing moved.
const TICK: Duration = Duration::from_millis(5);
/// How long the adapter's stdout may still deliver once the exec has ended, or after a stop.
const DRAIN: Duration = Duration::from_secs(2);
/// Lines of each side that give a `warn` each when they are not forwarded; the rest are counted
/// in one `warn` at the end.
pub const WARN_LINES: u64 = 10;
/// Bytes of the adapter's lines that were not forwarded that `acp.ndjson` keeps.
pub const RAW_LOG_LIMIT: usize = 4 << 20;
/// Bytes of the adapter's stderr that `acp-stderr.txt` keeps.
pub const ADAPTER_STDERR_LIMIT: u64 = 4 << 20;

/// The adapter of one agent step, as [`relay`] uses it.
pub trait Adapter {
    /// Start it, with stdin, stdout and stderr piped.
    fn spawn(&mut self) -> std::io::Result<Child>;
    /// Stop it once the session did not end by itself: in a sandbox, TERM to the process tree,
    /// then KILL, then `sbx stop`. Returns how it ended.
    fn stop(&mut self, child: &mut Child) -> Option<ExitStatus>;
}

/// A local program as the adapter, stopped with a kill: the fake adapter of the tests.
pub struct LocalAdapter {
    pub argv: Vec<String>,
}

impl Adapter for LocalAdapter {
    fn spawn(&mut self) -> std::io::Result<Child> {
        let (program, args) = self.argv.split_first().expect("an argv names its program");
        own_group(&mut crate::proc::command(program))
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
    }

    fn stop(&mut self, child: &mut Child) -> Option<ExitStatus> {
        let _ = child.kill();
        child.wait().ok()
    }
}

/// Start `command` in a process group of its own, so that a Ctrl-C to the caller's process group
/// does not reach it: the `sbx exec` client would end, and the pipe with it, before the grace
/// window opens. On Windows the group is `CREATE_NEW_PROCESS_GROUP`, next to `CREATE_NO_WINDOW`.
pub fn own_group(command: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
    }
    #[cfg(not(any(unix, windows)))]
    {
        command
    }
}

/// When the session's stops come, and where its files go.
pub struct Config {
    /// When the timeout's `stopping` comes: the end of the work's budget less the grace window.
    pub stop_at: Instant,
    /// The grace window of a stop (`work.agent.stop_grace_seconds`), and how long the exec may
    /// take to end once the caller closed stdin: at least [`DRAIN`], never past `stop_at + grace`.
    pub grace: Duration,
    /// `acp.ndjson`: every wire message, both ways.
    pub log: PathBuf,
    /// `acp-stderr.txt`: the adapter's stderr.
    pub stderr: PathBuf,
}

/// What became of the session.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The adapter was started (its exec ran), whatever came of it.
    pub launched: bool,
    /// The adapter sent at least one valid message: the evidence of `work.started`.
    pub started: bool,
    /// The adapter's exit code.
    pub exit: Option<i32>,
    /// What stopped the session, if aisbx did: `interrupt` or `timeout`.
    pub stopped: Option<&'static str>,
    /// Who ended the session: `caller`, `adapter`, `timeout` or `interrupt`; `None` when the
    /// adapter never started or lost the framing.
    pub closed_by: Option<&'static str>,
    /// Messages and bytes from the adapter (`in`) and to it (`out`).
    pub messages_in: u64,
    pub messages_out: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// Why the session failed as a sandbox failure: the adapter did not start, ended before its
    /// first message (by itself, or after the caller had sent one), or lost the framing.
    /// `error_kind: "acp"`.
    pub error: Option<String>,
    /// [`Adapter::stop`] ran: the session did not end by itself.
    pub forced: bool,
}

/// One line a reader thread read.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// Valid UTF-8, without its line end.
    Text(String),
    /// Longer than the limit; the rest of it up to the next line end is skipped.
    TooLong,
    /// Not UTF-8: the bytes.
    NotUtf8(Vec<u8>),
}

/// Read `reader` line by line on a thread into a bounded queue, each line at most `limit` bytes.
/// A longer line is sent as [`Line::TooLong`] as soon as it passes the limit, and skipped to its
/// end; a line that is not UTF-8 is sent as its bytes, never decoded lossily. Blank lines are
/// skipped. The queue closes at the end of the input or on a read error.
pub fn capped_lines<R: Read + Send + 'static>(reader: R, limit: usize) -> Receiver<Line> {
    let (tx, rx) = mpsc::sync_channel(LINES_AHEAD);
    std::thread::spawn(move || read_lines(reader, limit, &tx));
    rx
}

fn read_lines<R: Read>(reader: R, limit: usize, tx: &SyncSender<Line>) {
    let mut reader = BufReader::with_capacity(64 << 10, reader);
    let mut line: Vec<u8> = Vec::new();
    let mut overlong = false;
    loop {
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if buf.is_empty() {
            break;
        }
        let newline = buf.iter().position(|&b| b == b'\n');
        let chunk = &buf[..newline.unwrap_or(buf.len())];
        if !overlong {
            if line.len() + chunk.len() > limit {
                overlong = true;
                line = Vec::new();
                if tx.send(Line::TooLong).is_err() {
                    return;
                }
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let used = newline.map_or(chunk.len(), |i| i + 1);
        reader.consume(used);
        if newline.is_some() {
            if !overlong && !send_line(tx, std::mem::take(&mut line)) {
                return;
            }
            line.clear();
            overlong = false;
        }
    }
    if !overlong {
        send_line(tx, line);
    }
}

/// Send one finished line; `false` once the receiver is gone.
fn send_line(tx: &SyncSender<Line>, mut bytes: Vec<u8>) -> bool {
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return true;
    }
    let line = match String::from_utf8(bytes) {
        Ok(text) => Line::Text(text),
        Err(e) => Line::NotUtf8(e.into_bytes()),
    };
    tx.send(line).is_ok()
}

/// Whether `text` is one JSON-RPC message as the pipe takes it: a JSON object with
/// `"jsonrpc": "2.0"`. Nothing else of it is read.
pub fn check_message(text: &str) -> Result<(), String> {
    let doc: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("not JSON ({e})"))?;
    let Some(obj) = doc.as_object() else {
        return Err("not a JSON object".into());
    };
    match obj.get("jsonrpc").and_then(|v| v.as_str()) {
        Some("2.0") => Ok(()),
        _ => Err("no \"jsonrpc\": \"2.0\"".into()),
    }
}

/// The caller's line on stdin: `{"kind": "acp", "msg": {…}}`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    kind: String,
    #[serde(borrow)]
    msg: &'a serde_json::value::RawValue,
}

/// The message in a caller's line, as its exact text, or why the line is not forwarded.
pub fn caller_message(line: &str) -> Result<&str, String> {
    let envelope: Envelope =
        serde_json::from_str(line).map_err(|e| format!("not an envelope ({e})"))?;
    if envelope.kind != "acp" {
        return Err(format!("kind {:?} is not \"acp\"", envelope.kind));
    }
    let msg = envelope.msg.get();
    check_message(msg).map_err(|e| format!("msg: {e}"))?;
    Ok(msg)
}

/// Standard base64 with padding, for an adapter line that is not UTF-8 (`raw_b64`).
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            match i <= chunk.len() {
                true => out.push(ABC[(n >> (18 - 6 * i)) as usize & 63] as char),
                false => out.push('='),
            }
        }
    }
    out
}

/// `acp.ndjson`, written as the messages pass, and the count of the lines that were not
/// forwarded.
#[derive(Default)]
struct WireLog {
    file: Option<File>,
    adapter_ignored: u64,
    caller_ignored: u64,
    raw_bytes: usize,
    raw_cut: u64,
}

impl WireLog {
    /// One message: `{"t", "dir", "msg"}`, the message as its exact text.
    fn message(&mut self, dir: &str, msg: &str) {
        let t = serde_json::Value::from(now_rfc3339());
        self.write(&format!(r#"{{"t":{t},"dir":"{dir}","msg":{msg}}}"#));
    }

    /// An adapter line that was not forwarded: `raw`, or `raw_b64` when it is not UTF-8.
    fn raw(&mut self, line: &Line) {
        let (key, value) = match line {
            Line::Text(text) => ("raw", serde_json::Value::from(text.as_str())),
            Line::NotUtf8(bytes) => ("raw_b64", base64(bytes).into()),
            Line::TooLong => return,
        };
        let doc = serde_json::json!({"t": now_rfc3339(), "dir": "in", key: value}).to_string();
        if self.raw_bytes + doc.len() > RAW_LOG_LIMIT {
            self.raw_cut += 1;
            return;
        }
        self.raw_bytes += doc.len();
        self.write(&doc);
    }

    /// The `warn`s for what [`WARN_LINES`] and [`RAW_LOG_LIMIT`] left out.
    fn summarize(&self, emit: &mut Emitter) {
        for (side, n) in [
            ("adapter", self.adapter_ignored),
            ("stdin", self.caller_ignored),
        ] {
            if n > WARN_LINES {
                emit.warn(
                    "work",
                    &format!(
                        "{side}: {} more lines were not forwarded, without a warning each",
                        n - WARN_LINES
                    ),
                );
            }
        }
        if self.raw_cut > 0 {
            emit.warn(
                "work",
                &format!(
                    "adapter: acp.ndjson keeps {} MiB of the lines that were not forwarded; {} more are not in it",
                    RAW_LOG_LIMIT >> 20,
                    self.raw_cut
                ),
            );
        }
    }

    fn write(&mut self, line: &str) {
        if let Some(file) = &mut self.file {
            let _ = file.write_all(line.as_bytes());
            let _ = file.write_all(b"\n");
        }
    }
}

/// The caller's side of the loop: its lines, the ones waiting for the adapter, and the adapter's
/// stdin queue until the session closes it.
struct ToAdapter {
    lines: Receiver<Line>,
    eof: bool,
    waiting: VecDeque<String>,
    queue: Option<SyncSender<String>>,
    /// When aisbx closed the adapter's stdin after the caller closed its own.
    closed_at: Option<Instant>,
}

impl ToAdapter {
    /// Move waiting lines into the adapter's queue; `true` if any moved.
    fn push(&mut self) -> bool {
        let mut moved = false;
        while let (Some(line), Some(queue)) = (self.waiting.pop_front(), &self.queue) {
            match queue.try_send(line) {
                Ok(()) => moved = true,
                Err(TrySendError::Full(line)) => {
                    self.waiting.push_front(line);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.waiting.clear();
                    break;
                }
            }
        }
        moved
    }
}

/// Run one session: start the adapter, move lines both ways until the caller or the adapter
/// ends it, or a stop does, and stop the adapter if it does not end by itself. `interrupts` counts
/// Ctrl-C: the first opens the grace window, the second skips it. In the timeout's grace window
/// the first Ctrl-C skips it.
pub fn relay(
    adapter: &mut dyn Adapter,
    caller: Box<dyn Read + Send>,
    emit: &mut Emitter,
    interrupts: &AtomicU32,
    config: &Config,
) -> Outcome {
    let mut out = Outcome::default();
    let mut log = WireLog {
        file: File::create(&config.log).ok(),
        ..WireLog::default()
    };
    let mut child = match adapter.spawn() {
        Ok(child) => child,
        Err(e) => {
            out.error = Some(format!("the ACP adapter did not start: {e}"));
            return out;
        }
    };
    out.launched = true;
    let mut from_adapter = capped_lines(child.stdout.take().expect("piped"), ADAPTER_LINE_LIMIT);
    let stderr = child.stderr.take().expect("piped");
    let stderr_path = config.stderr.clone();
    let (stderr_done, stderr_copied) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut stderr = stderr;
        let mut file = File::create(stderr_path).ok();
        if let Some(file) = &mut file {
            let _ = std::io::copy(&mut (&mut stderr).take(ADAPTER_STDERR_LIMIT), file);
        }
        let more = std::io::copy(&mut stderr, &mut std::io::sink()).unwrap_or(0);
        if let (Some(file), true) = (&mut file, more > 0) {
            let _ = writeln!(
                file,
                "\n[aisbx: this file keeps the first {} MiB of the adapter's stderr; {more} more bytes are not in it]",
                ADAPTER_STDERR_LIMIT >> 20
            );
        }
        let _ = stderr_done.send(());
    });
    let (queue, to_stdin) = mpsc::sync_channel::<String>(TO_ADAPTER);
    let stdin = child.stdin.take().expect("piped");
    std::thread::spawn(move || {
        let mut stdin = stdin;
        for line in to_stdin {
            let written = stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush());
            if written.is_err() {
                break;
            }
        }
    });
    let mut caller = ToAdapter {
        lines: capped_lines(caller, CALLER_LINE_LIMIT),
        eof: false,
        waiting: VecDeque::new(),
        queue: Some(queue),
        closed_at: None,
    };

    let mut adapter_eof = false;
    let mut exited: Option<(ExitStatus, Instant)> = None;
    let mut stopping: Option<(&'static str, Instant)> = None;
    let mut held = Held::default();
    let mut framing_lost = false;
    let deadline = config.stop_at + config.grace;
    let status = loop {
        let now = Instant::now();
        let mut moved = false;
        let presses = interrupts.load(Ordering::SeqCst);
        if stopping.is_none() && exited.is_none() {
            let reason = match (presses > 0, now >= config.stop_at) {
                (true, _) => Some("interrupt"),
                (false, true) if caller.closed_at.is_none() => Some("timeout"),
                (false, _) => None,
            };
            if let Some(reason) = reason {
                stopping = Some((reason, now + config.grace));
                out.stopped = Some(reason);
                emit.emit(
                    "stopping",
                    "work",
                    serde_json::json!({"reason": reason, "grace_seconds": config.grace.as_secs()}),
                );
            }
        }
        if let Some((reason, end)) = stopping {
            let skipped = presses >= if reason == "interrupt" { 2 } else { 1 };
            if exited.is_none() && (skipped || now >= end) {
                out.closed_by = Some(reason);
                break force(adapter, &mut child, &mut out, &mut from_adapter, &mut held);
            }
        }

        moved |= caller.push();
        if caller.waiting.is_empty() && !caller.eof {
            match caller.lines.try_recv() {
                Ok(line) => {
                    moved = true;
                    take_caller_line(line, emit, &mut log, &mut caller, &mut out);
                    caller.push();
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => caller.eof = true,
            }
        }
        if caller.eof && caller.waiting.is_empty() && caller.queue.is_some() {
            caller.queue = None;
            caller.closed_at = Some(now);
        }

        if !adapter_eof && emit.queued() < STDOUT_AHEAD {
            match from_adapter.try_recv() {
                Ok(Line::TooLong) => {
                    framing_lost = true;
                    out.error = Some(format!(
                        "the ACP adapter sent a line over {} MiB; the framing is lost",
                        ADAPTER_LINE_LIMIT >> 20
                    ));
                    break force(adapter, &mut child, &mut out, &mut from_adapter, &mut held);
                }
                Ok(line) => {
                    moved = true;
                    take_adapter_line(line, emit, &mut log, &mut out);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => adapter_eof = true,
            }
        }

        if exited.is_none() {
            if let Ok(Some(status)) = child.try_wait() {
                exited = Some((status, now));
            }
        }
        if let Some((status, at)) = exited {
            if adapter_eof || now >= at + DRAIN {
                break Some(status);
            }
        }
        if let Some(at) = caller.closed_at {
            if exited.is_none() && now >= (at + config.grace.max(DRAIN)).min(deadline) {
                out.closed_by = Some("caller");
                break force(adapter, &mut child, &mut out, &mut from_adapter, &mut held);
            }
        }
        if !moved {
            std::thread::sleep(TICK);
        }
    };
    if out.forced || out.error.is_some() {
        for line in std::mem::take(&mut held.lines) {
            match emit.queued() < STDOUT_AHEAD {
                true => take_adapter_line(line, emit, &mut log, &mut out),
                false => held.dropped += 1,
            }
        }
        drain(&from_adapter, emit, &mut log, &mut out);
    }
    let left = count_left(&from_adapter);
    if left > 0 {
        emit.warn(
            "work",
            &format!(
                "adapter: {left} lines were not forwarded: stdout took no more before the session ended"
            ),
        );
    }
    log.summarize(emit);
    let _ = stderr_copied.recv_timeout(DRAIN);
    if held.dropped > 0 {
        emit.warn(
            "work",
            &format!(
                "adapter: {} lines sent during the stop were not forwarded",
                held.dropped
            ),
        );
    }
    out.exit = status.and_then(|s| s.code());
    if out.closed_by.is_none() && !framing_lost {
        out.closed_by = Some(match caller.closed_at {
            Some(_) => "caller",
            None => {
                emit.emit("acp_closed", "work", serde_json::json!({"exit": out.exit}));
                "adapter"
            }
        });
    }
    let unanswered = out.messages_out > 0 || out.closed_by == Some("adapter");
    if out.error.is_none() && out.stopped.is_none() && !out.started && unanswered {
        out.error =
            Some("the ACP adapter ended before its first message; see acp-stderr.txt".to_string());
    }
    out
}

/// The adapter's lines read while [`force`] stopped it: kept up to [`STDOUT_AHEAD`] bytes, the
/// rest counted.
#[derive(Default)]
struct Held {
    lines: Vec<Line>,
    bytes: usize,
    dropped: u64,
}

impl Held {
    fn keep(&mut self, line: Line) {
        let len = match &line {
            Line::Text(text) => text.len(),
            Line::NotUtf8(bytes) => bytes.len(),
            Line::TooLong => 0,
        };
        match self.bytes + len <= STDOUT_AHEAD {
            true => {
                self.bytes += len;
                self.lines.push(line);
            }
            false => self.dropped += 1,
        }
    }
}

/// Stop the adapter: the session did not end by itself. Its stdout is read on meanwhile into
/// `held`, so that an exec blocked on a full pipe can end.
fn force(
    adapter: &mut dyn Adapter,
    child: &mut Child,
    out: &mut Outcome,
    from: &mut Receiver<Line>,
    held: &mut Held,
) -> Option<ExitStatus> {
    out.forced = true;
    let done = AtomicBool::new(false);
    let stopped = &done;
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                match from.recv_timeout(TICK * 10) {
                    Ok(line) => held.keep(line),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        let status = adapter.stop(child);
        done.store(true, Ordering::SeqCst);
        let _ = reader.join();
        status
    })
}

/// The adapter's lines that are left once the session is over, counted for [`DRAIN`] at most.
fn count_left(from: &Receiver<Line>) -> u64 {
    let end = Instant::now() + DRAIN;
    let mut left = 0;
    while Instant::now() < end {
        match from.recv_timeout(TICK * 10) {
            Ok(_) => left += 1,
            Err(_) => break,
        }
    }
    left
}

/// After a stop, what the adapter still sent, for [`DRAIN`] at most and only while stdout takes
/// it: a caller that does not read must not hold the step up.
fn drain(from: &Receiver<Line>, emit: &mut Emitter, log: &mut WireLog, out: &mut Outcome) {
    let end = Instant::now() + DRAIN;
    while Instant::now() < end && emit.queued() < STDOUT_AHEAD {
        match from.recv_timeout(TICK * 10) {
            Ok(Line::TooLong) => break,
            Ok(line) => take_adapter_line(line, emit, log, out),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn take_adapter_line(line: Line, emit: &mut Emitter, log: &mut WireLog, out: &mut Outcome) {
    let why = match &line {
        Line::Text(text) => match check_message(text) {
            Ok(()) => {
                let msg = text.trim();
                log.message("in", msg);
                emit.acp(msg);
                out.started = true;
                out.messages_in += 1;
                out.bytes_in += msg.len() as u64;
                return;
            }
            Err(why) => why,
        },
        Line::NotUtf8(_) => "not UTF-8".to_string(),
        Line::TooLong => return,
    };
    log.raw(&line);
    log.adapter_ignored += 1;
    if log.adapter_ignored <= WARN_LINES {
        emit.warn("work", &format!("adapter: a line was not forwarded: {why}"));
    }
}

fn take_caller_line(
    line: Line,
    emit: &mut Emitter,
    log: &mut WireLog,
    caller: &mut ToAdapter,
    out: &mut Outcome,
) {
    let why = match &line {
        Line::Text(text) => match caller_message(text) {
            Ok(msg) => {
                log.message("out", msg);
                out.messages_out += 1;
                out.bytes_out += msg.len() as u64;
                caller.waiting.push_back(msg.to_string());
                return;
            }
            Err(why) => why,
        },
        Line::NotUtf8(_) => "not UTF-8".to_string(),
        Line::TooLong => format!("a line over {} MiB", CALLER_LINE_LIMIT >> 20),
    };
    log.caller_ignored += 1;
    if log.caller_ignored <= WARN_LINES {
        emit.warn("work", &format!("stdin: a line was ignored: {why}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &[u8], limit: usize) -> Vec<Line> {
        capped_lines(std::io::Cursor::new(input.to_vec()), limit)
            .iter()
            .collect()
    }

    #[test]
    fn lines_are_capped_and_never_decoded_lossily() {
        let got = lines(b"one\r\n\n  \ntwo\nxxxxxxxxxx\nthree\n\xff\xfe\nend", 5);
        assert_eq!(
            got,
            [
                Line::Text("one".into()),
                Line::Text("two".into()),
                Line::TooLong,
                Line::Text("three".into()),
                Line::NotUtf8(vec![0xff, 0xfe]),
                Line::Text("end".into()),
            ]
        );
        // A line exactly at the limit passes; an overlong last line is reported once.
        assert_eq!(lines(b"12345", 5), [Line::Text("12345".into())]);
        assert_eq!(lines(b"123456", 5), [Line::TooLong]);
    }

    #[test]
    fn a_message_is_a_json_object_with_jsonrpc_2() {
        assert!(check_message(r#"{"jsonrpc":"2.0","id":1,"method":"x/new"}"#).is_ok());
        assert!(check_message("not json").unwrap_err().contains("not JSON"));
        assert!(check_message("[1]").unwrap_err().contains("object"));
        assert!(check_message(r#"{"id":1}"#)
            .unwrap_err()
            .contains("jsonrpc"));
        assert!(check_message(r#"{"jsonrpc":"1.0"}"#)
            .unwrap_err()
            .contains("jsonrpc"));
    }

    #[test]
    fn the_caller_envelope_gives_the_message_as_its_exact_text() {
        let line = r#"{"kind": "acp", "msg": {"jsonrpc":"2.0", "id": 1.50, "b": 1, "a": 2}}"#;
        assert_eq!(
            caller_message(line).unwrap(),
            r#"{"jsonrpc":"2.0", "id": 1.50, "b": 1, "a": 2}"#
        );
        for bad in [
            r#"{"kind": "cancel"}"#,
            r#"{"kind": "acp", "msg": {"id": 1}}"#,
            r#"{"kind": "acp", "msg": [1]}"#,
            r#"{"kind": "other", "msg": {"jsonrpc": "2.0"}}"#,
            r#"{"kind": "acp", "msg": {"jsonrpc": "2.0"}, "extra": 1}"#,
            "garbage",
        ] {
            assert!(caller_message(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn base64_pads_like_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(&[0xff, 0xfe, 0x00, 0x80]), "//4AgA==");
    }
}
