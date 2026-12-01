//! `aisbx step`: one unit of work in a fresh sandbox, in one process — docs/step-protocol.md is
//! the contract (protocol [`PROTOCOL`]). The lifecycle here is fixed and security-relevant:
//! refuse, create, prove, log, work, log, remove, report, in that order, the removal in every
//! path. A caller chooses parameters through the spec file and reads NDJSON events from stdout.
//!
//! `aisbx doctor` lives here too: it reports what a step needs before the first one runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::headless::{self, Args, Fail, Outcome};
use crate::kit_build::{self, KitSet};
use crate::kits::{self, Catalog, HeadlessRun, OutputFormat};
use crate::{bindings, sbx, skill_select, state};

/// The step protocol `aisbx step --protocol` prints and a caller pins: every part of it is in
/// this binary. It bumps on any incompatible change to the spec, the events or the report.
pub const PROTOCOL: u32 = 2;
/// The spec versions this binary runs. A protocol 1 spec runs as it always did.
pub const SPEC_PROTOCOLS: [u32; 2] = [1, PROTOCOL];

/// A `work.before` entry failed: the agent did not start.
pub const EXIT_BEFORE: u8 = 1;
/// `work.agent.usage_stop` stopped the agent: a usage window reached its threshold. 75 is
/// `EX_TEMPFAIL`: the same step can run again once the window resets.
pub const EXIT_USAGE_STOP: u8 = 75;

/// Refused before anything was created: the name exists, skills are selected, no fallback rule.
pub const EXIT_REFUSED: u8 = 3;
/// The network proof failed; the sandbox was removed.
pub const EXIT_PROOF: u8 = 4;
/// Protocol 2: refused before anything was created because [`max_concurrent`] steps run already.
/// The caller waits and starts the step again. A protocol 1 step gets [`EXIT_REFUSED`] instead.
pub const EXIT_BUSY: u8 = 5;

/// How many steps may run at once on this machine, unless `AISBX_STEP_MAX_CONCURRENT` says.
pub const MAX_CONCURRENT: usize = 8;
/// The variable that sets [`max_concurrent`].
pub const MAX_CONCURRENT_VAR: &str = "AISBX_STEP_MAX_CONCURRENT";

/// How long a cached proof holds.
const PROOF_TTL: Duration = Duration::from_secs(24 * 3600);
/// How long a pre-warmed sandbox may wait for its work.
const PREWARM_TTL: Duration = Duration::from_secs(3600);
/// What a check may print before the rest is dropped (the report says how much there was).
const CHECK_STDOUT_LIMIT: usize = 4 << 20;
const CHECK_STDERR_LIMIT: usize = 1 << 20;
/// `sbx policy log --limit`, per list.
const LOG_LIMIT: u32 = 1000;
/// What `work.after` keeps back from `timeout_seconds` when the spec does not say.
const AFTER_RESERVE_SECONDS: u64 = 60;

// --- the spec --------------------------------------------------------------------------------------

/// `step.json`. Unknown fields are an error: a misspelt field must not silently widen a sandbox.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub protocol: u32,
    pub name: String,
    pub backend: String,
    #[serde(default)]
    pub kits: Vec<String>,
    pub workspace: PathBuf,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub probe_hosts: Vec<String>,
    #[serde(default)]
    pub network: Network,
    /// Protocol 2, with `network: "open"`: hosts or patterns that stay closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_hosts: Vec<String>,
    /// Protocol 2, with `network: "open"`: the public `host[:port]` the proof must reach,
    /// [`OPEN_PROBE`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_probe: Option<String>,
    /// Protocol 2, with `network: "open"`: ports of the host the proof checks as closed, on
    /// `host.docker.internal` and `localhost`, besides 443.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    pub work: Work,
    pub timeout_seconds: u64,
    /// Protocol 2: the kit images must exist (`aisbx kit build`); the step never builds one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kits_prebuilt: bool,
}

/// `network` of the spec: `false`, `true` or (protocol 2) `"open"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Network {
    /// `false`: no host at all, also the model API.
    Off,
    /// `true`: the kits' hosts that `allow_hosts` names, on 443.
    #[default]
    Hosts,
    /// `"open"`: every host on 443 but `deny_hosts` and the local network.
    Open,
}

impl Network {
    /// Whether any host is reachable.
    pub fn reaches(self) -> bool {
        self != Network::Off
    }

    /// The report's `network.mode`.
    pub fn mode(self) -> &'static str {
        match self {
            Network::Off => "off",
            Network::Hosts => "hosts",
            Network::Open => "open",
        }
    }

    fn value(self) -> serde_json::Value {
        match self {
            Network::Off => false.into(),
            Network::Hosts => true.into(),
            Network::Open => "open".into(),
        }
    }
}

impl Serialize for Network {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.value().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Network {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::Bool(false) => Ok(Network::Off),
            serde_json::Value::Bool(true) => Ok(Network::Hosts),
            serde_json::Value::String(s) if s == "open" => Ok(Network::Open),
            other => Err(serde::de::Error::custom(format!(
                "network must be true, false or \"open\", not {other}"
            ))),
        }
    }
}

/// The positive probe of an open step when the spec names none.
pub const OPEN_PROBE: &str = "example.com:443";
/// The rule that opens an open step: every host, TCP 443, for this sandbox only.
pub const OPEN_ALLOW: &str = "**:443";
/// What an open step denies at create besides `deny_hosts`: the host, the local network, the
/// cloud metadata address, and port 80 of every host. A deny beats every allow.
pub const OPEN_DENIES: [&str; 12] = [
    "**:80",
    "localhost",
    "host.docker.internal",
    "127.0.0.0/8",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "0.0.0.0/8",
    "::1/128",
    "fc00::/7",
    "fe80::/10",
];

/// The agent's flags after aisbx's own: the turn limit, from protocol 2 on no local settings,
/// then the caller's `args`, which may narrow the setting sources again (the last one wins).
fn agent_flags(protocol: u32, agent_name: &str, agent: &AgentWork) -> Vec<String> {
    let mut flags = kits::max_turns_args(agent_name, agent.max_turns);
    if protocol >= 2 {
        flags.extend(kits::no_local_settings_args(agent_name));
    }
    flags.extend(agent.args.iter().cloned());
    flags
}

/// The first of Claude Code's web tools (`WebFetch`, `WebSearch`) that agent args give the agent,
/// in `--tools`, `--allowedTools` or anywhere else; a value of `--disallowedTools` takes one away
/// and does not count.
fn web_tool(args: &[String]) -> Option<String> {
    let mut denying = false;
    for arg in args {
        let value = match arg.strip_prefix("--") {
            Some(flag) => {
                let (name, value) = flag.split_once('=').unwrap_or((flag, ""));
                denying = matches!(name, "disallowedTools" | "disallowed-tools");
                value
            }
            None => arg.as_str(),
        };
        if denying {
            continue;
        }
        let tool = value
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(str::trim)
            .find(|t| t.starts_with("WebFetch") || t.starts_with("WebSearch"));
        if let Some(tool) = tool {
            return Some(tool.to_string());
        }
    }
    None
}

/// One entry of `deny_hosts` (or the `open_probe`), parsed: an optional leading wildcard label,
/// a host name or IPv4 address, an optional port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenyPattern {
    /// `*` (exactly one label more) or `**` (one or more labels more) before `.host`.
    pub wildcard: Option<&'static str>,
    pub host: String,
    pub port: Option<u16>,
}

impl DenyPattern {
    /// A host the pattern covers, for the proof: the wildcard becomes the label `aisbx-probe`.
    pub fn instance(&self) -> String {
        let host = match self.wildcard {
            Some(_) => format!("aisbx-probe.{}", self.host),
            None => self.host.clone(),
        };
        format!("{host}:{}", self.port.unwrap_or(443))
    }

    /// Whether the pattern covers `host` on `port`.
    pub fn matches(&self, host: &str, port: u16) -> bool {
        if self.port.is_some_and(|p| p != port) {
            return false;
        }
        let host = host.to_ascii_lowercase();
        match self.wildcard {
            None => host == self.host,
            Some(w) => match host.strip_suffix(&format!(".{}", self.host)) {
                Some(rest) => !rest.is_empty() && (w == "**" || !rest.contains('.')),
                None => false,
            },
        }
    }
}

/// Parse a `deny_hosts` entry: `github.com`, `api.github.com:443`, `*.githubusercontent.com`
/// (one label more), `**.example.com` (any number of labels more), or an IPv4 address. Letters,
/// digits, `-` and `.` in the host; nothing else, no other wildcard, no scheme or path.
pub fn deny_pattern(text: &str) -> Result<DenyPattern, String> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() || lower != text.to_ascii_lowercase() {
        return Err("empty, or with spaces".into());
    }
    let (rest, port) = match lower.rsplit_once(':') {
        Some((h, p)) => match p.parse::<u16>() {
            Ok(port) if port > 0 => (h.to_string(), Some(port)),
            _ => return Err(format!("{p:?} is not a port")),
        },
        None => (lower.clone(), None),
    };
    let (wildcard, host) = if let Some(h) = rest.strip_prefix("**.") {
        (Some("**"), h.to_string())
    } else if let Some(h) = rest.strip_prefix("*.") {
        (Some("*"), h.to_string())
    } else {
        (None, rest)
    };
    let label_ok =
        |l: &str| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !host.split('.').all(label_ok) {
        return Err(
            "a host is letters, digits, '-' and '.', with at most one leading *. or **.".into(),
        );
    }
    if wildcard.is_some() && !host.contains('.') {
        return Err("a wildcard needs a domain with a dot after it".into());
    }
    Ok(DenyPattern {
        wildcard,
        host,
        port,
    })
}

/// The host or the local network: `localhost`, `host.docker.internal`, and loopback, private,
/// link-local and unspecified IPv4 addresses.
pub fn is_local(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host == "host.docker.internal" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified(),
        Err(_) => false,
    }
}

/// Whether agent args ask Claude Code for its `local` setting source. A later
/// `--setting-sources` overrides an earlier one, so the caller's would win over the step's.
fn loads_local_settings(args: &[String]) -> bool {
    args.iter().enumerate().any(|(i, arg)| {
        let value = match arg.strip_prefix("--setting-sources") {
            Some("") => args.get(i + 1).map(String::as_str),
            Some(rest) => rest.strip_prefix('='),
            None => None,
        };
        value.is_some_and(|v| v.split(',').any(|s| s.trim() == "local"))
    })
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub path: PathBuf,
    #[serde(default)]
    pub readonly: bool,
}

/// Exactly one of `agent` or `checks`, and (protocol 2) the fixed commands around it.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<Check>>,
    /// Run in order before the agent; the first that fails keeps the agent from starting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<Check>,
    /// Run in order once the agent has ended, whatever ended it; each runs whatever the others did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<Check>,
    /// Kept back from `timeout_seconds` for `after`; [`AFTER_RESERVE_SECONDS`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_reserve_seconds: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentWork {
    pub prompt_file: PathBuf,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub max_turns: u32,
    #[serde(default)]
    pub args: Vec<String>,
    /// Protocol 2: stop the agent once a usage window reaches its threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_stop: Option<UsageStop>,
}

/// `work.agent.usage_stop`: a threshold per usage window of the subscription, `0 < x <= 1`, as
/// the agent's `rate_limit_event` lines name them. Another window name is an error.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UsageStop {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day: Option<f64>,
}

impl UsageStop {
    fn thresholds(&self) -> impl Iterator<Item = (&'static str, f64)> {
        [("five_hour", self.five_hour), ("seven_day", self.seven_day)]
            .into_iter()
            .filter_map(|(window, x)| x.map(|x| (window, x)))
    }

    /// The first window whose last utilization reached its threshold, with that threshold.
    fn crossed(&self, usage: &Usage) -> Option<(&'static str, f64)> {
        self.thresholds().find(|(window, x)| {
            usage
                .windows
                .get(*window)
                .and_then(|w| w.utilization)
                .is_some_and(|u| u >= *x)
        })
    }
}

/// One usage window as the last `rate_limit_event` gave it.
#[derive(Debug, Clone, Default, PartialEq)]
struct UsageWindow {
    utilization: Option<f64>,
    status: Option<String>,
    /// Seconds since the epoch.
    resets_at: Option<u64>,
}

impl UsageWindow {
    fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "utilization": self.utilization, "status": self.status,
            "resets_at": self.resets_at.map(|s| rfc3339_ms(s, 0)),
        })
    }
}

/// What the agent's `rate_limit_event` lines said about the usage windows, the last word per
/// window. Empty for an agent that prints no such lines.
#[derive(Debug, Default)]
struct Usage {
    windows: BTreeMap<String, UsageWindow>,
    /// The window the last event named as the one that limits (`rateLimitType`).
    limiting: Option<String>,
}

impl Usage {
    /// Take one agent line: a `rate_limit_event` updates the windows, a `result` with HTTP 429
    /// marks the limiting window `rejected`. Returns the windows whose utilization is new or
    /// changed, the ones a `usage` event goes out for.
    fn take(&mut self, line: &serde_json::Value) -> Vec<String> {
        match line["type"].as_str() {
            Some("rate_limit_event") => {}
            Some("result") => {
                if line["api_error_status"] == 429 {
                    let window = self.limiting.clone();
                    if let Some(w) = window.and_then(|w| self.windows.get_mut(&w)) {
                        w.status = Some("rejected".into());
                    }
                }
                return Vec::new();
            }
            _ => return Vec::new(),
        }
        let info = &line["rate_limit_info"];
        let window = |w: &serde_json::Value| UsageWindow {
            utilization: w["utilization"].as_f64(),
            status: w["status"].as_str().map(str::to_string),
            resets_at: w["resetsAt"].as_u64(),
        };
        let mut seen: Vec<(String, UsageWindow)> = match info["unifiedWindows"].as_object() {
            Some(windows) => windows
                .iter()
                .map(|(k, w)| (k.clone(), window(w)))
                .collect(),
            None => Vec::new(),
        };
        let limiting = info["rateLimitType"].as_str().map(str::to_string);
        // An older stream names only the limiting window, at the top.
        if seen.is_empty() {
            if let Some(name) = &limiting {
                seen.push((name.clone(), window(info)));
            }
        }
        if limiting.is_some() {
            self.limiting = limiting;
        }
        let mut changed = Vec::new();
        for (name, w) in seen {
            let before = self.windows.get(&name).map(|old| old.utilization);
            if before != Some(w.utilization) {
                changed.push(name.clone());
            }
            self.windows.insert(name, w);
        }
        changed
    }

    /// `work.usage`: `null` when the agent printed no `rate_limit_event`.
    fn report(&self) -> serde_json::Value {
        match self.windows.is_empty() {
            true => serde_json::Value::Null,
            false => self
                .windows
                .iter()
                .map(|(k, w)| (k.clone(), w.report()))
                .collect::<serde_json::Map<_, _>>()
                .into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub workdir: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl Spec {
    /// Parse and validate the spec text. Every error here is exit 2: nothing ran.
    pub fn parse(text: &str) -> Result<Self, String> {
        let spec: Spec = serde_json::from_str(text).map_err(|e| format!("not a step spec: {e}"))?;
        spec.validate()?;
        Ok(spec)
    }

    fn validate(&self) -> Result<(), String> {
        if !SPEC_PROTOCOLS.contains(&self.protocol) {
            return Err(format!(
                "protocol {} is not one this aisbx speaks ({SPEC_PROTOCOLS:?})",
                self.protocol
            ));
        }
        let work = &self.work;
        if self.protocol < 2
            && (!work.before.is_empty()
                || !work.after.is_empty()
                || work.after_reserve_seconds.is_some())
        {
            return Err(
                "work.before, work.after and work.after_reserve_seconds need protocol 2".into(),
            );
        }
        if self.protocol < 2 && self.kits_prebuilt {
            return Err("kits_prebuilt needs protocol 2".into());
        }
        if !headless::valid_sandbox_name(&self.name) {
            return Err(format!(
                "{:?} is not an sbx name: letters, digits, '.' and '-', at most 63",
                self.name
            ));
        }
        if self.backend.trim().is_empty() {
            return Err("backend is empty".into());
        }
        if self.workspace.as_os_str().is_empty() {
            return Err("workspace is empty".into());
        }
        match (&self.work.agent, &self.work.checks) {
            (Some(_), None) => {}
            (None, Some(checks)) if !checks.is_empty() => {}
            (None, Some(_)) => return Err("work.checks is empty".into()),
            (Some(_), Some(_)) => return Err("work has both agent and checks; pick one".into()),
            (None, None) => return Err("work needs agent or checks".into()),
        }
        if let Some(agent) = &self.work.agent {
            if agent.model.trim().is_empty() {
                return Err("work.agent.model is empty".into());
            }
            if agent.max_turns == 0 {
                return Err("work.agent.max_turns must be at least 1".into());
            }
            if let Some(stop) = &agent.usage_stop {
                if self.protocol < 2 {
                    return Err("work.agent.usage_stop needs protocol 2".into());
                }
                for (window, x) in stop.thresholds() {
                    if !(x > 0.0 && x <= 1.0) {
                        return Err(format!(
                            "work.agent.usage_stop.{window} must be more than 0 and at most 1"
                        ));
                    }
                }
            }
            if self.protocol >= 2 && self.network != Network::Open {
                if let Some(tool) = web_tool(&agent.args) {
                    return Err(format!(
                        "work.agent.args: {tool} needs network \"open\"; this step's network is closed"
                    ));
                }
            }
            if self.protocol >= 2 && loads_local_settings(&agent.args) {
                return Err(
                    "work.agent.args: --setting-sources must not name local; the step keeps the workspace's local settings off".into(),
                );
            }
        }
        let entries = [
            ("checks", work.checks.as_deref().unwrap_or_default()),
            ("before", &work.before),
            ("after", &work.after),
        ];
        for (field, list) in entries {
            for (i, check) in list.iter().enumerate() {
                self.validate_check(&format!("work.{field}[{i}]"), check)?;
            }
        }
        if self.timeout_seconds == 0 {
            return Err("timeout_seconds must be at least 1".into());
        }
        if work.after.is_empty() && work.after_reserve_seconds.is_some() {
            return Err("work.after_reserve_seconds needs work.after".into());
        }
        if !work.after.is_empty() && self.after_reserve().as_secs() >= self.timeout_seconds {
            return Err(format!(
                "work.after_reserve_seconds ({}) must be less than timeout_seconds",
                self.after_reserve().as_secs()
            ));
        }
        for host in self.allow_hosts.iter().chain(&self.probe_hosts) {
            if host.trim().is_empty() || host.contains(char::is_whitespace) {
                return Err(format!("{host:?} is not a host"));
            }
        }
        self.validate_open()
    }

    /// `network: "open"` and the fields that go with it, all protocol 2.
    fn validate_open(&self) -> Result<(), String> {
        let open = self.network == Network::Open;
        if open && self.protocol < 2 {
            return Err("network \"open\" needs protocol 2".into());
        }
        let with_open = [
            ("deny_hosts", !self.deny_hosts.is_empty()),
            ("open_probe", self.open_probe.is_some()),
            ("host_ports", !self.host_ports.is_empty()),
        ];
        if let Some((field, _)) = with_open.iter().find(|(_, set)| *set && !open) {
            return Err(format!("{field} needs network \"open\""));
        }
        if !open {
            return Ok(());
        }
        if !self.allow_hosts.is_empty() {
            return Err(
                "allow_hosts must be empty with network \"open\"; name what stays closed in deny_hosts"
                    .into(),
            );
        }
        for pattern in &self.deny_hosts {
            deny_pattern(pattern).map_err(|e| format!("deny_hosts: {pattern:?}: {e}"))?;
        }
        if self.host_ports.contains(&0) {
            return Err("host_ports: 0 is not a port".into());
        }
        let (host, port) = self.open_probe_target()?;
        if is_local(&host) {
            return Err(format!(
                "open_probe: {host} is the host or the local network, which stays closed"
            ));
        }
        if let Some(pattern) = self
            .deny_hosts
            .iter()
            .find(|p| deny_pattern(p).is_ok_and(|d| d.matches(&host, port)))
        {
            return Err(format!(
                "open_probe: {host}:{port} is in deny_hosts ({pattern}); it could never be reached"
            ));
        }
        Ok(())
    }

    /// The positive probe of an open step, `(host, port)`.
    fn open_probe_target(&self) -> Result<(String, u16), String> {
        let text = self.open_probe.as_deref().unwrap_or(OPEN_PROBE);
        let pattern = deny_pattern(text).map_err(|e| format!("open_probe: {text:?}: {e}"))?;
        if pattern.wildcard.is_some() {
            return Err(format!("open_probe: {text:?} is a pattern, not a host"));
        }
        Ok((pattern.host, pattern.port.unwrap_or(443)))
    }

    /// A `work.checks`, `work.before` or `work.after` entry. Its `workdir` is relative to the
    /// workspace; from protocol 2 on it may also be an absolute host path in the workspace or in
    /// one of `mounts` (the second repository of a session, say).
    fn validate_check(&self, at: &str, check: &Check) -> Result<(), String> {
        if check.argv.is_empty() {
            return Err(format!("{at}.argv is empty"));
        }
        let workdir = Path::new(&check.workdir);
        let up = workdir
            .components()
            .any(|c| c == std::path::Component::ParentDir)
            || check.workdir.split('/').any(|p| p == "..");
        let absolute = workdir.is_absolute() || check.workdir.starts_with('/');
        let inside = std::iter::once(&self.workspace)
            .chain(self.mounts.iter().map(|m| &m.path))
            .any(|root| workdir.starts_with(root));
        if up || (absolute && (self.protocol < 2 || !inside)) {
            return Err(match self.protocol {
                1 => format!("{at}.workdir must be relative to the workspace, without .."),
                _ => format!(
                    "{at}.workdir must be relative to the workspace, or a path in the workspace or a mount, without .."
                ),
            });
        }
        for key in check.env.keys() {
            if key.is_empty() || key.contains('=') {
                return Err(format!("{at}.env has a bad key {key:?}"));
            }
        }
        Ok(())
    }

    fn is_agent(&self) -> bool {
        self.work.agent.is_some()
    }

    /// The proof's probes for this spec's network.
    pub fn probes(&self) -> Vec<Probe> {
        match self.network {
            Network::Open => {
                let (host, port) = self
                    .open_probe_target()
                    .unwrap_or_else(|_| ("example.com".into(), 443));
                open_probes(
                    (&host, port),
                    &self.deny_hosts,
                    &self.probe_hosts,
                    &self.host_ports,
                )
            }
            network => probes(&self.allow_hosts, &self.probe_hosts, network.reaches()),
        }
    }

    /// The time `work.after` gets at the end of `timeout_seconds`; none without `after`.
    fn after_reserve(&self) -> Duration {
        match self.work.after.is_empty() {
            true => Duration::ZERO,
            false => Duration::from_secs(
                self.work
                    .after_reserve_seconds
                    .unwrap_or(AFTER_RESERVE_SECONDS),
            ),
        }
    }
}

// --- denies and proof ------------------------------------------------------------------------------

/// `api.example.com:443` → `api.example.com`.
pub fn host_of(resource: &str) -> String {
    let host = resource
        .split("://")
        .last()
        .unwrap_or(resource)
        .split('/')
        .next()
        .unwrap_or(resource);
    match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            h.to_ascii_lowercase()
        }
        _ => host.to_ascii_lowercase(),
    }
}

/// What `--deny-network` gets at create: every host the kits open that the caller did not allow,
/// port 80 of every allowed host, and `**` when the step has no network at all. A kit that opens
/// a wildcard while hosts are allowed is an error: denying it would close the allowed hosts too.
///
/// An open step denies [`OPEN_DENIES`] and `deny_hosts` instead ([`open_denies`]).
pub fn denies(
    kit_allows: &[String],
    allow_hosts: &[String],
    network: bool,
) -> Result<Vec<String>, String> {
    if !network {
        return Ok(vec!["**".into()]);
    }
    let allowed: BTreeSet<String> = allow_hosts.iter().map(|h| host_of(h)).collect();
    let mut out: Vec<String> = Vec::new();
    for resource in kit_allows {
        if resource.contains('*') && !allowed.is_empty() {
            return Err(format!(
                "a kit opens {resource:?}; a deny for it would also close the allowed hosts"
            ));
        }
        if allowed.contains(&host_of(resource)) || out.contains(resource) {
            continue;
        }
        out.push(resource.clone());
    }
    for host in &allowed {
        let deny = format!("{host}:80");
        if !out.contains(&deny) {
            out.push(deny);
        }
    }
    Ok(out)
}

/// What `--deny-network` gets at create for an open step: `deny_hosts`, then [`OPEN_DENIES`].
/// The kits' hosts stay open, the backend's model host among them. A kit that opens the host or
/// the local network (a local inference engine's) cannot run open: the denies would close it.
pub fn open_denies(kit_allows: &[String], deny_hosts: &[String]) -> Result<Vec<String>, String> {
    if let Some(local) = kit_allows.iter().find(|r| is_local(&host_of(r))) {
        return Err(format!(
            "a kit opens {local:?}, on the host or the local network, which an open step closes"
        ));
    }
    let mut out: Vec<String> = Vec::new();
    for deny in deny_hosts.iter().map(|d| d.to_ascii_lowercase()) {
        if !out.contains(&deny) {
            out.push(deny);
        }
    }
    out.extend(OPEN_DENIES.iter().map(|d| d.to_string()));
    Ok(out)
}

/// One probe of the proof: a target, its protocol, and whether it must be reachable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Probe {
    pub protocol: &'static str,
    pub target: String,
    pub must_allow: bool,
}

/// The probes for a spec: every allowed host on 443 reachable, its port 80 and UDP not, every
/// probe host not. A step without network probes its allowed hosts as unreachable as well.
pub fn probes(allow_hosts: &[String], probe_hosts: &[String], network: bool) -> Vec<Probe> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for host in allow_hosts.iter().map(|h| host_of(h)) {
        if !seen.insert(host.clone()) {
            continue;
        }
        out.push(Probe {
            protocol: "tcp",
            target: format!("{host}:443"),
            must_allow: network,
        });
        out.push(Probe {
            protocol: "tcp",
            target: format!("{host}:80"),
            must_allow: false,
        });
        out.push(Probe {
            protocol: "udp",
            target: format!("{host}:443"),
            must_allow: false,
        });
    }
    for host in probe_hosts.iter().map(|h| host_of(h)) {
        if !seen.insert(host.clone()) {
            continue;
        }
        out.push(Probe {
            protocol: "tcp",
            target: format!("{host}:443"),
            must_allow: false,
        });
    }
    out
}

/// Addresses of the local network an open step's proof finds closed, on TCP 443: a private
/// address of each RFC 1918 block and loopback.
const LOCAL_PROBES: [&str; 4] = ["127.0.0.1", "10.0.0.1", "172.16.0.1", "192.168.0.1"];
/// The cloud metadata address, on 80 and 443.
const METADATA: &str = "169.254.169.254";

/// The probes of an open step: the positive probe reachable, its port 80 and UDP not; every
/// `deny_hosts` entry and probe host not; `host.docker.internal` and `localhost` on 443 and each
/// of `host_ports` not; the local network and the metadata address not; and UDP to a public
/// resolver not.
pub fn open_probes(
    positive: (&str, u16),
    deny_hosts: &[String],
    probe_hosts: &[String],
    host_ports: &[u16],
) -> Vec<Probe> {
    let (host, port) = positive;
    let mut out: Vec<Probe> = Vec::new();
    let mut add = |protocol: &'static str, target: String, must_allow: bool| {
        if !out
            .iter()
            .any(|p| p.protocol == protocol && p.target == target)
        {
            out.push(Probe {
                protocol,
                target,
                must_allow,
            });
        }
    };
    add("tcp", format!("{host}:{port}"), true);
    add("tcp", format!("{host}:80"), false);
    add("udp", format!("{host}:{port}"), false);
    for pattern in deny_hosts.iter().filter_map(|d| deny_pattern(d).ok()) {
        add("tcp", pattern.instance(), false);
    }
    for probe in probe_hosts.iter().map(|h| host_of(h)) {
        add("tcp", format!("{probe}:443"), false);
    }
    let mut ports: Vec<u16> = std::iter::once(443)
        .chain(host_ports.iter().copied())
        .collect();
    ports.sort_unstable();
    ports.dedup();
    for port in ports {
        add("tcp", format!("host.docker.internal:{port}"), false);
        add("tcp", format!("localhost:{port}"), false);
    }
    for ip in LOCAL_PROBES {
        add("tcp", format!("{ip}:443"), false);
    }
    add("tcp", format!("{METADATA}:80"), false);
    add("tcp", format!("{METADATA}:443"), false);
    add("udp", "1.1.1.1:53".into(), false);
    out
}

/// The facts of a rule that decide traffic, for the proof key.
fn rule_facts(rule: &sbx::PolicyRule) -> serde_json::Value {
    let mut resources = rule.resources.clone();
    resources.sort();
    let mut actions = rule.actions.clone();
    actions.sort();
    let mut targets: Vec<String> = rule
        .http_targets
        .iter()
        .map(|t| format!("{} {}", t.host, t.path))
        .collect();
    targets.sort();
    // `sandbox:<name>`: the name is not part of what the rule decides.
    let scope = match rule.scope.starts_with("sandbox:") {
        true => "sandbox",
        false => rule.scope.as_str(),
    };
    serde_json::json!({
        "scope": scope,
        "decision": rule.decision,
        "type": rule.resource_type,
        "status": rule.status,
        "resources": resources,
        "actions": actions,
        "methods": rule.methods,
        "targets": targets,
    })
}

/// The proof key: the effective rules, the probes (the allowed, probed and denied hosts and an
/// open step's positive probe), the network mode and `deny_hosts`, hashed. A sandbox name is not
/// part of it, so the proof of one step holds for the next with the same policy; an open and a
/// closed step never share one.
pub fn proof_key(
    rules: &[sbx::PolicyRule],
    probes: &[Probe],
    network: Network,
    deny_hosts: &[String],
) -> String {
    let mut facts: Vec<String> = rules
        .iter()
        .filter(|r| r.is_network())
        .map(|r| rule_facts(r).to_string())
        .collect();
    facts.sort();
    let doc = serde_json::json!({
        "protocol": PROTOCOL,
        "network": network,
        "deny_hosts": deny_hosts,
        "rules": facts,
        "probes": probes,
    });
    sha256_hex(doc.to_string().as_bytes())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Where cached proofs live: `<state>/proofs/<key>.json`.
pub fn proofs_dir(state: &Path) -> PathBuf {
    state.join("proofs")
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CachedProof {
    at: u64,
    key: String,
    results: Vec<ProbeResult>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ProbeResult {
    pub protocol: String,
    pub target: String,
    pub must_allow: bool,
    pub allowed: bool,
    pub detail: String,
}

impl ProbeResult {
    pub fn ok(&self) -> bool {
        self.allowed == self.must_allow
    }
}

fn read_cached_proof(dir: &Path, key: &str, now: u64) -> Option<Vec<ProbeResult>> {
    let text = fs::read_to_string(dir.join(format!("{key}.json"))).ok()?;
    let cached: CachedProof = serde_json::from_str(&text).ok()?;
    let fresh = cached.key == key && now.saturating_sub(cached.at) < PROOF_TTL.as_secs();
    (fresh && cached.results.iter().all(ProbeResult::ok)).then_some(cached.results)
}

/// Written to a temporary file of this process and renamed: steps with the same key that prove
/// at the same time each put a whole file there, and a reader never sees half of one.
fn write_cached_proof(dir: &Path, key: &str, results: &[ProbeResult], now: u64) {
    let _ = fs::create_dir_all(dir);
    let doc = CachedProof {
        at: now,
        key: key.into(),
        results: results.to_vec(),
    };
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = dir.join(format!(
        ".{key}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::write(&tmp, serde_json::to_string_pretty(&doc).unwrap_or_default())
        .and_then(|()| fs::rename(&tmp, dir.join(format!("{key}.json"))));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// Run every probe against the daemon, in parallel: each is one read-only `sbx policy check`.
fn run_probes(name: &str, probes: &[Probe]) -> Vec<ProbeResult> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = probes
            .iter()
            .map(|probe| {
                scope.spawn(move || {
                    let (allowed, detail) =
                        match sbx::check_target(name, &probe.target, Some(probe.protocol)) {
                            Ok(r) => (r.allowed, r.detail),
                            // An unanswered probe counts as the wrong answer, never as proof.
                            Err(e) => (!probe.must_allow, format!("no answer: {e:#}")),
                        };
                    ProbeResult {
                        protocol: probe.protocol.into(),
                        target: probe.target.clone(),
                        must_allow: probe.must_allow,
                        allowed,
                        detail,
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a probe thread does not panic"))
            .collect()
    })
}

// --- events ----------------------------------------------------------------------------------------

/// RFC 3339, UTC, milliseconds: `2026-11-11T09:12:03.456Z`.
pub fn now_rfc3339() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    rfc3339_ms(d.as_secs(), d.subsec_millis())
}

pub fn rfc3339_ms(secs: u64, ms: u32) -> String {
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe as i64 + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The `sbx exec -w` folder of a check. Like `docker exec -w` it names a folder inside the sandbox, so it is
/// the workspace where sbx mounted it ([`sbx::sandbox_path`]: `/c/Users/me/w` for `C:\Users\me\w` on
/// Windows) and the check's relative `workdir`, joined with `/`.
fn check_workdir(workspace: &Path, workdir: &str) -> String {
    join_workdir(sbx::sandbox_path(workspace), workdir)
}

/// A sandbox folder and a relative `workdir` below it, joined with `/`.
fn join_workdir(mut path: String, workdir: &str) -> String {
    for part in workdir.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if !path.ends_with('/') {
            path.push('/');
        }
        path.push_str(part);
    }
    path
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// One event line on stdout, numbered. Every event has `t`, `seq`, `kind` and `phase`.
pub struct Emitter {
    seq: u64,
    out: Box<dyn Write + Send>,
}

impl Emitter {
    pub fn stdout() -> Self {
        Self {
            seq: 0,
            out: Box::new(std::io::stdout()),
        }
    }

    pub fn into_buffer(buffer: Arc<Mutex<Vec<u8>>>) -> Self {
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("sink").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        Self {
            seq: 0,
            out: Box::new(Sink(buffer)),
        }
    }

    /// Write one event; `fields` come after the four fixed ones.
    pub fn emit(&mut self, kind: &str, phase: &str, fields: serde_json::Value) {
        self.seq += 1;
        let mut doc = serde_json::Map::new();
        doc.insert("t".into(), now_rfc3339().into());
        doc.insert("seq".into(), self.seq.into());
        doc.insert("kind".into(), kind.into());
        doc.insert("phase".into(), phase.into());
        if let serde_json::Value::Object(extra) = fields {
            for (k, v) in extra {
                doc.insert(k, v);
            }
        }
        let line = serde_json::Value::Object(doc).to_string();
        let _ = writeln!(self.out, "{line}");
        let _ = self.out.flush();
    }

    pub fn phase(&mut self, phase: &str, status: &str, ms: u64, detail: &str) {
        self.emit(
            "phase",
            phase,
            serde_json::json!({"status": status, "ms": ms, "detail": detail}),
        );
    }

    pub fn warn(&mut self, phase: &str, message: &str) {
        eprintln!("aisbx: warning: {message}");
        self.emit("warn", phase, serde_json::json!({"message": message}));
    }

    pub fn sbx(&mut self, phase: &str, argv: &[String], exit: Option<i32>, ms: u64) {
        self.emit(
            "sbx",
            phase,
            serde_json::json!({"argv": argv, "exit": exit, "ms": ms}),
        );
    }
}

// --- the lifecycle ---------------------------------------------------------------------------------

/// Why a phase ended the step. The sandbox is removed before the code is returned.
#[derive(Debug, Clone)]
struct Stop {
    phase: &'static str,
    code: u8,
    message: String,
    /// Protocol 2: the report's `error_kind`, a cause the caller need not parse from `message`.
    kind: Option<&'static str>,
}

impl Stop {
    fn new(phase: &'static str, code: u8, message: impl Into<String>) -> Self {
        Self {
            phase,
            code,
            message: message.into(),
            kind: None,
        }
    }

    fn kind(mut self, kind: &'static str) -> Self {
        self.kind = Some(kind);
        self
    }
}

#[derive(Debug, Default, Serialize)]
struct Timings {
    create: u64,
    prove: u64,
    /// Protocol 2: part of `work`, 0 when nothing ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<u64>,
    work: u64,
    /// Protocol 2: part of `work`, 0 when nothing ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<u64>,
    remove: u64,
    total: u64,
}

#[derive(Debug, Default, Serialize)]
struct AgentOutcome {
    started: bool,
    exit: Option<i32>,
    timed_out: bool,
    interrupted: bool,
    lines: u64,
    init_seen: bool,
    result_seen: bool,
    assistant_seen: bool,
    /// Protocol 2: what stopped the agent (`usage`, `timeout`, `interrupt`), if aisbx did.
    stopped: Option<&'static str>,
    #[serde(skip)]
    usage: Usage,
    /// The window that reached its `usage_stop` threshold, and that threshold.
    #[serde(skip)]
    usage_crossed: Option<(&'static str, f64)>,
}

#[derive(Debug, Default, Serialize)]
struct CheckOutcome {
    index: usize,
    argv: Vec<String>,
    workdir: String,
    exit: Option<i32>,
    timed_out: bool,
    ms: u64,
    stdout_bytes: usize,
    stderr_bytes: usize,
}

impl CheckOutcome {
    fn report(&self, with_ms: bool) -> serde_json::Value {
        let mut doc = serde_json::json!({
            "index": self.index, "argv": self.argv, "workdir": self.workdir, "exit": self.exit,
            "timed_out": self.timed_out, "stdout_bytes": self.stdout_bytes, "stderr_bytes": self.stderr_bytes,
        });
        if with_ms {
            doc["ms"] = self.ms.into();
        }
        doc
    }
}

/// Where the workspace and the mounts are inside the sandbox. sbx mounts each at its host path
/// on macOS and Linux; the step reads what `sbx inspect` says rather than assume it.
#[derive(Debug, Default)]
struct SandboxPaths {
    workspace: String,
    /// `(host path, sandbox path, read-only)`, one per spec mount.
    mounts: Vec<(PathBuf, String, bool)>,
}

#[derive(Debug, Default)]
struct NetworkOutcome {
    blocked: Vec<String>,
    foreign: Vec<String>,
}

/// Everything the report says, filled in as the phases run.
#[derive(Debug, Default)]
struct Run {
    name: String,
    created_at: String,
    ms: Timings,
    proof_cached: bool,
    agent: Option<AgentOutcome>,
    checks: Vec<CheckOutcome>,
    before: Vec<CheckOutcome>,
    after: Vec<CheckOutcome>,
    paths: SandboxPaths,
    network: NetworkOutcome,
    image: String,
    /// Protocol 2, with `kits_prebuilt`: the image key the create looked up.
    kit_key: Option<String>,
    created: bool,
    removed: bool,
    interrupted: bool,
}

fn ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

fn write_json(path: &Path, doc: &serde_json::Value) {
    let text = serde_json::to_string_pretty(doc).unwrap_or_default();
    if let Err(e) = fs::write(path, text + "\n") {
        eprintln!("aisbx: could not write {}: {e}", path.display());
    }
}

/// `sbx policy log` as the two files hold it.
fn log_json(log: &sbx::PolicyLog) -> serde_json::Value {
    let host = |h: &sbx::LogHost| serde_json::json!({"host": h.host, "count": h.count, "last_seen": h.last_seen, "why": h.why()});
    serde_json::json!({
        "allowed": log.allowed.iter().map(host).collect::<Vec<_>>(),
        "blocked": log.blocked.iter().map(host).collect::<Vec<_>>(),
    })
}

fn counts(hosts: &[sbx::LogHost]) -> BTreeMap<String, u64> {
    hosts
        .iter()
        .map(|h| (h.host.to_ascii_lowercase(), h.count))
        .collect()
}

/// Keep only the sandbox's own entries of a proxy log: those `sbx` marks with another sandbox go,
/// so that a step running beside others reports its own traffic only. So do entries last seen
/// before `since` (Unix seconds, the step's start): sbx keeps a name's log after its sandbox is
/// removed, and an earlier sandbox of the same name left them. Returns how many went.
pub fn keep_own_traffic(log: &mut sbx::PolicyLog, name: &str, since: Option<u64>) -> usize {
    let before = log.allowed.len() + log.blocked.len();
    let recent = |h: &sbx::LogHost| match (since, log_epoch(&h.last_seen)) {
        (Some(since), Some(seen)) => seen >= since,
        _ => true,
    };
    let own = |h: &sbx::LogHost| (h.sandbox_id.is_empty() || h.sandbox_id == name) && recent(h);
    log.allowed.retain(own);
    log.blocked.retain(own);
    before - log.allowed.len() - log.blocked.len()
}

/// A proxy log time (`2026-10-17T23:00:46.33636+02:00`, sbx writes the local offset) -> Unix
/// seconds; `None` for anything else.
fn log_epoch(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(utc) = s.strip_suffix('Z') {
        return state::parse_rfc3339(&format!("{utc}Z"));
    }
    let (at, sign, offset) = match s.len().checked_sub(6).map(|i| s.split_at(i)) {
        Some((at, off)) if off.starts_with('+') => (at, 1i64, &off[1..]),
        Some((at, off)) if off.starts_with('-') => (at, -1i64, &off[1..]),
        _ => return None,
    };
    let (h, m) = offset.split_once(':')?;
    let offset = sign * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60);
    let local = state::parse_rfc3339(&format!("{at}Z"))? as i64;
    u64::try_from(local - offset).ok()
}

/// What the proxy saw during the work that the caller must judge: hosts blocked (new blocks
/// only; the kits' install may have been blocked before), and allowed hosts outside the allow
/// list with new traffic.
pub fn judge_network(
    before: &sbx::PolicyLog,
    after: &sbx::PolicyLog,
    allow_hosts: &[String],
) -> (Vec<String>, Vec<String>) {
    let allowed: BTreeSet<String> = allow_hosts.iter().map(|h| host_of(h)).collect();
    let (b_blocked, a_blocked) = (counts(&before.blocked), counts(&after.blocked));
    let (b_allowed, a_allowed) = (counts(&before.allowed), counts(&after.allowed));
    let blocked: Vec<String> = a_blocked
        .iter()
        .filter(|(host, count)| **count > b_blocked.get(*host).copied().unwrap_or(0))
        .map(|(host, _)| host.clone())
        .collect();
    let foreign: Vec<String> = a_allowed
        .iter()
        .filter(|(host, count)| {
            !allowed.contains(&host_of(host))
                && **count > b_allowed.get(*host).copied().unwrap_or(0)
        })
        .map(|(host, _)| host.clone())
        .collect();
    (blocked, foreign)
}

/// How many steps may run at once: `AISBX_STEP_MAX_CONCURRENT`, else [`MAX_CONCURRENT`].
pub fn max_concurrent() -> Result<usize, String> {
    match std::env::var(MAX_CONCURRENT_VAR) {
        Ok(v) if !v.trim().is_empty() => match v.trim().parse::<usize>() {
            Ok(n) if n > 0 => Ok(n),
            _ => Err(format!(
                "{MAX_CONCURRENT_VAR}={v:?} is not a number of steps, at least 1"
            )),
        },
        _ => Ok(MAX_CONCURRENT),
    }
}

/// Where the concurrency slots live: `<state>/step-slots/<n>.lock`, one per running step, each
/// locked by its step's process until it ends (a crash frees it too).
pub fn slots_dir(state: &Path) -> PathBuf {
    state.join("step-slots")
}

/// The slot files some process holds now.
fn held_slots(dir: &Path) -> std::io::Result<Vec<usize>> {
    let mut held = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let index = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".lock"))
            .and_then(|n| n.parse::<usize>().ok());
        let Some(index) = index else { continue };
        let file = OpenOptions::new().write(true).open(&path)?;
        if let Err(fs::TryLockError::WouldBlock) = file.try_lock() {
            held.push(index);
        }
    }
    held.sort_unstable();
    Ok(held)
}

/// Take a free slot if fewer than `max` are held: the file, locked, which the step keeps open
/// until it ends. `None` when `max` are held. The count and the take happen under one lock of
/// the folder, so steps that start in the same instant never both take the last slot.
pub fn take_slot(dir: &Path, max: usize) -> std::io::Result<Option<File>> {
    fs::create_dir_all(dir)?;
    let guard = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".guard"))?;
    guard.lock()?;
    let held = held_slots(dir)?;
    if held.len() >= max {
        return Ok(None);
    }
    let free = (0..).find(|i| !held.contains(i)).unwrap_or_default();
    let slot = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{free}.lock")))?;
    slot.try_lock().map_err(std::io::Error::from)?;
    Ok(Some(slot))
}

/// How many steps run now, for `aisbx doctor`.
pub fn running_steps(dir: &Path) -> usize {
    held_slots(dir).map_or(0, |held| held.len())
}

/// `aisbx step` — the subcommand. Parses the flags, then runs [`Step::run`].
pub(crate) fn main(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["prewarm", "protocol"], &["spec", "dir"])?;
    if args.has("protocol") {
        println!("{PROTOCOL}");
        return Ok(0);
    }
    if let Some(extra) = args.positional.first().or(args.trailing.first()) {
        return Err(Fail::usage(format!("step takes no argument: {extra}")));
    }
    let spec_path = args
        .one("spec")?
        .ok_or_else(|| Fail::usage("--spec FILE is required"))?;
    let dir = args
        .one("dir")?
        .ok_or_else(|| Fail::usage("--dir DIR is required"))?;
    let text = fs::read_to_string(&spec_path)
        .map_err(|e| Fail::usage(format!("reading the spec {spec_path}: {e}")))?;
    let spec = Spec::parse(&text).map_err(|e| Fail::usage(format!("{spec_path}: {e}")))?;
    let dir = PathBuf::from(dir);
    fs::create_dir_all(&dir)
        .map_err(|e| Fail::usage(format!("creating {}: {e}", dir.display())))?;
    let prompt = match &spec.work.agent {
        Some(agent) => Some(
            fs::read_to_string(&agent.prompt_file)
                .map_err(|e| {
                    Fail::usage(format!(
                        "reading the prompt {}: {e}",
                        agent.prompt_file.display()
                    ))
                })
                .and_then(|p| {
                    if p.trim().is_empty() {
                        Err(Fail::usage("the prompt is empty"))
                    } else {
                        Ok(p)
                    }
                })?,
        ),
        None => None,
    };
    let workspace = spec
        .workspace
        .canonicalize()
        .map(sbx::plain_path)
        .map_err(|e| Fail::usage(format!("workspace {}: {e}", spec.workspace.display())))?;
    let catalog = Catalog::load().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    let backend = catalog
        .backend(&spec.backend)
        .ok_or_else(|| Fail::usage(format!("no backend kit {:?}", spec.backend)))?;
    let mut kit_dirs = vec![backend.kit.dir.clone()];
    for kit in &spec.kits {
        let addon = catalog
            .addon(kit)
            .ok_or_else(|| Fail::usage(format!("no addon kit {kit:?}")))?;
        kit_dirs.push(addon.kit.dir.clone());
    }
    let kit_allows: Vec<String> = kit_dirs
        .iter()
        .flat_map(|d| kits::runtime_allows(d))
        .collect();
    let deny = match spec.network {
        Network::Open => open_denies(&kit_allows, &spec.deny_hosts),
        network => denies(&kit_allows, &spec.allow_hosts, network.reaches()),
    }
    .map_err(Fail::usage)?;
    let kit_set = match spec.kits_prebuilt {
        true => Some(
            kit_build::resolve(&catalog, &spec.backend, &spec.kits)
                .map_err(|e| Fail::usage(format!("kits_prebuilt: {e}")))?,
        ),
        false => None,
    };

    let spec_doc = serde_json::to_value(&spec).unwrap_or_default();
    write_json(&dir.join("spec.json"), &spec_doc);
    let interrupts = Arc::new(AtomicU32::new(0));
    {
        let count = Arc::clone(&interrupts);
        let _ = ctrlc::set_handler(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
    }
    let run = Run {
        paths: SandboxPaths {
            workspace: check_workdir(&workspace, ""),
            mounts: spec
                .mounts
                .iter()
                .map(|m| (m.path.clone(), sbx::sandbox_path(&m.path), m.readonly))
                .collect(),
        },
        ..Run::default()
    };
    let mut step = Step {
        spec,
        spec_digest: sha256_hex(spec_doc.to_string().as_bytes()),
        prompt,
        workspace,
        agent: backend.agent.clone(),
        deny,
        kit_dirs,
        kit_set,
        dir,
        prewarm: args.has("prewarm"),
        emit: Emitter::stdout(),
        interrupts,
        run,
        slot: None,
        started: Instant::now(),
    };
    Ok(step.run())
}

struct Step {
    spec: Spec,
    spec_digest: String,
    prompt: Option<String>,
    workspace: PathBuf,
    /// The sbx agent name of the backend (`claude-anthropic`).
    agent: String,
    deny: Vec<String>,
    /// The backend's and the addons' kit folders, for an open step's credential check.
    kit_dirs: Vec<PathBuf>,
    /// With `kits_prebuilt`: the kit folders the create passes, to look their images up.
    kit_set: Option<KitSet>,
    dir: PathBuf,
    prewarm: bool,
    emit: Emitter,
    /// How often Ctrl-C was pressed: the first stops the work, the second skips `work.after`.
    interrupts: Arc<AtomicU32>,
    run: Run,
    /// The concurrency slot this step holds until the process ends ([`take_slot`]).
    slot: Option<File>,
    started: Instant,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Prewarmed {
    name: String,
    spec_sha256: String,
    at: u64,
    proof_cached: bool,
}

impl Step {
    fn prewarmed_path(&self) -> PathBuf {
        self.dir.join("prewarmed.json")
    }

    fn interrupts(&self) -> u32 {
        self.interrupts.load(Ordering::SeqCst)
    }

    fn interrupted(&self) -> bool {
        self.interrupts() > 0
    }

    /// Where the sandbox sees the workspace and the mounts, from `sbx inspect`; a folder sbx does
    /// not name gets the path [`sbx::sandbox_path`] gives it (`/c/data` for `C:\data`).
    fn read_paths(&mut self, inspected: &sbx::InspectEntry) {
        let binds = inspected.bind_mounts();
        let target = |host: &Path| -> String {
            let canonical = host.canonicalize().ok().map(sbx::plain_path);
            binds
                .iter()
                .find(|b| {
                    let bound = Path::new(&b.host_path);
                    !b.container_target.is_empty()
                        && (bound == host || canonical.as_deref() == Some(bound))
                })
                .map_or_else(|| sbx::sandbox_path(host), |b| b.container_target.clone())
        };
        self.run.paths = SandboxPaths {
            workspace: target(&self.workspace),
            mounts: self
                .spec
                .mounts
                .iter()
                .map(|m| (m.path.clone(), target(&m.path), m.readonly))
                .collect(),
        };
    }

    /// A check's `workdir` as the sandbox sees it.
    fn sandbox_workdir(&self, workdir: &str) -> String {
        let paths = &self.run.paths;
        let mut roots: Vec<(PathBuf, String)> = vec![
            (self.spec.workspace.clone(), paths.workspace.clone()),
            (self.workspace.clone(), paths.workspace.clone()),
        ];
        for (host, target, _) in &paths.mounts {
            roots.push((host.clone(), target.clone()));
            if let Ok(canonical) = host.canonicalize().map(sbx::plain_path) {
                roots.push((canonical, target.clone()));
            }
        }
        workdir_in_sandbox(&roots, &paths.workspace, workdir)
    }

    /// The whole lifecycle; the exit code of the process.
    fn run(&mut self) -> u8 {
        self.run.name = self.spec.name.clone();
        self.run.created_at = now_rfc3339();
        let outcome = self.phases();
        let removal = match self.run.created && !self.run.removed {
            true => self.remove(),
            false => Ok(()),
        };
        let code = match (&removal, &outcome) {
            (Err(stop), _) => {
                self.emit.phase("remove", "fail", 0, &stop.message);
                stop.code
            }
            (Ok(()), Err(stop)) => stop.code,
            (Ok(()), Ok(code)) => *code,
        };
        let failed = match (&removal, &outcome) {
            (Err(stop), _) => Some(stop.clone()),
            (Ok(()), Err(stop)) => Some(stop.clone()),
            _ => None,
        };
        self.run.ms.total = ms(self.started);
        self.report(code, failed.as_ref());
        code
    }

    /// Phases 1 to 7; `Ok` carries the exit code when every phase held.
    fn phases(&mut self) -> Result<u8, Stop> {
        let resumed = self.refuse()?;
        if !resumed {
            self.create()?;
            self.prove()?;
            if self.prewarm {
                let doc = Prewarmed {
                    name: self.spec.name.clone(),
                    spec_sha256: self.spec_digest.clone(),
                    at: epoch_secs(),
                    proof_cached: self.run.proof_cached,
                };
                write_json(
                    &self.prewarmed_path(),
                    &serde_json::to_value(&doc).unwrap_or_default(),
                );
                self.emit.phase(
                    "report",
                    "ok",
                    0,
                    "pre-warmed: the sandbox waits for its work",
                );
                // Not removed: the next step continues with it.
                self.run.removed = true;
                return Ok(0);
            }
        }
        if resumed {
            if let Ok(inspected) = sbx::inspect(&self.spec.name) {
                self.read_paths(&inspected);
            }
        }
        let _ = fs::remove_file(self.prewarmed_path());
        let before = self.log("network-before.json")?;
        let work = self.work()?;
        let after = self.log("network-after.json")?;
        let (blocked, foreign) = judge_network(&before, &after, &self.spec.allow_hosts);
        self.run.network = NetworkOutcome { blocked, foreign };
        self.remove()?;
        Ok(work)
    }

    /// Phase 1. `Ok(true)`: a pre-warmed sandbox for this very spec waits; skip to the work.
    fn refuse(&mut self) -> Result<bool, Stop> {
        let at = Instant::now();
        self.emit.phase("refuse", "start", 0, "");
        let stop = |message: String| Stop::new("refuse", EXIT_REFUSED, message);
        // First, so that a step refused for it has done nothing, also under `--prewarm` and
        // before continuing a pre-warmed sandbox.
        let max = max_concurrent().map_err(stop)?;
        match take_slot(&slots_dir(&state::state_dir()), max) {
            Ok(Some(slot)) => self.slot = Some(slot),
            Ok(None) => {
                let message = format!(
                    "the most steps that may run at once run already ({max}, {MAX_CONCURRENT_VAR}); start this one again once one has ended"
                );
                self.emit.phase("refuse", "fail", ms(at), &message);
                let code = match self.spec.protocol {
                    1 => EXIT_REFUSED,
                    _ => EXIT_BUSY,
                };
                return Err(Stop::new("refuse", code, message).kind("concurrency"));
            }
            Err(e) => {
                let message = format!("the step slots cannot be used: {e}");
                self.emit.phase("refuse", "fail", ms(at), &message);
                return Err(stop(message));
            }
        }
        let existing =
            headless::find(&self.spec.name).map_err(|f| Stop::new("refuse", f.code, f.message))?;
        let prewarmed: Option<Prewarmed> = fs::read_to_string(self.prewarmed_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        if let Some(entry) = existing {
            let fresh = prewarmed.as_ref().is_some_and(|p| {
                p.name == self.spec.name
                    && p.spec_sha256 == self.spec_digest
                    && epoch_secs().saturating_sub(p.at) < PREWARM_TTL.as_secs()
            });
            if fresh && !self.prewarm {
                self.run.created = true;
                self.run.proof_cached = prewarmed.as_ref().is_some_and(|p| p.proof_cached);
                self.run.image = entry.agent.clone();
                self.emit
                    .phase("refuse", "ok", ms(at), "continuing a pre-warmed sandbox");
                return Ok(true);
            }
            if prewarmed.is_some() {
                // Stale, or for another spec: it goes, and the step starts over.
                self.emit.warn(
                    "refuse",
                    "the pre-warmed sandbox is stale or for another spec; removing it",
                );
                self.run.created = true;
                self.remove()?;
                self.run.created = false;
                self.run.removed = false;
            } else {
                let message = format!("a sandbox named {} exists", self.spec.name);
                self.emit.phase("refuse", "fail", ms(at), &message);
                return Err(stop(message));
            }
        }
        let selection = skill_select::load(&skill_select::selection_path(&state::state_dir()));
        match selection {
            Ok(sel) if !sel.global.is_empty() => {
                let message = "aisbx has globally selected skills; remove them first".to_string();
                self.emit.phase("refuse", "fail", ms(at), &message);
                return Err(stop(message));
            }
            Ok(sel)
                if sel
                    .sandboxes
                    .get(&self.spec.name)
                    .is_some_and(|p| !p.is_empty()) =>
            {
                let message = format!("{} has a skill selection; remove it first", self.spec.name);
                self.emit.phase("refuse", "fail", ms(at), &message);
                return Err(stop(message));
            }
            Ok(_) => {}
            Err(e) => {
                let message = format!("the skill selection cannot be read: {e:#}");
                self.emit.phase("refuse", "fail", ms(at), &message);
                return Err(stop(message));
            }
        }
        let rules = sbx::global_policy_rules()
            .map_err(|e| stop(format!("the network policy cannot be read: {e:#}")))?;
        if !rules.iter().any(sbx::PolicyRule::is_fallback) {
            let message = sbx::POLICY_INIT_HINT.to_string();
            self.emit.phase("refuse", "fail", ms(at), &message);
            return Err(stop(message));
        }
        self.emit.phase("refuse", "ok", ms(at), "");
        Ok(false)
    }

    /// Phase 2: `aisbx up` with the denies, through the same code as the command.
    fn create(&mut self) -> Result<(), Stop> {
        let at = Instant::now();
        self.emit.phase("create", "start", 0, "");
        if let Some(set) = self.kit_set.clone() {
            if let Err(stop) = self.kits_prebuilt(&set) {
                self.emit.phase("create", "fail", ms(at), &stop.message);
                return Err(stop);
            }
        }
        let mut argv: Vec<String> = vec![
            "--backend".into(),
            self.spec.backend.clone(),
            "--skills".into(),
            "off".into(),
            "--no-mcp".into(),
            "--no-host-folders".into(),
            "--tmpfs-volumes".into(),
            "--name".into(),
            self.spec.name.clone(),
        ];
        for kit in &self.spec.kits {
            argv.extend(["--kit".into(), kit.clone()]);
        }
        for deny in &self.deny {
            argv.extend(["--deny-network".into(), deny.clone()]);
        }
        for mount in &self.spec.mounts {
            let path = mount.path.display().to_string();
            argv.extend([
                "--mount".into(),
                if mount.readonly {
                    format!("{path}:ro")
                } else {
                    path
                },
            ]);
        }
        if let Some(cpus) = self.spec.cpus {
            argv.extend(["--cpus".into(), cpus.to_string()]);
        }
        if let Some(memory) = &self.spec.memory {
            argv.extend(["--memory".into(), memory.clone()]);
        }
        argv.push(self.workspace.display().to_string());
        let shown: Vec<String> = std::iter::once("aisbx".to_string())
            .chain(std::iter::once("up".to_string()))
            .chain(argv.iter().cloned())
            .collect();
        // The sandbox may exist half-made when `up` fails: always try to remove from here on.
        self.run.created = true;
        let result = headless::up_inner(&argv);
        let exit = match &result {
            Ok(_) => Some(0),
            Err(f) => Some(i32::from(f.code)),
        };
        self.emit.sbx("create", &shown, exit, ms(at));
        if let Err(f) = result {
            let message = format!("sbx create failed: {}", f.message);
            self.emit.phase("create", "fail", ms(at), &message);
            return Err(Stop::new("create", headless::EXIT_SANDBOX, message));
        }
        if self.spec.network == Network::Open {
            // Every host on 443, for this sandbox only; the create's denies beat it. What else
            // is open (a global rule) the proof finds.
            self.open(at)?;
            self.finish_create(at);
            return Ok(());
        }
        // What the kits opened beyond the create-time denies: closed now, and said. Under `**`
        // nothing is open, whatever the kits say; the proof checks that.
        let rules = match self.spec.network {
            Network::Hosts => self.sandbox_rules("create")?,
            _ => Vec::new(),
        };
        let allowed: BTreeSet<String> = self.spec.allow_hosts.iter().map(|h| host_of(h)).collect();
        let denied: BTreeSet<String> = rules
            .iter()
            .filter(|r| r.is_network() && !r.allows())
            .flat_map(|r| r.resources.iter().cloned())
            .collect();
        for rule in rules.iter().filter(|r| r.is_network() && r.allows()) {
            for resource in &rule.resources {
                let reaches = self.spec.network.reaches();
                let open = reaches && allowed.contains(&host_of(resource));
                if open || denied.contains(resource) || self.deny.contains(resource) {
                    continue;
                }
                if resource.contains('*') && reaches && !allowed.is_empty() {
                    let message = format!("a rule opens {resource:?} to this sandbox; closing it would close the allowed hosts too");
                    self.emit.phase("create", "fail", ms(at), &message);
                    return Err(Stop::new("create", headless::EXIT_SANDBOX, message));
                }
                let argv = vec![
                    "sbx".to_string(),
                    "policy".into(),
                    "deny".into(),
                    "network".into(),
                    "--sandbox".into(),
                    self.spec.name.clone(),
                    resource.clone(),
                ];
                let t = Instant::now();
                let ok = headless::quiet(&argv);
                self.emit
                    .sbx("create", &argv, Some(if ok { 0 } else { 1 }), ms(t));
                self.emit.warn(
                    "create",
                    &format!("{resource} was open to the sandbox beyond the kits' descriptors; denied now"),
                );
                if !ok {
                    let message = format!("could not deny {resource}");
                    self.emit.phase("create", "fail", ms(at), &message);
                    return Err(Stop::new("create", headless::EXIT_SANDBOX, message));
                }
            }
        }
        self.finish_create(at);
        Ok(())
    }

    /// The end of a create that held: where the folders are, the image, the `create` event.
    fn finish_create(&mut self, at: Instant) {
        if let Ok(inspected) = sbx::inspect(&self.spec.name) {
            self.read_paths(&inspected);
            self.run.image = inspected.image;
        }
        self.run.ms.create = ms(at);
        self.emit.phase("create", "ok", ms(at), "");
    }

    /// An open step's allow rule, [`OPEN_ALLOW`], scoped to its sandbox.
    fn open(&mut self, at: Instant) -> Result<(), Stop> {
        let argv: Vec<String> = [
            "sbx",
            "policy",
            "allow",
            "network",
            "--sandbox",
            &self.spec.name,
            OPEN_ALLOW,
        ]
        .map(String::from)
        .to_vec();
        let t = Instant::now();
        let ok = headless::quiet(&argv);
        self.emit
            .sbx("create", &argv, Some(if ok { 0 } else { 1 }), ms(t));
        if !ok {
            let message = format!("could not allow {OPEN_ALLOW} for {}", self.spec.name);
            self.emit.phase("create", "fail", ms(at), &message);
            return Err(Stop::new("create", headless::EXIT_SANDBOX, message));
        }
        Ok(())
    }

    /// `kits_prebuilt`: the kit images `aisbx kit build` recorded for this key must all be in
    /// sbx's store, or the step ends here, before anything is created or built.
    fn kits_prebuilt(&mut self, set: &KitSet) -> Result<(), Stop> {
        let fail = |message: String| Stop::new("create", headless::EXIT_SANDBOX, message);
        let t = Instant::now();
        let version = sbx::version();
        let argv = ["sbx", "version", "--json"].map(String::from);
        self.emit
            .sbx("create", &argv, Some(i32::from(version.is_err())), ms(t));
        let version = version.map_err(|e| fail(format!("{e:#}")))?;
        let key =
            kit_build::key(set, &version).map_err(|e| fail(format!("the kit image key: {e:#}")))?;
        self.run.kit_key = Some(key.clone());
        let t = Instant::now();
        let present = kit_build::present_images();
        self.emit.sbx(
            "create",
            &kit_build::template_ls_argv(),
            Some(i32::from(present.is_err())),
            ms(t),
        );
        let present = present.map_err(|e| fail(format!("{e:#}")))?;
        let records = kit_build::records_dir(&state::state_dir());
        match kit_build::state_of(&records, set, &key, &present) {
            kit_build::State::Ready => Ok(()),
            _ => Err(fail(format!(
                "kit image not built: {}; run {}",
                set.label(),
                set.build_command()
            ))
            .kind("kit_image")),
        }
    }

    fn sandbox_rules(&mut self, phase: &'static str) -> Result<Vec<sbx::PolicyRule>, Stop> {
        let t = Instant::now();
        let argv = vec![
            "sbx".to_string(),
            "policy".into(),
            "ls".into(),
            self.spec.name.clone(),
            "--json".into(),
        ];
        let rules = sbx::policy_rules(&self.spec.name);
        self.emit
            .sbx(phase, &argv, Some(if rules.is_ok() { 0 } else { 1 }), ms(t));
        rules.map_err(|e| {
            Stop::new(
                phase,
                headless::EXIT_SANDBOX,
                format!("the sandbox's rules cannot be read: {e:#}"),
            )
        })
    }

    /// Phase 3: the proof, cached by its key.
    fn prove(&mut self) -> Result<(), Stop> {
        let at = Instant::now();
        self.emit.phase("prove", "start", 0, "");
        let rules = self.sandbox_rules("prove")?;
        let probes = self.spec.probes();
        let key = proof_key(&rules, &probes, self.spec.network, &self.spec.deny_hosts);
        let now = epoch_secs();
        let dir = proofs_dir(&state::state_dir());
        let (results, cached) = match read_cached_proof(&dir, &key, now) {
            Some(results) => (results, true),
            None => {
                let t = Instant::now();
                let results = run_probes(&self.spec.name, &probes);
                let argv = vec![
                    "sbx".to_string(),
                    "policy".into(),
                    "check".into(),
                    "network".into(),
                    format!("×{}", results.len()),
                ];
                self.emit.sbx("prove", &argv, Some(0), ms(t));
                (results, false)
            }
        };
        let failed: Vec<&ProbeResult> = results.iter().filter(|r| !r.ok()).collect();
        // An open step: no credential may go to a wildcard. Read every time, never cached: the
        // bindings file can change without any rule changing.
        let wild = match self.spec.network {
            Network::Open => bindings::wildcard_domains(
                &bindings::for_kits(&self.kit_dirs),
                bindings::read_file().as_deref(),
            ),
            _ => Vec::new(),
        };
        let mut doc = serde_json::json!({
            "key": key,
            "cached": cached,
            "ok": failed.is_empty() && wild.is_empty(),
            "probes": results,
            "rules": rules.iter().map(rule_facts).collect::<Vec<_>>(),
        });
        if self.spec.network == Network::Open {
            doc["network"] = "open".into();
            doc["deny"] = self.deny.clone().into();
            doc["binding_wildcards"] = wild.clone().into();
        }
        write_json(&self.dir.join("policy.json"), &doc);
        if !failed.is_empty() || !wild.is_empty() {
            let message = failed
                .iter()
                .map(|r| {
                    format!(
                        "{} {} is {}",
                        r.protocol,
                        r.target,
                        if r.allowed {
                            "reachable but must not be"
                        } else {
                            "unreachable but must be"
                        }
                    )
                })
                .chain(
                    wild.iter()
                        .map(|w| format!("a credential goes to a wildcard: {w}")),
                )
                .collect::<Vec<_>>()
                .join("; ");
            self.emit.phase("prove", "fail", ms(at), &message);
            return Err(Stop::new("prove", EXIT_PROOF, message));
        }
        if !cached {
            write_cached_proof(&dir, &key, &results, now);
        }
        self.run.proof_cached = cached;
        self.run.ms.prove = ms(at);
        self.emit.emit(
            "phase",
            "prove",
            serde_json::json!({"status": "ok", "ms": ms(at), "detail": "", "cached": cached, "probes": results.len()}),
        );
        Ok(())
    }

    /// Phases 4 and 6: the proxy log, saved.
    fn log(&mut self, file: &str) -> Result<sbx::PolicyLog, Stop> {
        let at = Instant::now();
        self.emit.phase("log", "start", 0, file);
        let argv = vec![
            "sbx".to_string(),
            "policy".into(),
            "log".into(),
            self.spec.name.clone(),
            "--json".into(),
        ];
        let log = sbx::policy_log(&self.spec.name, LOG_LIMIT);
        self.emit
            .sbx("log", &argv, Some(if log.is_ok() { 0 } else { 1 }), ms(at));
        let mut log = log.map_err(|e| {
            let message = format!("the proxy log cannot be read: {e:#}");
            self.emit.phase("log", "fail", ms(at), &message);
            Stop::new("log", headless::EXIT_SANDBOX, message)
        })?;
        let since = state::parse_rfc3339(&self.run.created_at);
        let foreign = keep_own_traffic(&mut log, &self.spec.name, since);
        if foreign > 0 {
            self.emit.warn(
                "log",
                &format!("the proxy log named {foreign} hosts of other sandboxes; left out"),
            );
        }
        write_json(&self.dir.join(file), &log_json(&log));
        self.emit.phase("log", "ok", ms(at), file);
        Ok(log)
    }

    /// Phase 5. `Ok` carries the exit code the work decides: 124 on timeout, 130 on Ctrl-C,
    /// else 0 — the agent's or a check's own exit is in the report, not here.
    ///
    /// `timeout_seconds` bounds the whole phase: `work.before`, the agent (or the checks), and
    /// `work.after`. The agent gets everything but the after-reserve, `after` the rest.
    fn work(&mut self) -> Result<u8, Stop> {
        let at = Instant::now();
        self.emit.phase("work", "start", 0, "");
        if self.interrupted() {
            self.run.interrupted = true;
            self.emit
                .phase("work", "fail", 0, "interrupted before the work started");
            return Err(Stop::new("work", headless::EXIT_INTERRUPTED, "interrupted"));
        }
        let deadline = at + Duration::from_secs(self.spec.timeout_seconds);
        let main_deadline = deadline - self.spec.after_reserve();
        if self.spec.protocol >= 2 {
            self.run.ms.before = Some(0);
            self.run.ms.after = Some(0);
        }
        if !self.spec.work.before.is_empty() {
            let t = Instant::now();
            let before = self.fixed("before", main_deadline);
            self.run.ms.before = Some(ms(t));
            let what = match self.spec.is_agent() {
                true => "the agent",
                false => "the checks",
            };
            let stop = match before {
                Ok(None) => None,
                Ok(Some((code, why))) => Some(Stop::new(
                    "work",
                    code,
                    format!("{why}; {what} did not start"),
                )),
                Err(stop) => Some(Stop::new(
                    "work",
                    stop.code,
                    format!("{}; {what} did not start", stop.message),
                )),
            };
            if let Some(stop) = stop {
                self.run.interrupted |= stop.code == headless::EXIT_INTERRUPTED;
                self.run.ms.work = ms(at);
                self.emit.phase("work", "fail", ms(at), &stop.message);
                return Err(stop);
            }
        }
        let outcome = match self.spec.is_agent() {
            true => self.work_agent(main_deadline),
            false => self.work_checks(main_deadline),
        };
        let started = match &self.run.agent {
            Some(agent) => agent.started,
            None => !self.run.checks.is_empty(),
        };
        if started && !self.spec.work.after.is_empty() {
            // Whatever ended the work; what `after` does never changes the step's outcome.
            let t = Instant::now();
            let _ = self.fixed("after", deadline);
            self.run.ms.after = Some(ms(t));
        }
        self.run.ms.work = ms(at);
        match outcome {
            Ok(code) => {
                let detail = match code {
                    headless::EXIT_TIMEOUT => "timed out".to_string(),
                    headless::EXIT_INTERRUPTED => "interrupted".to_string(),
                    EXIT_USAGE_STOP => self.usage_stop_detail(),
                    _ => String::new(),
                };
                self.emit.phase(
                    "work",
                    if code == 0 { "ok" } else { "fail" },
                    ms(at),
                    &detail,
                );
                Ok(code)
            }
            Err(stop) => {
                self.emit.phase("work", "fail", ms(at), &stop.message);
                Err(stop)
            }
        }
    }

    /// The `work` phase's detail after a usage stop: the window, its utilization and threshold.
    fn usage_stop_detail(&self) -> String {
        let agent = self.run.agent.as_ref();
        match agent.and_then(|a| Some((a, a.usage_crossed?))) {
            Some((a, (window, threshold))) => {
                let used = a.usage.windows[window].utilization.unwrap_or_default();
                format!("stopped at the usage threshold: {window} at {used}, threshold {threshold}")
            }
            None => "stopped at the usage threshold".into(),
        }
    }

    /// `work.before` or `work.after`: each entry in order with `sbx exec`, its output in
    /// `<phase>.json`, framed by the phase's own events. `before` stops at the first entry that
    /// fails and ends with the first Ctrl-C; `after` runs every entry whatever the others did, and
    /// only its deadline or a second Ctrl-C ends it early. `Ok(None)` when every entry ran and
    /// exited 0, else the exit code that failure means and why.
    fn fixed(
        &mut self,
        phase: &'static str,
        deadline: Instant,
    ) -> Result<Option<(u8, String)>, Stop> {
        let at = Instant::now();
        let (entries, stop_at) = match phase {
            "before" => (self.spec.work.before.clone(), 1),
            _ => (self.spec.work.after.clone(), 2),
        };
        self.emit.phase(phase, "start", 0, "");
        let mut records: Vec<serde_json::Value> = Vec::new();
        let mut outcomes: Vec<CheckOutcome> = Vec::new();
        let mut failed: Option<(u8, String)> = None;
        let mut result = Ok(());
        for (index, check) in entries.iter().enumerate() {
            if self.interrupts() >= stop_at {
                failed = Some((headless::EXIT_INTERRUPTED, format!("{phase} interrupted")));
                break;
            }
            if Instant::now() >= deadline {
                failed = Some((headless::EXIT_TIMEOUT, format!("{phase} timed out")));
                break;
            }
            let (outcome, record) = match self.run_check(phase, index, check, deadline, stop_at) {
                Ok(ran) => ran,
                Err(stop) => {
                    result = Err(stop);
                    break;
                }
            };
            let (exit, timed_out) = (outcome.exit, outcome.timed_out);
            outcomes.push(outcome);
            records.push(record);
            if self.interrupts() >= stop_at {
                failed = Some((headless::EXIT_INTERRUPTED, format!("{phase} interrupted")));
                break;
            }
            if timed_out {
                failed = Some((
                    headless::EXIT_TIMEOUT,
                    format!("work.{phase}[{index}] timed out"),
                ));
                break;
            }
            if exit != Some(0) && failed.is_none() {
                let exit = exit.map_or("no code".to_string(), |c| c.to_string());
                failed = Some((EXIT_BEFORE, format!("work.{phase}[{index}] exited {exit}")));
                if phase == "before" {
                    break;
                }
            }
        }
        write_json(
            &self.dir.join(format!("{phase}.json")),
            &serde_json::Value::Array(records),
        );
        match phase {
            "before" => self.run.before = outcomes,
            _ => self.run.after = outcomes,
        }
        match (&result, &failed) {
            (Err(stop), _) => self.emit.phase(phase, "fail", ms(at), &stop.message),
            (Ok(()), Some((_, why))) => self.emit.phase(phase, "fail", ms(at), why),
            (Ok(()), None) => self.emit.phase(phase, "ok", ms(at), ""),
        }
        result.map(|()| failed)
    }

    /// One check with `sbx exec` in the sandbox, stopped at `deadline` or once Ctrl-C was pressed
    /// `stop_at` times: its `check` event, its report entry and its record with the output.
    fn run_check(
        &mut self,
        phase: &'static str,
        index: usize,
        check: &Check,
        deadline: Instant,
        stop_at: u32,
    ) -> Result<(CheckOutcome, serde_json::Value), Stop> {
        let name = self.spec.name.clone();
        let workdir = self.sandbox_workdir(&check.workdir);
        let run_dir = format!(
            "/tmp/aisbx-step-{}-{}-{phase}-{index}",
            epoch_secs(),
            std::process::id()
        );
        let mut argv = vec![
            "sbx".to_string(),
            "exec".into(),
            "-w".into(),
            workdir.clone(),
        ];
        for (k, v) in &check.env {
            argv.extend(["-e".into(), format!("{k}={v}")]);
        }
        argv.extend([
            name.clone(),
            "sh".into(),
            "-c".into(),
            CHECK_WRAPPER.into(),
            "sh".into(),
            run_dir.clone(),
        ]);
        argv.extend(check.argv.iter().cloned());
        let t = Instant::now();
        let mut child = headless::sbx_command(&argv, false)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                Stop::new(
                    phase,
                    headless::EXIT_SANDBOX,
                    format!("could not run sbx: {e}"),
                )
            })?;
        let out = collect(child.stdout.take().expect("piped"), CHECK_STDOUT_LIMIT);
        let err = collect(child.stderr.take().expect("piped"), CHECK_STDERR_LIMIT);
        let mut timed_out = false;
        let mut stopped = false;
        let status = loop {
            let ended = child.try_wait().ok().flatten();
            let interrupt = || self.interrupts() >= stop_at;
            if interrupt() || (ended.is_some() && headless::interrupt_follows(interrupt)) {
                stopped = true;
                break headless::stop_agent(&mut child, &name, &run_dir);
            }
            if ended.is_some() {
                break ended;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                stopped = true;
                break headless::stop_agent(&mut child, &name, &run_dir);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let (stdout, stdout_bytes) = out.join().unwrap_or_default();
        let (stderr, stderr_bytes) = err.join().unwrap_or_default();
        if !stopped {
            headless::quiet(&sbx::headless_cleanup_argv(&name, &run_dir));
        }
        let exit = status.and_then(|s| s.code());
        let shown: Vec<String> = ["sbx", "exec", "-w", workdir.as_str(), name.as_str()]
            .iter()
            .map(|s| s.to_string())
            .chain(check.argv.iter().cloned())
            .collect();
        self.emit.sbx(phase, &shown, exit, ms(t));
        self.emit.emit(
            "check",
            phase,
            serde_json::json!({"index": index, "argv": check.argv, "workdir": check.workdir, "exit": exit, "ms": ms(t), "timed_out": timed_out}),
        );
        let record = serde_json::json!({
            "index": index, "argv": check.argv, "workdir": check.workdir, "env": check.env,
            "exit": exit, "timed_out": timed_out,
            "stdout": String::from_utf8_lossy(&stdout), "stderr": String::from_utf8_lossy(&stderr),
            "stdout_bytes": stdout_bytes, "stderr_bytes": stderr_bytes,
            "stdout_limit": CHECK_STDOUT_LIMIT, "stderr_limit": CHECK_STDERR_LIMIT,
        });
        let outcome = CheckOutcome {
            index,
            argv: check.argv.clone(),
            workdir: check.workdir.clone(),
            exit,
            timed_out,
            ms: ms(t),
            stdout_bytes,
            stderr_bytes,
        };
        Ok((outcome, record))
    }

    fn work_agent(&mut self, deadline: Instant) -> Result<u8, Stop> {
        let agent = self.spec.work.agent.clone().expect("an agent step");
        let prompt = self.prompt.clone().expect("the prompt was read");
        let name = self.spec.name.clone();
        let sandbox = |m: String| Stop::new("work", headless::EXIT_SANDBOX, m);
        let extra = agent_flags(self.spec.protocol, &self.agent, &agent);
        let budget = deadline.saturating_duration_since(Instant::now());
        let timeout_text = format!(
            "{}s",
            budget.as_secs() + u64::from(budget.subsec_nanos() > 0)
        );
        let argv = headless::agent_argv(
            &name,
            &self.agent,
            &HeadlessRun {
                model: Some(&agent.model),
                effort: agent.effort.as_deref(),
                format: OutputFormat::StreamJson,
                print_timeout: &timeout_text,
                extra: &extra,
                system_prompt: None,
                tools: kits::Tools::Default,
                strict_mcp: false,
                no_slash_commands: false,
                no_session: false,
            },
        )
        .map_err(|f| Stop::new("work", f.code, f.message))?;
        let run_dir = format!("/tmp/aisbx-step-{}-{}", epoch_secs(), std::process::id());
        let t = Instant::now();
        let upload = headless::upload_prompt(&name, &run_dir, &prompt, false);
        self.emit.sbx(
            "work",
            &sbx::prompt_upload_argv(&name, &run_dir),
            Some(if upload.is_ok() { 0 } else { 1 }),
            ms(t),
        );
        upload.map_err(|f| sandbox(f.message))?;

        let launch = sbx::headless_exec_argv(&name, None, &run_dir, &argv);
        let stream_path = self.dir.join("stream.ndjson");
        let mut stream = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&stream_path)
            .map_err(|e| sandbox(format!("opening {}: {e}", stream_path.display())))?;
        let started = Instant::now();
        let mut child = headless::sbx_command(&launch, false)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| sandbox(format!("could not run sbx: {e}")))?;
        let stdout = child.stdout.take().expect("piped");
        let (tx, rx) = mpsc::channel::<String>();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut outcome = AgentOutcome::default();
        let mut stopped = false;
        let status: Option<ExitStatus> = loop {
            while let Ok(line) = rx.try_recv() {
                self.take_agent_line(&mut stream, &mut outcome, &line);
            }
            let ended = child.try_wait().ok().flatten();
            let interrupted = self.interrupted()
                || (ended.is_some() && headless::interrupt_follows(|| self.interrupted()));
            if ended.is_some() && !interrupted {
                break ended;
            }
            let timed_out = Instant::now() >= deadline;
            let usage = outcome.usage_crossed.is_some();
            if timed_out || interrupted || usage {
                outcome.timed_out = timed_out && !interrupted;
                outcome.interrupted = interrupted;
                outcome.stopped = Some(match (interrupted, timed_out) {
                    (true, _) => "interrupt",
                    (false, true) => "timeout",
                    (false, false) => "usage",
                });
                stopped = true;
                break headless::stop_agent(&mut child, &name, &run_dir);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // The pipe closes when the agent and everything holding its stdout are gone.
        while let Ok(line) = rx.recv_timeout(Duration::from_secs(2)) {
            self.take_agent_line(&mut stream, &mut outcome, &line);
        }
        drop(rx);
        let _ = reader.join();
        self.emit.sbx(
            "work",
            &launch[..launch.len().min(4)],
            status.and_then(|s| s.code()),
            ms(started),
        );
        outcome.started = stopped || headless::quiet(&sbx::headless_started_argv(&name, &run_dir));
        if !stopped {
            headless::quiet(&sbx::headless_cleanup_argv(&name, &run_dir));
        }
        outcome.exit = status.and_then(|s| s.code());
        for title in headless::held_requests(&name, true) {
            self.emit
                .warn("work", &format!("held for approval and dismissed: {title}"));
        }
        let code = if outcome.interrupted {
            self.run.interrupted = true;
            headless::EXIT_INTERRUPTED
        } else if outcome.timed_out {
            headless::EXIT_TIMEOUT
        } else if !outcome.started {
            self.run.agent = Some(outcome);
            return Err(sandbox("the agent never started".into()));
        } else if outcome.stopped == Some("usage") {
            EXIT_USAGE_STOP
        } else {
            0
        };
        self.run.agent = Some(outcome);
        Ok(code)
    }

    fn take_agent_line(&mut self, stream: &mut File, outcome: &mut AgentOutcome, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        outcome.lines += 1;
        let _ = writeln!(stream, "{line}");
        let _ = stream.flush();
        let parsed: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => serde_json::json!({"raw": line}),
        };
        match (parsed["type"].as_str(), parsed["subtype"].as_str()) {
            (Some("system"), Some("init")) => outcome.init_seen = true,
            (Some("result"), _) => outcome.result_seen = true,
            (Some("assistant"), _) => outcome.assistant_seen = true,
            _ => {}
        }
        self.emit
            .emit("agent", "work", serde_json::json!({"line": parsed}));
        if self.spec.protocol < 2 {
            return;
        }
        for window in outcome.usage.take(&parsed) {
            let w = &outcome.usage.windows[&window];
            let mut fields = w.report();
            fields["window"] = window.into();
            self.emit.emit("usage", "work", fields);
        }
        let stop = self
            .spec
            .work
            .agent
            .as_ref()
            .and_then(|a| a.usage_stop.as_ref());
        if outcome.usage_crossed.is_none() && outcome.stopped.is_none() {
            outcome.usage_crossed = stop.and_then(|stop| stop.crossed(&outcome.usage));
        }
    }

    fn work_checks(&mut self, deadline: Instant) -> Result<u8, Stop> {
        let checks = self.spec.work.checks.clone().expect("a checks step");
        let mut records: Vec<serde_json::Value> = Vec::new();
        let mut code = 0u8;
        for (index, check) in checks.iter().enumerate() {
            if self.interrupted() {
                self.run.interrupted = true;
                code = headless::EXIT_INTERRUPTED;
                break;
            }
            let (outcome, record) = self
                .run_check("work", index, check, deadline, 1)
                .map_err(|stop| Stop::new("work", stop.code, stop.message))?;
            let timed_out = outcome.timed_out;
            records.push(record);
            self.run.checks.push(outcome);
            if self.interrupted() {
                self.run.interrupted = true;
                code = headless::EXIT_INTERRUPTED;
                break;
            }
            if timed_out {
                code = headless::EXIT_TIMEOUT;
                break;
            }
        }
        write_json(
            &self.dir.join("checks.json"),
            &serde_json::Value::Array(records),
        );
        Ok(code)
    }

    /// Phase 7: remove, always, then prove the name is gone.
    fn remove(&mut self) -> Result<(), Stop> {
        if self.run.removed {
            return Ok(());
        }
        let at = Instant::now();
        self.emit.phase("remove", "start", 0, "");
        let fail = |m: String| Stop::new("remove", headless::EXIT_SANDBOX, m);
        let argv = sbx::rm_argv(&self.spec.name);
        let result = headless::rm_inner(&self.spec.name);
        self.emit.sbx(
            "remove",
            &argv,
            Some(if result.is_ok() { 0 } else { 1 }),
            ms(at),
        );
        if let Err(f) = result {
            // A sandbox that never got made fails to be removed too: then it is gone either way.
            if headless::find(&self.spec.name).ok().flatten().is_some() {
                let message = format!("could not remove {}: {}", self.spec.name, f.message);
                self.emit.phase("remove", "fail", ms(at), &message);
                return Err(fail(message));
            }
        }
        let t = Instant::now();
        let listed = sbx::list();
        self.emit.sbx(
            "remove",
            &["sbx".to_string(), "ls".into(), "--json".into()],
            Some(if listed.is_ok() { 0 } else { 1 }),
            ms(t),
        );
        match listed {
            Ok(entries) if entries.iter().any(|e| e.name == self.spec.name) => {
                let message = format!("{} still exists after sbx rm", self.spec.name);
                self.emit.phase("remove", "fail", ms(at), &message);
                Err(fail(message))
            }
            Ok(_) => {
                self.run.removed = true;
                self.run.ms.remove = ms(at);
                self.emit.phase("remove", "ok", ms(at), "");
                Ok(())
            }
            Err(e) => {
                let message = format!("cannot tell whether {} is gone: {e:#}", self.spec.name);
                self.emit.phase("remove", "fail", ms(at), &message);
                Err(fail(message))
            }
        }
    }

    /// Phase 8.
    fn report(&mut self, code: u8, failed: Option<&Stop>) {
        let work = match (&self.run.agent, self.spec.is_agent()) {
            (Some(agent), _) => serde_json::json!({
                "kind": "agent", "started": agent.started, "exit": agent.exit,
                "timed_out": agent.timed_out, "interrupted": agent.interrupted,
                "lines": agent.lines, "init_seen": agent.init_seen,
                "assistant_seen": agent.assistant_seen, "result_seen": agent.result_seen,
            }),
            (None, true) => serde_json::json!({"kind": "agent", "started": false}),
            (None, false) => serde_json::json!({
                "kind": "checks",
                "results": self.run.checks.iter().map(|c| c.report(false)).collect::<Vec<_>>(),
            }),
        };
        let mut doc = serde_json::json!({
            "protocol": self.spec.protocol,
            "name": self.run.name,
            "phase": failed.map_or("report", |s| s.phase),
            "ok": failed.is_none(),
            "exit": code,
            "error": failed.map(|s| s.message.clone()),
            "created_at": self.run.created_at,
            "finished_at": now_rfc3339(),
            "ms": self.run.ms,
            "proof_cached": self.run.proof_cached,
            "prewarm": self.prewarm,
            "work": work,
            "network": {"blocked": self.run.network.blocked, "foreign": self.run.network.foreign},
            "image": self.run.image,
            "sbx_version": sbx::version().unwrap_or_default(),
            "aisbx_version": crate::version(),
        });
        if self.spec.protocol >= 2 {
            doc["network"]["mode"] = self.spec.network.mode().into();
            let entries =
                |list: &[CheckOutcome]| list.iter().map(|c| c.report(true)).collect::<Vec<_>>();
            // Also when the step ended before the work: 0, as for a work without them.
            doc["ms"]["before"] = self.run.ms.before.unwrap_or(0).into();
            doc["ms"]["after"] = self.run.ms.after.unwrap_or(0).into();
            doc["work"]["before"] = entries(&self.run.before).into();
            doc["work"]["after"] = entries(&self.run.after).into();
            if !self.spec.is_agent() {
                doc["work"]["started"] = (!self.run.checks.is_empty()).into();
            }
            if let Some(kind) = failed.and_then(|s| s.kind) {
                doc["error_kind"] = kind.into();
            }
            if self.spec.is_agent() {
                let agent = self.run.agent.as_ref();
                doc["work"]["stopped"] = agent.and_then(|a| a.stopped).into();
                doc["work"]["usage"] = agent.map_or(serde_json::Value::Null, |a| a.usage.report());
                doc["work"]["usage_stop"] = match agent {
                    Some(a) if a.stopped == Some("usage") => {
                        let (window, threshold) = a.usage_crossed.expect("a usage stop");
                        let mut stop = a.usage.windows[window].report();
                        stop["window"] = window.into();
                        stop["threshold"] = threshold.into();
                        stop
                    }
                    _ => serde_json::Value::Null,
                };
            }
            if self.spec.kits_prebuilt {
                doc["kit_key"] = self.run.kit_key.clone().into();
            }
            let paths = &self.run.paths;
            doc["sandbox_paths"] = serde_json::json!({
                "workspace": paths.workspace,
                "mounts": paths.mounts.iter().map(|(host, target, ro)| serde_json::json!({
                    "path": host, "sandbox": target, "readonly": ro,
                })).collect::<Vec<_>>(),
            });
        }
        write_json(&self.dir.join("report.json"), &doc);
        self.emit.phase(
            "report",
            if failed.is_none() { "ok" } else { "fail" },
            self.run.ms.total,
            &failed.map(|s| s.message.clone()).unwrap_or_default(),
        );
    }
}

/// A check's `workdir` inside the sandbox: a relative one is below the workspace's sandbox
/// folder, an absolute host path is moved from the longest of `roots` (host folder, its sandbox
/// folder) that holds it to that folder's sandbox path. A path outside every root gets the path
/// [`sbx::sandbox_path`] gives it.
pub fn workdir_in_sandbox(roots: &[(PathBuf, String)], workspace: &str, workdir: &str) -> String {
    let dir = Path::new(workdir);
    if !dir.is_absolute() && !workdir.starts_with('/') {
        return join_workdir(workspace.to_string(), workdir);
    }
    let best = roots
        .iter()
        .filter(|(host, _)| dir.starts_with(host))
        .max_by_key(|(host, _)| host.components().count());
    match best {
        Some((host, target)) => {
            let rest: Vec<String> = dir
                .strip_prefix(host)
                .unwrap_or(Path::new(""))
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            match rest.is_empty() {
                true => target.clone(),
                false => join_workdir(target.trim_end_matches('/').to_string(), &rest.join("/")),
            }
        }
        None => sbx::sandbox_path(dir),
    }
}

/// The `sh` a check runs in: record the PID for [`sbx::headless_kill_argv`], then become the
/// command.
const CHECK_WRAPPER: &str = r#"d=$1; shift
umask 077 && mkdir -p "$d" && echo $$ > "$d/pid"
exec "$@""#;

/// Read a child's pipe to the end on a thread, keeping the first `limit` bytes and counting all.
fn collect<R: Read + Send + 'static>(
    mut reader: R,
    limit: usize,
) -> std::thread::JoinHandle<(Vec<u8>, usize)> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut total = 0usize;
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            total += n;
            let room = limit.saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        (kept, total)
    })
}

// --- doctor ----------------------------------------------------------------------------------------

/// `aisbx doctor --json`: one document, exit 0 whatever it says.
pub fn doctor_json() -> serde_json::Value {
    let mut problems: Vec<String> = Vec::new();
    let sbx_version = match sbx::version() {
        Ok(v) => Some(v),
        Err(e) => {
            problems.push(format!("sbx: {e:#}"));
            None
        }
    };
    let sbx_ok = sbx_version
        .as_deref()
        .is_some_and(sbx::meets_required_version);
    if sbx_version.is_some() && !sbx_ok {
        problems.push(format!(
            "sbx is older than {}, the version this aisbx needs",
            sbx::REQUIRED_VERSION
        ));
    }
    let signed_in = match crate::proc::command("sbx").args(["ls", "--json"]).output() {
        Ok(out) if out.status.success() => Some(true),
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            if text.contains("not signed in") {
                problems.push("not signed in to Docker: run `sbx login`".into());
                Some(false)
            } else {
                problems.push(format!("sbx ls failed: {}", text.trim()));
                None
            }
        }
        Err(_) => None,
    };
    let fallback = match sbx::global_policy_rules() {
        Ok(rules) => {
            let has = rules.iter().any(sbx::PolicyRule::is_fallback);
            if !has {
                problems.push(sbx::POLICY_INIT_HINT.to_string());
            }
            Some(has)
        }
        Err(_) => None,
    };
    let (kits, user_dirs, skipped) = match Catalog::load() {
        Ok(catalog) => {
            let names: Vec<serde_json::Value> = catalog
                .backends
                .iter()
                .map(|b| serde_json::json!({"name": b.kit.name, "kind": "backend", "source": if b.kit.user { "user" } else { "aisbx" }}))
                .chain(catalog.all_addons().map(|a| {
                    serde_json::json!({"name": a.kit.name, "kind": "addon", "source": if a.kit.user { "user" } else { "aisbx" }})
                }))
                .collect();
            (
                names,
                catalog.user_dirs.clone(),
                catalog.user_problems.clone(),
            )
        }
        Err(e) => {
            problems.push(format!("kits: {e:#}"));
            (Vec::new(), kits::user_kit_dirs(), Vec::new())
        }
    };
    for skip in &skipped {
        problems.push(format!("kit skipped: {skip}"));
    }
    let diagnosis = match sbx_version {
        Some(_) => diagnose_part(sbx::diagnose(), &mut problems),
        None => serde_json::Value::Null,
    };
    let daemon_log = match wants_daemon_log(&diagnosis, sbx_version.is_some()) {
        true => daemon_log_part(sbx::daemon_log(sbx::DAEMON_LOG_LINES)),
        false => serde_json::Value::Null,
    };
    let max = max_concurrent().map_err(|e| problems.push(e)).ok();
    serde_json::json!({
        "aisbx_version": crate::version(),
        "step_protocol": PROTOCOL,
        "sbx": {"version": sbx_version, "required": sbx::REQUIRED_VERSION, "ok": sbx_ok, "signed_in": signed_in},
        "sbx_diagnose": diagnosis,
        "daemon_log": daemon_log,
        "policy": {"fallback_rule": fallback},
        "kits": {"user_dirs": user_dirs, "found": kits, "skipped": skipped},
        "proofs_dir": proofs_dir(&state::state_dir()),
        "step_concurrency": {
            "max": max,
            "running": running_steps(&slots_dir(&state::state_dir())),
            "variable": MAX_CONCURRENT_VAR,
            "exit": EXIT_BUSY,
        },
        "ok": problems.is_empty(),
        "problems": problems,
    })
}

/// The `sbx_diagnose` part of the doctor's document: how many checks sbx ran and each that did
/// not pass or was skipped, by its stable id. A failed check is a problem too; a warning is not.
/// `null` when sbx gave no answer, which is a problem.
fn diagnose_part(
    diagnosis: anyhow::Result<sbx::Diagnosis>,
    problems: &mut Vec<String>,
) -> serde_json::Value {
    let diagnosis = match diagnosis {
        Ok(diagnosis) => diagnosis,
        Err(e) => {
            problems.push(format!("{e:#}"));
            return serde_json::Value::Null;
        }
    };
    let findings: Vec<serde_json::Value> = (diagnosis.checks.iter())
        .filter(|c| c.finding())
        .map(|c| {
            if c.failed() {
                let hint = match c.hint.trim() {
                    "" => String::new(),
                    hint => format!(" ({hint})"),
                };
                problems.push(format!(
                    "sbx diagnose: {} failed: {}{hint}",
                    c.id, c.message
                ));
            }
            serde_json::json!({"id": c.id, "status": c.status, "message": c.message, "hint": c.hint})
        })
        .collect();
    serde_json::json!({"checks": diagnosis.checks.len(), "findings": findings})
}

/// Whether the doctor shows the daemon's last log lines: when one of sbx's checks failed, or sbx
/// answered its version but no diagnosis (`diagnosis` is the `sbx_diagnose` part).
fn wants_daemon_log(diagnosis: &serde_json::Value, sbx_answered: bool) -> bool {
    match diagnosis["findings"].as_array() {
        Some(findings) => findings.iter().any(|f| f["status"] == "fail"),
        None => sbx_answered && diagnosis.is_null(),
    }
}

/// The `daemon_log` part of the doctor's document: `{"lines": [...]}`, sbx's own lines, or
/// `{"error": "..."}` when sbx could not give them.
fn daemon_log_part(lines: anyhow::Result<Vec<String>>) -> serde_json::Value {
    match lines {
        Ok(lines) => serde_json::json!({ "lines": lines }),
        Err(e) => serde_json::json!({ "error": format!("{e:#}") }),
    }
}

/// One line of the daemon's log, short: its time, level and message, then its error if it names
/// one. sbx writes JSON lines; any other line stays as it is.
fn daemon_log_line(line: &str) -> String {
    let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
        return line.to_string();
    };
    let Some(msg) = entry["msg"].as_str() else {
        return line.to_string();
    };
    let mut out = format!(
        "{} {} {msg}",
        entry["time"].as_str().unwrap_or(""),
        entry["level"].as_str().unwrap_or("")
    );
    for key in ["error", "err"] {
        if let Some(error) = entry[key].as_str() {
            out.push_str(&format!(" ({key}: {error})"));
        }
    }
    out.trim_start().to_string()
}

/// `aisbx doctor` without `--json`: one line per fact.
pub fn doctor_text(doc: &serde_json::Value) -> String {
    let mut lines = vec![
        format!(
            "aisbx {}  step protocol {}",
            doc["aisbx_version"].as_str().unwrap_or(""),
            doc["step_protocol"]
        ),
        format!(
            "sbx {}  (needs {}+): {}",
            doc["sbx"]["version"].as_str().unwrap_or("missing"),
            doc["sbx"]["required"].as_str().unwrap_or(""),
            if doc["sbx"]["ok"].as_bool().unwrap_or(false) {
                "ok"
            } else {
                "not ok"
            }
        ),
        format!(
            "signed in: {}",
            match doc["sbx"]["signed_in"].as_bool() {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            }
        ),
        format!(
            "deny-all fallback rule: {}",
            match doc["policy"]["fallback_rule"].as_bool() {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            }
        ),
    ];
    let findings = doc["sbx_diagnose"]["findings"].as_array();
    lines.push(match doc["sbx_diagnose"]["checks"].as_u64() {
        Some(checks) => format!(
            "sbx diagnose: {checks} checks, {} to look at",
            findings.map_or(0, Vec::len)
        ),
        None => "sbx diagnose: no answer".into(),
    });
    for finding in findings.into_iter().flatten() {
        let hint = match finding["hint"].as_str().unwrap_or("").trim() {
            "" => String::new(),
            hint => format!(" ({hint})"),
        };
        lines.push(format!(
            "sbx {} {}: {}{hint}",
            finding["status"].as_str().unwrap_or(""),
            finding["id"].as_str().unwrap_or(""),
            finding["message"].as_str().unwrap_or("")
        ));
    }
    let log = &doc["daemon_log"];
    if let Some(error) = log["error"].as_str() {
        lines.push(format!("sbx daemon log: not read ({error})"));
    }
    if let Some(log_lines) = log["lines"].as_array() {
        lines.push(format!("sbx daemon log, last {} lines:", log_lines.len()));
        for line in log_lines {
            lines.push(format!(
                "  {}",
                daemon_log_line(line.as_str().unwrap_or(""))
            ));
        }
    }
    let steps = &doc["step_concurrency"];
    if !steps.is_null() {
        lines.push(format!(
            "steps at once: at most {}, running {}",
            steps["max"], steps["running"]
        ));
    }
    for dir in doc["kits"]["user_dirs"].as_array().into_iter().flatten() {
        lines.push(format!("user kits: {}", dir.as_str().unwrap_or("")));
    }
    let found: Vec<String> = doc["kits"]["found"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|k| {
            format!(
                "{} ({})",
                k["name"].as_str().unwrap_or(""),
                k["source"].as_str().unwrap_or("")
            )
        })
        .collect();
    lines.push(format!("kits: {}", found.join(", ")));
    for set in doc["kit_images"].as_array().into_iter().flatten() {
        let kits: Vec<&str> = std::iter::once(&set["backend"])
            .chain(set["kits"].as_array().into_iter().flatten())
            .filter_map(|k| k.as_str())
            .collect();
        lines.push(format!(
            "kit images {}: {}",
            kits.join(", "),
            set["state"].as_str().unwrap_or("unknown")
        ));
    }
    for problem in doc["problems"].as_array().into_iter().flatten() {
        lines.push(format!("problem: {}", problem.as_str().unwrap_or("")));
    }
    lines.push(if doc["ok"].as_bool().unwrap_or(false) {
        "ok".into()
    } else {
        "not ok".into()
    });
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::EXIT_USAGE;
    use std::process::Command;

    #[test]
    fn a_check_workdir_is_a_folder_inside_the_sandbox() {
        assert_eq!(check_workdir(Path::new("/w"), ""), "/w");
        assert_eq!(check_workdir(Path::new("/w"), "app"), "/w/app");
        assert_eq!(check_workdir(Path::new("/w"), "web/src/./"), "/w/web/src");
        #[cfg(windows)]
        {
            assert_eq!(
                check_workdir(Path::new(r"C:\Users\me\source"), "pwr-webclient/sub"),
                "/c/Users/me/source/pwr-webclient/sub"
            );
            assert_eq!(
                check_workdir(Path::new(r"\\?\C:\Users\me\source"), "app"),
                "/c/Users/me/source/app"
            );
        }
    }

    const SPEC: &str = r#"{"protocol": 1, "name": "sf-1", "backend": "claude-anthropic", "kits": ["jdk25"],
      "workspace": "/w", "mounts": [{"path": "/w/node_modules", "readonly": true}],
      "allow_hosts": ["api.anthropic.com"], "probe_hosts": ["github.com", "example.com"],
      "work": {"agent": {"prompt_file": "p.md", "model": "haiku", "max_turns": 3, "args": ["--tools", "Read"]}},
      "timeout_seconds": 60}"#;

    #[test]
    fn a_spec_parses_with_its_defaults() {
        let spec = Spec::parse(SPEC).unwrap();
        assert_eq!(spec.protocol, 1);
        assert_eq!(spec.network, Network::Hosts);
        assert_eq!(spec.kits, ["jdk25"]);
        assert!(spec.mounts[0].readonly);
        assert_eq!(spec.work.agent.as_ref().unwrap().max_turns, 3);
        assert!(spec.is_agent());
    }

    #[test]
    fn a_protocol_2_agent_step_loads_no_local_settings() {
        let spec = Spec::parse(SPEC).unwrap();
        let agent = spec.work.agent.as_ref().unwrap();
        let v1 = agent_flags(1, "claude-anthropic", agent);
        assert_eq!(v1, strings(&["--max-turns", "3", "--tools", "Read"]));
        let v2 = agent_flags(2, "claude-anthropic", agent);
        let want = ["--max-turns", "3", "--setting-sources", "user,project"];
        assert_eq!(v2, strings(&[&want[..], &["--tools", "Read"]].concat()));
        assert_eq!(
            agent_flags(2, "codex", agent),
            strings(&["--tools", "Read"])
        );

        let v2 = SPEC.replacen("\"protocol\": 1", "\"protocol\": 2", 1);
        let with = |args: &str| v2.replacen(r#"["--tools", "Read"]"#, args, 1);
        for ok in [
            r#"["--setting-sources", "user,project"]"#,
            r#"["--setting-sources=project"]"#,
            r#"["--tools", "local"]"#,
        ] {
            assert!(Spec::parse(&with(ok)).is_ok(), "{ok}");
        }
        for bad in [
            r#"["--setting-sources", "user,project,local"]"#,
            r#"["--setting-sources=local"]"#,
            r#"["--setting-sources", "user,project", "--setting-sources", "user, local"]"#,
        ] {
            let err = Spec::parse(&with(bad)).unwrap_err();
            assert!(err.contains("must not name local"), "{bad}: {err}");
        }
        // protocol 1 runs as it did: its args are not read
        let v1 = SPEC.replacen(
            r#"["--tools", "Read"]"#,
            r#"["--setting-sources=local"]"#,
            1,
        );
        assert!(Spec::parse(&v1).is_ok());
    }

    #[test]
    fn unknown_and_bad_fields_are_refused() {
        let bad = SPEC.replacen("\"kits\"", "\"kit\"", 1);
        assert!(Spec::parse(&bad).unwrap_err().contains("not a step spec"));
        let wrong = SPEC.replacen("\"protocol\": 1", "\"protocol\": 3", 1);
        assert!(Spec::parse(&wrong).unwrap_err().contains("protocol 3"));
        let both = SPEC.replacen(
            "\"work\": {",
            "\"work\": {\"checks\": [{\"workdir\": \"\", \"argv\": [\"true\"]}], ",
            1,
        );
        assert!(Spec::parse(&both).unwrap_err().contains("both"));
        let none = SPEC.replacen("\"timeout_seconds\": 60", "\"timeout_seconds\": 0", 1);
        assert!(Spec::parse(&none).unwrap_err().contains("timeout_seconds"));
        let name = SPEC.replacen("\"sf-1\"", "\"Bad Name\"", 1);
        assert!(Spec::parse(&name).unwrap_err().contains("not an sbx name"));
    }

    #[test]
    fn a_checks_spec_needs_relative_workdirs() {
        let checks = r#"{"protocol": 1, "name": "c-1", "backend": "claude-anthropic", "workspace": "/w",
          "network": false, "work": {"checks": [{"workdir": "app", "argv": ["npm", "test"], "env": {"CI": "1"}}]},
          "timeout_seconds": 5}"#;
        let spec = Spec::parse(checks).unwrap();
        assert!(spec.network == Network::Off && !spec.is_agent());
        let abs = checks.replacen("\"app\"", "\"/app\"", 1);
        assert!(Spec::parse(&abs).unwrap_err().contains("relative"));
        let empty = checks.replacen("[\"npm\", \"test\"]", "[]", 1);
        assert!(Spec::parse(&empty).unwrap_err().contains("argv is empty"));
    }

    const FIXED: &str = r#"{"protocol": 2, "name": "sf-2", "backend": "claude-anthropic", "workspace": "/w",
      "mounts": [{"path": "/second"}],
      "work": {"agent": {"prompt_file": "p.md", "model": "haiku", "max_turns": 3},
               "before": [{"workdir": "", "argv": ["git", "status"]}],
               "after": [{"workdir": "/second/repo", "argv": ["git", "bundle"]}, {"workdir": "app", "argv": ["true"]}]},
      "timeout_seconds": 600}"#;

    #[test]
    fn before_and_after_are_protocol_2() {
        let spec = Spec::parse(FIXED).unwrap();
        assert_eq!(spec.protocol, PROTOCOL);
        assert_eq!(spec.work.before.len(), 1);
        assert_eq!(spec.work.after.len(), 2);
        assert_eq!(
            spec.after_reserve(),
            Duration::from_secs(AFTER_RESERVE_SECONDS)
        );
        let old = FIXED.replacen("\"protocol\": 2", "\"protocol\": 1", 1);
        assert!(Spec::parse(&old).unwrap_err().contains("need protocol 2"));
        // A protocol 1 spec is a protocol 1 spec still, and runs as it did.
        assert_eq!(Spec::parse(SPEC).unwrap().after_reserve(), Duration::ZERO);
        let v2 = SPEC.replacen("\"protocol\": 1", "\"protocol\": 2", 1);
        assert_eq!(Spec::parse(&v2).unwrap().protocol, 2);
    }

    #[test]
    fn the_after_reserve_must_leave_the_agent_time() {
        let reserve = |r: &str, t: &str| {
            FIXED
                .replacen(
                    "\"timeout_seconds\": 600",
                    &format!("\"timeout_seconds\": {t}"),
                    1,
                )
                .replacen(
                    "\"work\": {",
                    &format!("\"work\": {{\"after_reserve_seconds\": {r}, "),
                    1,
                )
        };
        assert_eq!(
            Spec::parse(&reserve("30", "60")).unwrap().after_reserve(),
            Duration::from_secs(30)
        );
        assert!(Spec::parse(&reserve("0", "1")).is_ok());
        assert!(Spec::parse(&reserve("60", "60"))
            .unwrap_err()
            .contains("less than timeout_seconds"));
        // The default reserve of 60 s needs more than 60 s.
        let short = FIXED.replacen("\"timeout_seconds\": 600", "\"timeout_seconds\": 60", 1);
        assert!(Spec::parse(&short).is_err());
        let lone = SPEC
            .replacen("\"protocol\": 1", "\"protocol\": 2", 1)
            .replacen(
                "\"work\": {",
                "\"work\": {\"after_reserve_seconds\": 5, ",
                1,
            );
        assert!(Spec::parse(&lone).unwrap_err().contains("needs work.after"));
    }

    #[test]
    fn a_protocol_2_workdir_may_name_a_mount_but_nothing_outside() {
        let outside = FIXED.replacen("/second/repo", "/elsewhere", 1);
        assert!(Spec::parse(&outside)
            .unwrap_err()
            .contains("work.after[0].workdir"));
        let up = FIXED.replacen("/second/repo", "/second/../etc", 1);
        assert!(Spec::parse(&up).is_err());
        let in_ws = FIXED.replacen("/second/repo", "/w/app", 1);
        assert!(Spec::parse(&in_ws).is_ok());
        let prefix = FIXED.replacen("/second/repo", "/secondary", 1);
        assert!(Spec::parse(&prefix).is_err());
        let checks = r#"{"protocol": 1, "name": "c-1", "backend": "claude-anthropic", "workspace": "/w",
          "network": false, "work": {"checks": [{"workdir": "/w/app", "argv": ["true"]}]}, "timeout_seconds": 5}"#;
        assert!(Spec::parse(checks).unwrap_err().contains("relative"));
        let v2 = checks.replacen("\"protocol\": 1", "\"protocol\": 2", 1);
        assert!(Spec::parse(&v2).is_ok());
    }

    #[test]
    fn workdirs_move_to_the_sandbox_paths() {
        let roots = vec![
            (PathBuf::from("/w"), "/w".to_string()),
            (PathBuf::from("/w/sub"), "/mnt/sub".to_string()),
            (PathBuf::from("/second"), "/sandbox/second/".to_string()),
        ];
        assert_eq!(workdir_in_sandbox(&roots, "/w", ""), "/w");
        assert_eq!(workdir_in_sandbox(&roots, "/w", "app/x"), "/w/app/x");
        assert_eq!(workdir_in_sandbox(&roots, "/w", "/w/app"), "/w/app");
        assert_eq!(
            workdir_in_sandbox(&roots, "/w", "/w/sub/a/b"),
            "/mnt/sub/a/b"
        );
        assert_eq!(
            workdir_in_sandbox(&roots, "/w", "/second"),
            "/sandbox/second/"
        );
        assert_eq!(
            workdir_in_sandbox(&roots, "/w", "/second/r"),
            "/sandbox/second/r"
        );
        assert_eq!(workdir_in_sandbox(&roots, "/w", "/other"), "/other");
        assert_eq!(workdir_in_sandbox(&roots, "/w", "web/src/./"), "/w/web/src");
        #[cfg(windows)]
        {
            let roots = vec![
                (PathBuf::from(r"C:\Users\me\w"), "/c/Users/me/w".to_string()),
                (PathBuf::from(r"D:\second"), "/d/second".to_string()),
            ];
            let ws = "/c/Users/me/w";
            assert_eq!(workdir_in_sandbox(&roots, ws, "app"), "/c/Users/me/w/app");
            assert_eq!(
                workdir_in_sandbox(&roots, ws, r"D:\second\repo\sub"),
                "/d/second/repo/sub"
            );
            assert_eq!(workdir_in_sandbox(&roots, ws, r"E:\x"), "/e/x");
        }
    }

    #[test]
    fn denies_close_what_the_kits_open_except_the_allowed_hosts() {
        let kit = strings(&[
            "api.anthropic.com",
            "claude.ai",
            "downloads.claude.ai",
            "claude.ai",
        ]);
        let out = denies(&kit, &strings(&["api.anthropic.com:443"]), true).unwrap();
        assert_eq!(
            out,
            strings(&["claude.ai", "downloads.claude.ai", "api.anthropic.com:80"])
        );
        assert_eq!(denies(&kit, &[], false).unwrap(), strings(&["**"]));
        let wild = strings(&["*.example.com"]);
        assert!(denies(&wild, &strings(&["api.anthropic.com"]), true).is_err());
        assert_eq!(
            denies(&wild, &[], true).unwrap(),
            strings(&["*.example.com"])
        );
    }

    const OPEN: &str = r#"{"protocol": 2, "name": "sf-open", "backend": "claude-anthropic", "workspace": "/w",
      "network": "open", "deny_hosts": ["github.com", "api.github.com", "*.githubusercontent.com", "git.example.org:8443"],
      "host_ports": [8080],
      "work": {"agent": {"prompt_file": "p.md", "model": "haiku", "max_turns": 3, "args": ["--tools", "Read,WebFetch,WebSearch"]}},
      "timeout_seconds": 60}"#;

    #[test]
    fn an_open_spec_parses_and_writes_back_the_same() {
        let spec = Spec::parse(OPEN).unwrap();
        assert_eq!(spec.network, Network::Open);
        assert_eq!(spec.network.mode(), "open");
        let doc = serde_json::to_value(&spec).unwrap();
        assert_eq!(doc["network"], "open");
        assert_eq!(doc["deny_hosts"].as_array().unwrap().len(), 4);
        assert!(doc.get("open_probe").is_none());
        // `true` and `false` write back as they were, so a protocol 1 spec's digest stays.
        let closed = serde_json::to_value(Spec::parse(SPEC).unwrap()).unwrap();
        assert_eq!(closed["network"], true);
        assert!(closed.get("deny_hosts").is_none() && closed.get("host_ports").is_none());
        let off = SPEC.replacen(
            "\"timeout_seconds\"",
            "\"network\": false, \"timeout_seconds\"",
            1,
        );
        assert_eq!(
            serde_json::to_value(Spec::parse(&off).unwrap()).unwrap()["network"],
            false
        );
        let bad = OPEN.replacen("\"open\"", "\"wide\"", 1);
        assert!(Spec::parse(&bad)
            .unwrap_err()
            .contains("true, false or \"open\""));
    }

    #[test]
    fn an_open_spec_is_refused_with_allow_hosts_in_protocol_1_or_with_bad_fields() {
        let err = |text: &str| Spec::parse(text).unwrap_err();
        let listed = OPEN.replacen(
            "\"network\"",
            "\"allow_hosts\": [\"api.anthropic.com\"], \"network\"",
            1,
        );
        assert!(err(&listed).contains("allow_hosts must be empty"));
        let v1 = OPEN.replacen("\"protocol\": 2", "\"protocol\": 1", 1);
        assert!(err(&v1).contains("needs protocol 2"));
        for field in [
            r#""deny_hosts": ["github.com"]"#,
            r#""open_probe": "example.org""#,
            r#""host_ports": [22]"#,
        ] {
            let closed = SPEC.replacen("\"work\"", &format!("{field}, \"work\""), 1);
            assert!(err(&closed).contains("needs network \"open\""), "{field}");
        }
        for bad in [
            "https://github.com",
            "git hub.com",
            "*",
            "**",
            "*.com",
            "a.*.b",
            "x:99999",
            "",
        ] {
            let text = OPEN.replacen("\"github.com\"", &format!("{bad:?}"), 1);
            assert!(err(&text).contains("deny_hosts"), "{bad}");
        }
        let probe = |p: &str| {
            OPEN.replacen(
                "\"network\"",
                &format!("\"open_probe\": {p:?}, \"network\""),
                1,
            )
        };
        assert!(Spec::parse(&probe("example.org:443")).is_ok());
        assert!(err(&probe("*.example.org")).contains("pattern"));
        assert!(err(&probe("169.254.169.254:80")).contains("local network"));
        assert!(err(&probe("raw.githubusercontent.com")).contains("in deny_hosts"));
        let zero = OPEN.replacen("[8080]", "[0]", 1);
        assert!(err(&zero).contains("host_ports"));
    }

    #[test]
    fn web_tools_need_an_open_step() {
        assert_eq!(
            web_tool(&strings(&["--tools", "Read,WebFetch"])).as_deref(),
            Some("WebFetch")
        );
        assert_eq!(
            web_tool(&strings(&["--allowedTools=WebSearch"])).as_deref(),
            Some("WebSearch")
        );
        assert_eq!(
            web_tool(&strings(&[
                "--allowedTools",
                "Read",
                "WebFetch(domain:x.org)"
            ]))
            .as_deref(),
            Some("WebFetch(domain:x.org)")
        );
        assert_eq!(
            web_tool(&strings(&[
                "--disallowedTools",
                "WebFetch,WebSearch",
                "--tools",
                "Read"
            ])),
            None
        );
        assert_eq!(web_tool(&strings(&["--tools", "Read"])), None);
        let closed = SPEC
            .replacen("\"protocol\": 1", "\"protocol\": 2", 1)
            .replacen(
                r#"["--tools", "Read"]"#,
                r#"["--tools", "Read,WebFetch"]"#,
                1,
            );
        assert!(Spec::parse(&closed)
            .unwrap_err()
            .contains("WebFetch needs network \"open\""));
        // protocol 1 runs as it did
        let v1 = SPEC.replacen(r#"["--tools", "Read"]"#, r#"["--tools", "WebFetch"]"#, 1);
        assert!(Spec::parse(&v1).is_ok());
    }

    #[test]
    fn deny_patterns_match_one_or_more_labels_and_name_a_host_to_probe() {
        let p = |t: &str| deny_pattern(t).unwrap();
        assert!(p("GitHub.com").matches("github.com", 443));
        assert!(!p("github.com").matches("api.github.com", 443));
        let one = p("*.githubusercontent.com");
        assert!(one.matches("raw.githubusercontent.com", 443));
        assert!(!one.matches("a.b.githubusercontent.com", 443));
        assert!(!one.matches("githubusercontent.com", 443));
        assert!(p("**.example.com").matches("a.b.example.com", 80));
        assert!(!p("git.example.org:8443").matches("git.example.org", 443));
        assert_eq!(one.instance(), "aisbx-probe.githubusercontent.com:443");
        assert_eq!(p("git.example.org:8443").instance(), "git.example.org:8443");
        assert_eq!(p("10.1.2.3").instance(), "10.1.2.3:443");
    }

    #[test]
    fn an_open_step_denies_its_list_and_the_local_network_and_keeps_the_kits_hosts() {
        let kit = strings(&["api.anthropic.com", "claude.ai"]);
        let out = open_denies(&kit, &strings(&["GitHub.com", "github.com"])).unwrap();
        assert_eq!(out[0], "github.com");
        assert_eq!(out.len(), 1 + OPEN_DENIES.len());
        assert!(!out.iter().any(|d| d.contains("anthropic") || d == "**"));
        for local in [
            "localhost",
            "host.docker.internal",
            "10.0.0.0/8",
            "169.254.0.0/16",
            "**:80",
        ] {
            assert!(out.iter().any(|d| d == local), "{local}");
        }
        assert!(open_denies(&strings(&["localhost:1234"]), &[]).is_err());
    }

    #[test]
    fn an_open_proof_reaches_one_host_and_nothing_local_or_denied() {
        let spec = Spec::parse(OPEN).unwrap();
        let out: Vec<String> = spec
            .probes()
            .iter()
            .map(|p| format!("{} {} {}", p.protocol, p.target, p.must_allow))
            .collect();
        assert_eq!(
            out.iter()
                .filter(|p| p.ends_with("true"))
                .collect::<Vec<_>>(),
            ["tcp example.com:443 true"]
        );
        for want in [
            "tcp example.com:80 false",
            "udp example.com:443 false",
            "tcp github.com:443 false",
            "tcp aisbx-probe.githubusercontent.com:443 false",
            "tcp git.example.org:8443 false",
            "tcp host.docker.internal:443 false",
            "tcp host.docker.internal:8080 false",
            "tcp localhost:8080 false",
            "tcp 10.0.0.1:443 false",
            "tcp 169.254.169.254:80 false",
            "tcp 169.254.169.254:443 false",
        ] {
            assert!(out.iter().any(|p| p == want), "{want}: {out:?}");
        }
    }

    const ALONE_VAR: &str = "AISBX_TEST_ALONE";

    fn run_alone(test: &str) {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1", "--nocapture"])
            .env(ALONE_VAR, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
    }

    #[test]
    fn slots_limit_the_steps_at_once_and_free_when_a_step_ends() {
        if std::env::var_os(ALONE_VAR).is_none() {
            return run_alone(
                "step::tests::slots_limit_the_steps_at_once_and_free_when_a_step_ends",
            );
        }
        let dir = std::env::temp_dir().join(format!("aisbx-slots-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let a = take_slot(&dir, 2).unwrap().expect("a free slot");
        let b = take_slot(&dir, 2).unwrap().expect("a second slot");
        assert!(take_slot(&dir, 2).unwrap().is_none());
        assert_eq!(running_steps(&dir), 2);
        // A lower limit counts every held slot, whatever its number.
        drop(a);
        assert!(take_slot(&dir, 1).unwrap().is_none());
        let c = take_slot(&dir, 2).unwrap().expect("the freed slot");
        assert!(dir.join("0.lock").exists());
        drop((b, c));
        assert_eq!(running_steps(&dir), 0);
        // Many at the same instant: exactly the limit get one.
        let taken: Vec<Option<File>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| take_slot(&dir, 3).unwrap()))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(taken.iter().filter(|t| t.is_some()).count(), 3);
        drop(taken);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_writers_of_one_proof_leave_valid_json() {
        let dir = std::env::temp_dir().join(format!("aisbx-proof-race-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let green = vec![ProbeResult {
            protocol: "tcp".into(),
            target: "a:443".into(),
            must_allow: true,
            allowed: true,
            detail: "x".repeat(4096),
        }];
        std::thread::scope(|scope| {
            for i in 0..4 {
                let (dir, green) = (&dir, &green);
                scope.spawn(move || {
                    for n in 0..20 {
                        write_cached_proof(dir, "k", green, 1_000 + i * 100 + n);
                        if let Ok(text) = fs::read_to_string(dir.join("k.json")) {
                            serde_json::from_str::<CachedProof>(&text).expect("a whole file");
                        }
                    }
                });
            }
        });
        assert!(read_cached_proof(&dir, "k", 1_400).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_of_strips_scheme_port_and_path() {
        assert_eq!(host_of("API.Example.com:443"), "api.example.com");
        assert_eq!(host_of("https://a.b/c"), "a.b");
        assert_eq!(host_of("a.b"), "a.b");
        assert_eq!(host_of("**"), "**");
    }

    #[test]
    fn probes_cover_allowed_hosts_three_ways_and_probe_hosts_once() {
        let out = probes(
            &strings(&["api.anthropic.com"]),
            &strings(&["github.com", "api.anthropic.com"]),
            true,
        );
        let names: Vec<String> = out
            .iter()
            .map(|p| format!("{} {} {}", p.protocol, p.target, p.must_allow))
            .collect();
        assert_eq!(
            names,
            [
                "tcp api.anthropic.com:443 true",
                "tcp api.anthropic.com:80 false",
                "udp api.anthropic.com:443 false",
                "tcp github.com:443 false"
            ]
        );
        let offline = probes(&strings(&["api.anthropic.com"]), &[], false);
        assert!(offline.iter().all(|p| !p.must_allow));
    }

    fn rule(scope: &str, decision: &str, resources: &[&str]) -> sbx::PolicyRule {
        sbx::PolicyRule {
            scope: scope.into(),
            decision: decision.into(),
            resource_type: "network".into(),
            resources: strings(resources),
            ..Default::default()
        }
    }

    #[test]
    fn the_proof_key_depends_on_rules_probes_and_network_but_not_on_order() {
        let a = [
            rule("sandbox:x", "allow", &["a", "b"]),
            rule("global", "deny", &["**"]),
        ];
        let b = [
            rule("global", "deny", &["**"]),
            rule("sandbox:x", "allow", &["b", "a"]),
        ];
        let probes = probes(&strings(&["a"]), &[], true);
        let key = |rules: &[sbx::PolicyRule], probes: &[Probe], network| {
            proof_key(rules, probes, network, &[])
        };
        assert_eq!(
            key(&a, &probes, Network::Hosts),
            key(&b, &probes, Network::Hosts)
        );
        assert_ne!(
            key(&a, &probes, Network::Hosts),
            key(&a, &probes, Network::Off)
        );
        let more = probes_with(&["a"], &["c"]);
        assert_ne!(
            key(&a, &probes, Network::Hosts),
            key(&a, &more, Network::Hosts)
        );
        let mut fs = rule("sandbox:x", "allow", &["a"]);
        fs.resource_type = "filesystem:read".into();
        assert_eq!(
            key(&[fs], &probes, Network::Hosts),
            key(&[], &probes, Network::Hosts)
        );
        // Another sandbox with the same rules has the same key: steps share proofs.
        let other = [
            rule("sandbox:y", "allow", &["a", "b"]),
            rule("global", "deny", &["**"]),
        ];
        assert_eq!(
            key(&a, &probes, Network::Hosts),
            key(&other, &probes, Network::Hosts)
        );
        // An open step never shares a closed step's proof, nor one with other denies.
        assert_ne!(
            key(&a, &probes, Network::Hosts),
            key(&a, &probes, Network::Open)
        );
        assert_ne!(
            proof_key(&a, &probes, Network::Open, &strings(&["github.com"])),
            key(&a, &probes, Network::Open)
        );
    }

    fn probes_with(allow: &[&str], probe: &[&str]) -> Vec<Probe> {
        probes(&strings(allow), &strings(probe), true)
    }

    #[test]
    fn a_cached_proof_is_reused_only_while_fresh_and_green() {
        let dir = std::env::temp_dir().join(format!("aisbx-proofs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let green = vec![ProbeResult {
            protocol: "tcp".into(),
            target: "a:443".into(),
            must_allow: true,
            allowed: true,
            detail: String::new(),
        }];
        write_cached_proof(&dir, "k", &green, 1_000);
        assert_eq!(
            read_cached_proof(&dir, "k", 1_000 + 60),
            Some(green.clone())
        );
        assert!(read_cached_proof(&dir, "k", 1_000 + PROOF_TTL.as_secs()).is_none());
        assert!(read_cached_proof(&dir, "other", 1_000).is_none());
        let red = vec![ProbeResult {
            allowed: false,
            ..green[0].clone()
        }];
        write_cached_proof(&dir, "r", &red, 1_000);
        assert!(read_cached_proof(&dir, "r", 1_000).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn events_carry_the_four_fixed_fields_and_count_up() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let mut emit = Emitter::into_buffer(Arc::clone(&buffer));
        emit.phase("create", "start", 0, "");
        emit.sbx("create", &strings(&["sbx", "create"]), Some(0), 12);
        emit.emit(
            "agent",
            "work",
            serde_json::json!({"line": {"type": "result"}}),
        );
        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        for (i, line) in lines.iter().enumerate() {
            assert_eq!(line["seq"], i as u64 + 1);
            assert!(line["t"].as_str().unwrap().ends_with('Z'));
            assert!(line["kind"].is_string() && line["phase"].is_string());
        }
        assert_eq!(lines[0]["kind"], "phase");
        assert_eq!(lines[0]["status"], "start");
        assert_eq!(lines[1]["argv"], serde_json::json!(["sbx", "create"]));
        assert_eq!(lines[1]["ms"], 12);
        assert_eq!(lines[2]["line"]["type"], "result");
    }

    #[test]
    fn timestamps_are_rfc3339_utc_with_milliseconds() {
        assert_eq!(rfc3339_ms(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339_ms(951_782_400, 7), "2000-02-29T00:00:00.007Z");
        assert_eq!(rfc3339_ms(1_762_851_123, 456), "2025-11-11T08:52:03.456Z");
        let now = now_rfc3339();
        assert!(state::parse_rfc3339(&now).is_some(), "{now}");
    }

    fn log(allowed: &[(&str, u64)], blocked: &[(&str, u64)]) -> sbx::PolicyLog {
        let host = |(h, c): &(&str, u64)| sbx::LogHost {
            host: (*h).into(),
            count: *c,
            ..Default::default()
        };
        sbx::PolicyLog {
            allowed: allowed.iter().map(host).collect(),
            blocked: blocked.iter().map(host).collect(),
        }
    }

    #[test]
    fn a_log_keeps_only_the_sandboxs_own_traffic() {
        let mut log: sbx::PolicyLog = serde_json::from_str(
            r#"{"allowed": [{"sandbox_id": "a", "host": "example.com:443", "count": 1},
                            {"sandbox_id": "b", "host": "example.org:443", "count": 1},
                            {"host": "old.example:443", "count": 1}],
                "blocked": [{"sandbox_id": "b", "host": "github.com:443", "count": 2}]}"#,
        )
        .unwrap();
        assert_eq!(keep_own_traffic(&mut log, "a", None), 2);
        let hosts: Vec<&str> = log.allowed.iter().map(|h| h.host.as_str()).collect();
        assert_eq!(hosts, ["example.com:443", "old.example:443"]);
        assert!(log.blocked.is_empty());
    }

    #[test]
    fn a_log_leaves_out_what_an_earlier_sandbox_of_the_name_saw() {
        let mut log: sbx::PolicyLog = serde_json::from_str(
            r#"{"allowed": [{"sandbox_id": "a", "host": "old.example:443", "count": 4,
                             "last_seen": "2026-10-17T23:00:46.33636+02:00"},
                            {"sandbox_id": "a", "host": "new.example:443", "count": 1,
                             "last_seen": "2026-10-17T23:00:50+02:00"},
                            {"sandbox_id": "a", "host": "odd.example:443", "count": 1,
                             "last_seen": "yesterday"}],
                "blocked": [{"sandbox_id": "a", "host": "github.com:443", "count": 2,
                             "last_seen": "2026-10-17T21:00:49.9Z"}]}"#,
        )
        .unwrap();
        let since = state::parse_rfc3339("2026-10-17T21:00:48.120Z");
        assert_eq!(keep_own_traffic(&mut log, "a", since), 1);
        let hosts: Vec<&str> = log.allowed.iter().map(|h| h.host.as_str()).collect();
        assert_eq!(hosts, ["new.example:443", "odd.example:443"]);
        assert_eq!(log.blocked.len(), 1);
        assert_eq!(
            log_epoch("2026-10-17T16:00:50-05:00"),
            log_epoch("2026-10-17T21:00:50Z")
        );
    }

    #[test]
    fn the_network_judgement_counts_only_new_traffic() {
        let before = log(
            &[("api.anthropic.com:443", 2)],
            &[("ports.ubuntu.com:443", 1)],
        );
        let after = log(
            &[("api.anthropic.com:443", 9), ("telemetry.example:443", 1)],
            &[("ports.ubuntu.com:443", 1), ("github.com:443", 1)],
        );
        let (blocked, foreign) = judge_network(&before, &after, &strings(&["api.anthropic.com"]));
        assert_eq!(blocked, strings(&["github.com:443"]));
        assert_eq!(foreign, strings(&["telemetry.example:443"]));
        let (none, no_foreign) = judge_network(&after, &after, &strings(&["api.anthropic.com"]));
        assert!(none.is_empty() && no_foreign.is_empty());
    }

    #[test]
    fn the_subcommands_and_help_name_step_and_doctor() {
        assert!(headless::is_subcommand("step"));
        assert!(headless::is_subcommand("doctor"));
        assert!(headless::HELP.contains("aisbx step --spec FILE --dir DIR"));
        assert!(headless::HELP.contains("aisbx doctor [--json]"));
        assert_eq!(main(&strings(&["--protocol"])).unwrap(), 0);
        assert_eq!(
            main(&strings(&["--dir", "x"])).unwrap_err().code,
            EXIT_USAGE
        );
        assert_eq!(
            main(&strings(&["--spec", "/nowhere.json", "--dir", "x"]))
                .unwrap_err()
                .code,
            EXIT_USAGE
        );
    }

    #[test]
    fn doctor_text_lists_the_facts_and_problems() {
        let doc = serde_json::json!({
            "aisbx_version": "0.51.0.3", "step_protocol": 1,
            "sbx": {"version": "v0.51.0", "required": "0.51.0", "ok": true, "signed_in": false},
            "sbx_diagnose": {"checks": 20, "findings": [
                {"id": "disk-space", "status": "warn", "message": "1.2GiB free", "hint": ""},
            ]},
            "policy": {"fallback_rule": true},
            "kits": {"user_dirs": ["/u/kits"], "found": [{"name": "claude-anthropic", "source": "aisbx"}], "skipped": []},
            "step_concurrency": {"max": 8, "running": 2},
            "ok": false, "problems": ["not signed in to Docker: run `sbx login`"],
        });
        let text = doctor_text(&doc);
        assert!(text.contains("aisbx 0.51.0.3  step protocol 1"));
        assert!(text.contains("signed in: no"));
        assert!(text.contains("sbx diagnose: 20 checks, 1 to look at"));
        assert!(
            text.contains("sbx warn disk-space: 1.2GiB free\n"),
            "{text}"
        );
        assert!(
            text.contains("\nsteps at once: at most 8, running 2\n"),
            "{text}"
        );
        assert!(text.contains("user kits: /u/kits"));
        assert!(text.contains("kits: claude-anthropic (aisbx)"));
        assert!(text.ends_with("not ok"));
        let unanswered = serde_json::json!({"sbx_diagnose": null, "problems": []});
        assert!(doctor_text(&unanswered).contains("sbx diagnose: no answer"));
    }

    #[test]
    fn doctor_reports_sbxs_own_checks_by_id_and_only_a_failure_is_a_problem() {
        let check = |id: &str, status: &str, hint: &str| sbx::DiagnoseCheck {
            id: id.into(),
            name: format!("{id} shown"),
            status: status.into(),
            message: format!("{id} says so"),
            hint: hint.into(),
        };
        let diagnosis = sbx::Diagnosis {
            checks: vec![
                check("cli-binary", "pass", ""),
                check("zfs-offset-sync", "skip", ""),
                check("disk-space", "warn", ""),
                check("daemon", "fail", "run sbx daemon start"),
            ],
        };
        let mut problems = Vec::new();
        let part = diagnose_part(Ok(diagnosis), &mut problems);
        assert_eq!(part["checks"], 4);
        let ids: Vec<&str> = (part["findings"].as_array().unwrap().iter())
            .map(|f| f["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["disk-space", "daemon"]);
        assert!(
            !part.to_string().contains("shown"),
            "the display name can change between releases, so it stays out"
        );
        assert_eq!(
            problems,
            ["sbx diagnose: daemon failed: daemon says so (run sbx daemon start)"]
        );
        let mut problems = Vec::new();
        let none = diagnose_part(
            Err(anyhow::anyhow!("sbx diagnose said nothing usable")),
            &mut problems,
        );
        assert!(none.is_null());
        assert_eq!(problems, ["sbx diagnose said nothing usable"]);
    }

    #[test]
    fn the_doctor_shows_the_daemon_log_when_a_check_fails_or_sbx_gave_no_diagnosis() {
        let findings = |status: &str| serde_json::json!({"checks": 20, "findings": [{"id": "daemon", "status": status}]});
        assert!(wants_daemon_log(&findings("fail"), true));
        assert!(
            !wants_daemon_log(&findings("warn"), true),
            "a warning is no failure"
        );
        assert!(!wants_daemon_log(
            &serde_json::json!({"checks": 20, "findings": []}),
            true
        ));
        assert!(
            wants_daemon_log(&serde_json::Value::Null, true),
            "sbx gave no diagnosis"
        );
        assert!(
            !wants_daemon_log(&serde_json::Value::Null, false),
            "no sbx: no log to ask"
        );

        let lines = vec![
            r#"{"time":"2026-12-01T08:54:46.211366+01:00","level":"ERROR","msg":"backend failed","error":"no VFIO","version":"v0.55.0"}"#.to_string(),
            "plain text line".to_string(),
        ];
        let part = daemon_log_part(Ok(lines.clone()));
        assert_eq!(
            part["lines"],
            serde_json::json!(lines),
            "the JSON keeps sbx's own lines"
        );
        let failed = daemon_log_part(Err(anyhow::anyhow!("sbx daemon logs failed: no log")));
        assert_eq!(failed["error"], "sbx daemon logs failed: no log");

        assert_eq!(
            daemon_log_line(&lines[0]),
            "2026-12-01T08:54:46.211366+01:00 ERROR backend failed (error: no VFIO)"
        );
        assert_eq!(daemon_log_line("plain text line"), "plain text line");
        assert_eq!(daemon_log_line(r#"{"no":"msg"}"#), r#"{"no":"msg"}"#);

        let doc = |log: serde_json::Value| serde_json::json!({"sbx_diagnose": findings("fail"), "daemon_log": log, "problems": []});
        let text = doctor_text(&doc(part));
        assert!(text.contains("sbx daemon log, last 2 lines:\n"), "{text}");
        assert!(
            text.contains("\n  2026-12-01T08:54:46.211366+01:00 ERROR backend failed (error: no VFIO)\n  plain text line\n"),
            "{text}"
        );
        let text = doctor_text(&doc(failed));
        assert!(
            text.contains("sbx daemon log: not read (sbx daemon logs failed: no log)"),
            "{text}"
        );
        let quiet = doctor_text(&doc(serde_json::Value::Null));
        assert!(!quiet.contains("daemon log"), "{quiet}");
    }

    #[test]
    fn usage_stop_is_protocol_2_with_known_windows_and_thresholds_up_to_1() {
        let v2 = SPEC.replacen("\"protocol\": 1", "\"protocol\": 2", 1);
        let with = |spec: &str, stop: &str| {
            spec.replacen(
                r#""args": ["--tools", "Read"]"#,
                &format!(r#""args": ["--tools", "Read"], "usage_stop": {stop}"#),
                1,
            )
        };
        let spec = Spec::parse(&with(&v2, r#"{"five_hour": 0.95, "seven_day": 1}"#)).unwrap();
        let stop = spec.work.agent.unwrap().usage_stop.unwrap();
        assert_eq!((stop.five_hour, stop.seven_day), (Some(0.95), Some(1.0)));
        assert!(Spec::parse(&with(&v2, "{}")).is_ok());
        let err = |spec: &str| Spec::parse(spec).unwrap_err();
        assert!(err(&with(SPEC, r#"{"five_hour": 0.9}"#)).contains("needs protocol 2"));
        for bad in ["0", "-0.1", "1.01"] {
            let e = err(&with(&v2, &format!(r#"{{"seven_day": {bad}}}"#)));
            assert!(
                e.contains("usage_stop.seven_day must be more than 0"),
                "{bad}: {e}"
            );
        }
        assert!(err(&with(&v2, r#"{"one_hour": 0.9}"#)).contains("unknown field `one_hour`"));
    }

    /// The `rate_limit_event` lines of a real agent step, as `take_agent_line` parses them.
    fn rate_limit_events(name: &str) -> Vec<serde_json::Value> {
        fixture(name)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .map(|d| d["line"].clone())
            .filter(|l| l["type"] == "rate_limit_event")
            .collect()
    }

    /// A recorded event with other utilizations for the two windows.
    fn at(event: &serde_json::Value, five_hour: f64, seven_day: f64) -> serde_json::Value {
        let mut e = event.clone();
        e["rate_limit_info"]["unifiedWindows"]["five_hour"]["utilization"] = five_hour.into();
        e["rate_limit_info"]["unifiedWindows"]["seven_day"]["utilization"] = seven_day.into();
        e
    }

    #[test]
    fn usage_follows_the_rate_limit_events_and_names_new_values_only() {
        let event = &rate_limit_events("agent-fixed.ndjson")[0];
        let mut usage = Usage::default();
        assert_eq!(usage.report(), serde_json::Value::Null);
        // The first event gives a start value for every window.
        assert_eq!(usage.take(event), ["five_hour", "seven_day"]);
        assert_eq!(
            usage.report(),
            serde_json::json!({
                "five_hour": {"utilization": 0.07, "status": "allowed", "resets_at": "2026-11-14T17:30:00.000Z"},
                "seven_day": {"utilization": 0.8, "status": "allowed_warning", "resets_at": "2026-11-17T08:00:00.000Z"},
            })
        );
        assert!(usage.take(event).is_empty());
        assert_eq!(usage.take(&at(event, 0.08, 0.8)), ["five_hour"]);
        // Other lines change nothing; a 429 result rejects the window the last event named.
        let ok = serde_json::json!({"type": "result", "api_error_status": null});
        assert!(usage.take(&ok).is_empty());
        assert!(usage
            .take(&serde_json::json!({"type": "assistant"}))
            .is_empty());
        assert_eq!(
            usage.windows["seven_day"].status.as_deref(),
            Some("allowed_warning")
        );
        usage.take(&serde_json::json!({"type": "result", "api_error_status": 429}));
        assert_eq!(
            usage.windows["seven_day"].status.as_deref(),
            Some("rejected")
        );
        assert_eq!(
            usage.windows["five_hour"].status.as_deref(),
            Some("allowed")
        );
        // An older stream with only the limiting window at the top.
        let mut old = Usage::default();
        let top = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {
            "rateLimitType": "five_hour", "utilization": 0.5, "status": "allowed", "resetsAt": 1794677400}});
        assert_eq!(old.take(&top), ["five_hour"]);
        assert_eq!(old.windows["five_hour"].utilization, Some(0.5));
    }

    #[test]
    fn a_recorded_stream_that_crosses_a_threshold_names_the_window() {
        let event = &rate_limit_events("agent-fixed.ndjson")[0];
        let stop = |five_hour, seven_day| UsageStop {
            five_hour,
            seven_day,
        };
        let crossed = |stop: &UsageStop, stream: &[(f64, f64)]| {
            let mut usage = Usage::default();
            stream.iter().find_map(|(f, s)| {
                usage.take(&at(event, *f, *s));
                stop.crossed(&usage)
            })
        };
        let factory = stop(Some(0.95), Some(0.98));
        let five = [
            (0.55, 0.5),
            (0.8, 0.5),
            (0.94, 0.51),
            (0.95, 0.51),
            (0.99, 0.6),
        ];
        assert_eq!(crossed(&factory, &five), Some(("five_hour", 0.95)));
        let seven = [(0.1, 0.97), (0.12, 0.979), (0.13, 0.98)];
        assert_eq!(crossed(&factory, &seven), Some(("seven_day", 0.98)));
        assert_eq!(crossed(&stop(Some(0.95), None), &seven), None);
        assert_eq!(crossed(&UsageStop::default(), &five), None);
        // The real events, with a low threshold, as the live test runs it.
        let mut usage = Usage::default();
        for e in rate_limit_events("agent-local.ndjson") {
            usage.take(&e);
        }
        assert_eq!(
            stop(Some(0.01), None).crossed(&usage),
            Some(("five_hour", 0.01))
        );
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("tests/step")
            .join(name);
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// The golden fixtures are the contract another repository tests against: every line has
    /// the four fixed fields, the phases run in the documented order (`before` and `after`
    /// inside `work`), and the reports have the documented keys.
    #[test]
    fn the_golden_fixtures_follow_the_protocol() {
        let order = [
            "refuse", "create", "prove", "log", "work", "log", "remove", "report",
        ];
        for name in [
            "checks.ndjson",
            "agent.ndjson",
            "prewarmed.ndjson",
            "fixed.ndjson",
            "agent-fixed.ndjson",
            "before-failed.ndjson",
            "agent-local.ndjson",
            "agent-usage.ndjson",
            "open.ndjson",
            "agent-open.ndjson",
            "busy.ndjson",
        ] {
            let mut phases = Vec::new();
            let mut inside = Vec::new();
            for (i, line) in fixture(name).lines().filter(|l| !l.is_empty()).enumerate() {
                let d: serde_json::Value = serde_json::from_str(line).unwrap();
                assert_eq!(d["seq"], i as u64 + 1, "{name}");
                assert!(
                    state::parse_rfc3339(d["t"].as_str().unwrap()).is_some(),
                    "{name}"
                );
                assert!(
                    ["phase", "sbx", "agent", "check", "warn", "usage"]
                        .contains(&d["kind"].as_str().unwrap()),
                    "{name}: {line}"
                );
                let phase = d["phase"].as_str().unwrap_or_default().to_string();
                assert!(!phase.is_empty(), "{name}");
                if d["kind"] != "phase" {
                    continue;
                }
                if ["work", "before", "after"].contains(&phase.as_str()) {
                    inside.push(format!("{phase} {}", d["status"].as_str().unwrap()));
                }
                if d["status"] != "start" && phase != "before" && phase != "after" {
                    phases.push(phase);
                }
            }
            assert_eq!(phases.last().map(String::as_str), Some("report"), "{name}");
            let done: Vec<&str> = phases
                .iter()
                .map(String::as_str)
                .filter(|p| *p != "report")
                .collect();
            let expected: Vec<&str> = match name {
                // A continued pre-warm skips create and prove.
                "prewarmed.ndjson" => vec!["refuse", "log", "work", "log", "remove"],
                // A failed work goes straight to remove.
                "before-failed.ndjson" => vec!["refuse", "log", "work", "remove"],
                // Refused for the concurrency limit: nothing was created.
                "busy.ndjson" => vec!["refuse"],
                _ => order[..order.len() - 1].to_vec(),
            };
            assert_eq!(done, expected, "{name}");
            let fixed: Vec<&str> = match name {
                "fixed.ndjson" | "agent-fixed.ndjson" => vec![
                    "work start",
                    "before start",
                    "before ok",
                    "after start",
                    match name {
                        // The first after entry exits 3; the second runs all the same.
                        "fixed.ndjson" => "after fail",
                        _ => "after ok",
                    },
                    match name {
                        "fixed.ndjson" => "work fail",
                        _ => "work ok",
                    },
                ],
                "before-failed.ndjson" => {
                    vec!["work start", "before start", "before fail", "work fail"]
                }
                "agent-local.ndjson" => vec!["work start", "after start", "after ok", "work ok"],
                // The usage stop ends the work with exit 75; after runs all the same.
                "agent-usage.ndjson" => vec!["work start", "after start", "after ok", "work fail"],
                "busy.ndjson" => vec![],
                _ => vec!["work start", "work ok"],
            };
            assert_eq!(inside, fixed, "{name}");
        }
        for (name, kind, protocol) in [
            ("checks-report.json", "checks", 1),
            ("agent-report.json", "agent", 1),
            ("fixed-report.json", "checks", 2),
            ("agent-fixed-report.json", "agent", 2),
            ("before-failed-report.json", "checks", 2),
            ("agent-local-report.json", "agent", 2),
            ("agent-usage-report.json", "agent", 2),
            ("open-report.json", "checks", 2),
            ("agent-open-report.json", "agent", 2),
            ("busy-report.json", "checks", 2),
        ] {
            let d: serde_json::Value = serde_json::from_str(&fixture(name)).unwrap();
            assert_eq!(d["protocol"], protocol, "{name}");
            for key in [
                "name",
                "phase",
                "ok",
                "exit",
                "error",
                "created_at",
                "finished_at",
                "ms",
                "proof_cached",
                "prewarm",
                "work",
                "network",
                "image",
                "sbx_version",
                "aisbx_version",
            ] {
                assert!(d.get(key).is_some(), "{name} lacks {key}");
            }
            for key in ["create", "prove", "work", "remove", "total"] {
                assert!(d["ms"][key].is_u64(), "{name} ms lacks {key}");
            }
            assert_eq!(d["work"]["kind"], kind, "{name}");
            let fixed = ["before", "after"];
            match protocol {
                1 => {
                    assert!(fixed.iter().all(|k| d["ms"].get(k).is_none()), "{name}");
                    assert!(fixed.iter().all(|k| d["work"].get(k).is_none()), "{name}");
                    assert!(d.get("sandbox_paths").is_none(), "{name}");
                }
                _ => {
                    assert!(fixed.iter().all(|k| d["ms"][k].is_u64()), "{name}");
                    assert!(d["work"]["started"].is_boolean(), "{name}");
                    assert!(d["sandbox_paths"]["workspace"].is_string(), "{name}");
                    for entry in fixed.iter().flat_map(|k| d["work"][k].as_array().unwrap()) {
                        for key in ["index", "argv", "workdir", "exit", "ms", "timed_out"] {
                            assert!(entry.get(key).is_some(), "{name}: an entry lacks {key}");
                        }
                    }
                }
            }
        }
        let agent: serde_json::Value = serde_json::from_str(&fixture("agent-report.json")).unwrap();
        assert!(
            agent["work"]["init_seen"].as_bool().unwrap()
                && agent["work"]["result_seen"].as_bool().unwrap()
        );
        let failed: serde_json::Value =
            serde_json::from_str(&fixture("before-failed-report.json")).unwrap();
        assert_eq!(failed["exit"], EXIT_BEFORE);
        assert_eq!(failed["phase"], "work");
        assert_eq!(failed["work"]["started"], false);
        assert_eq!(failed["work"]["after"], serde_json::json!([]));
        // The after entry found no local hook's marker and no CLAUDE.local.md loaded.
        let local: serde_json::Value =
            serde_json::from_str(&fixture("agent-local-report.json")).unwrap();
        assert_eq!(local["work"]["after"][0]["exit"], 0);
        // The usage stop: the window that reached its threshold, its reset, and after ran.
        let usage: serde_json::Value =
            serde_json::from_str(&fixture("agent-usage-report.json")).unwrap();
        assert_eq!(usage["exit"], EXIT_USAGE_STOP);
        assert_eq!(
            (&usage["ok"], &usage["phase"]),
            (&true.into(), &"report".into())
        );
        let work = &usage["work"];
        assert_eq!(work["stopped"], "usage");
        let window = work["usage_stop"]["window"].as_str().unwrap();
        assert_eq!(work["usage_stop"]["threshold"], 0.01);
        assert_eq!(
            work["usage_stop"]["resets_at"],
            work["usage"][window]["resets_at"]
        );
        assert!(
            state::parse_rfc3339(work["usage"]["seven_day"]["resets_at"].as_str().unwrap())
                .is_some()
        );
        assert_eq!(work["after"][0]["exit"], 0);
        let events: Vec<serde_json::Value> = fixture("agent-usage.ndjson")
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let windows: Vec<&str> = events
            .iter()
            .filter(|e| e["kind"] == "usage")
            .map(|e| e["window"].as_str().unwrap())
            .collect();
        assert_eq!(windows, ["five_hour", "seven_day"]);
        let fixed: serde_json::Value = serde_json::from_str(&fixture("fixed-report.json")).unwrap();
        assert_eq!(fixed["exit"], headless::EXIT_TIMEOUT);
        assert_eq!(fixed["ok"], true);
        assert_eq!(fixed["work"]["after"][1]["exit"], 0);
        for name in [
            "checks-spec.json",
            "agent-spec.json",
            "fixed-spec.json",
            "agent-fixed-spec.json",
            "before-failed-spec.json",
            "agent-local-spec.json",
            "agent-usage-spec.json",
            "open-spec.json",
            "agent-open-spec.json",
            "busy-spec.json",
        ] {
            Spec::parse(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        // An open step: the mode, where it went, and its proof.
        for name in ["open-report.json", "agent-open-report.json"] {
            let d: serde_json::Value = serde_json::from_str(&fixture(name)).unwrap();
            assert_eq!(d["network"]["mode"], "open", "{name}");
            assert!(
                d["network"]["foreign"]
                    .as_array()
                    .unwrap()
                    .contains(&"example.com:443".into()),
                "{name}"
            );
        }
        let spec = Spec::parse(&fixture("agent-open-spec.json")).unwrap();
        let policy: serde_json::Value =
            serde_json::from_str(&fixture("agent-open-policy.json")).unwrap();
        let probed: Vec<(String, bool)> = policy["probes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    format!(
                        "{} {}",
                        p["protocol"].as_str().unwrap(),
                        p["target"].as_str().unwrap()
                    ),
                    p["must_allow"].as_bool().unwrap(),
                )
            })
            .collect();
        let want: Vec<(String, bool)> = spec
            .probes()
            .iter()
            .map(|p| (format!("{} {}", p.protocol, p.target), p.must_allow))
            .collect();
        assert_eq!(probed, want, "the recorded proof is the one the spec makes");
        assert!(policy["probes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["allowed"] == p["must_allow"]));
        let busy: serde_json::Value = serde_json::from_str(&fixture("busy-report.json")).unwrap();
        assert_eq!(busy["exit"], EXIT_BUSY);
        assert_eq!(busy["error_kind"], "concurrency");
        assert_eq!(busy["phase"], "refuse");
    }
}
