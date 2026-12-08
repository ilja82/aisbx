//! `aisbx step`: one unit of work in a fresh sandbox, in one process — docs/step-protocol.md is
//! the contract. The lifecycle here is fixed and security-relevant:
//! refuse, create, prove, log, work, log, remove, report, in that order, the removal in every
//! path. A caller chooses parameters through the spec file and reads NDJSON events from stdout.
//!
//! `aisbx doctor` lives here too: it reports what a step needs before the first one runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::headless::{self, Args, Fail, Outcome};
use crate::kit_build::{self, KitSet};
use crate::kits::{self, Catalog};
use crate::{bindings, expected, host_run, litellm, sbx, skill_select, state, step_relay};

/// A `work.before` entry failed: the agent did not start.
pub const EXIT_BEFORE: u8 = 1;

/// Refused before anything was created: the name exists, skills are selected, no fallback rule.
pub const EXIT_REFUSED: u8 = 3;
/// The network proof failed; the sandbox was removed.
pub const EXIT_PROOF: u8 = 4;
/// Refused before anything was created because [`max_concurrent`] steps run already. The caller
/// waits and starts the step again.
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
/// The grace window of a stop when `work.agent.stop_grace_seconds` does not say.
const STOP_GRACE_SECONDS: u64 = 10;

// --- the spec --------------------------------------------------------------------------------------

/// `step.json`. Unknown fields are an error: a misspelt field must not silently widen a sandbox.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// Deprecated (`step-protocol`): checked and otherwise ignored by [`crate::compat`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    pub name: String,
    pub backend: String,
    /// The named setup token, for `claude-token` (required there, refused elsewhere).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The LiteLLM connection, for the LiteLLM backends; without it the only one on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub litellm: Option<String>,
    /// The local engine, for the `*-local` backends; without it the only one on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<String>,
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
    /// Hosts the sandbox may download from: reachable on 443, with POST, PUT, PATCH and DELETE
    /// denied for this sandbox (`aisbx up --read-only-host`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_hosts: Vec<String>,
    /// With `network: "open"`: hosts or patterns that stay closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_hosts: Vec<String>,
    /// With `network: "open"`: the public `host[:port]` the proof must reach,
    /// [`OPEN_PROBE`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_probe: Option<String>,
    /// With `network: "open"`: ports of the host the proof checks as closed, on
    /// `host.docker.internal` and `localhost`, besides 443.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    pub work: Work,
    pub timeout_seconds: u64,
    /// The kit images must exist (`aisbx kit build`); the step never builds one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kits_prebuilt: bool,
}

/// `network` of the spec: `false`, `true` or `"open"`.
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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub path: PathBuf,
    #[serde(default)]
    pub readonly: bool,
}

/// Exactly one of `agent` or `checks`, and the fixed commands around it.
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

/// `work.agent`: an agent step. What the agent does is the caller's, over ACP; the step knows
/// only how long a stop waits for the caller to end the session.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentWork {
    /// The grace window of a stop, [`STOP_GRACE_SECONDS`] when not given. Signed, so that a
    /// negative value is named rather than refused as a type error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace_seconds: Option<i64>,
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
        crate::compat::step_protocol_spec(self.protocol)?;
        let work = &self.work;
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
        if let Some(grace) = self.work.agent.as_ref().and_then(|a| a.stop_grace_seconds) {
            if grace < 0 {
                return Err(format!(
                    "work.agent.stop_grace_seconds must be 0 or more, not {grace}"
                ));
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
        if self.is_agent()
            && self.after_reserve().as_secs() + self.stop_grace().as_secs() >= self.timeout_seconds
        {
            return Err(format!(
                "timeout_seconds ({}) leaves the agent no time after work.after_reserve_seconds ({}) and work.agent.stop_grace_seconds ({})",
                self.timeout_seconds,
                self.after_reserve().as_secs(),
                self.stop_grace().as_secs()
            ));
        }
        for host in self.allow_hosts.iter().chain(&self.probe_hosts) {
            if host.trim().is_empty() || host.contains(char::is_whitespace) {
                return Err(format!("{host:?} is not a host"));
            }
        }
        self.validate_open()?;
        self.validate_read_only()
    }

    /// `read_only_hosts`: plain host names ([`sbx::read_only_host`]), with network, in no other
    /// host list and covered by no `deny_hosts` pattern.
    fn validate_read_only(&self) -> Result<(), String> {
        if self.read_only_hosts.is_empty() {
            return Ok(());
        }
        if !self.network.reaches() {
            return Err("read_only_hosts needs network true or \"open\"".into());
        }
        for entry in &self.read_only_hosts {
            let host = sbx::read_only_host(entry).map_err(|e| format!("read_only_hosts: {e}"))?;
            for (field, list) in [
                ("allow_hosts", &self.allow_hosts),
                ("probe_hosts", &self.probe_hosts),
            ] {
                if list.iter().any(|h| host_of(h) == host) {
                    return Err(format!("read_only_hosts: {entry:?} is also in {field}"));
                }
            }
            if let Some(pattern) = self
                .deny_hosts
                .iter()
                .find(|p| deny_pattern(p).is_ok_and(|d| d.matches(&host, 443)))
            {
                return Err(format!(
                    "read_only_hosts: {entry:?} is in deny_hosts ({pattern}); it could never be reached"
                ));
            }
        }
        Ok(())
    }

    /// `read_only_hosts`, each lower-cased and once.
    pub fn read_only(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for host in self.read_only_hosts.iter().map(|h| h.to_ascii_lowercase()) {
            if !out.contains(&host) {
                out.push(host);
            }
        }
        out
    }

    /// `network: "open"` and the fields that go with it.
    fn validate_open(&self) -> Result<(), String> {
        let open = self.network == Network::Open;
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
    /// workspace, or an absolute host path in the workspace or in one of `mounts` (the second
    /// repository of a session, say).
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
        if up || (absolute && !inside) {
            return Err(format!(
                "{at}.workdir must be relative to the workspace, or a path in the workspace or a mount, without .."
            ));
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
        let mut out = match self.network {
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
        };
        for host in self.read_only() {
            for (port, must_allow) in [(443, true), (80, false)] {
                let target = format!("{host}:{port}");
                if !out
                    .iter()
                    .any(|p| p.protocol == "tcp" && p.target == target)
                {
                    out.push(Probe {
                        protocol: "tcp",
                        target,
                        must_allow,
                    });
                }
            }
        }
        out
    }

    /// The grace window of a stop: how long the caller may still end the session over ACP.
    pub fn stop_grace(&self) -> Duration {
        let seconds = self.work.agent.as_ref().and_then(|a| a.stop_grace_seconds);
        Duration::from_secs(seconds.map_or(STOP_GRACE_SECONDS, |s| s.max(0) as u64))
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

/// `api.example.com:8443` → `8443`; `None` without a port. Read as [`host_of`] reads the host.
pub fn port_of(resource: &str) -> Option<u16> {
    let host = resource
        .split("://")
        .last()
        .unwrap_or(resource)
        .split('/')
        .next()
        .unwrap_or(resource);
    host.rsplit_once(':').and_then(|(_, p)| p.parse().ok())
}

/// What `--deny-network` gets at create: every host the kits open that the caller did not allow,
/// port 80 of every allowed host, and `**` when the step has no network at all. A kit's wildcard
/// that covers an allowed host is an error: denying it would close that host too. A wildcard that
/// covers none (`*.npmjs.org` beside a local engine's `localhost:11434`) is denied like any other
/// kit host; the proof then checks that every allowed host is still reachable.
///
/// An open step denies [`OPEN_DENIES`] and `deny_hosts` instead ([`open_denies`]).
pub fn denies(
    kit_allows: &[String],
    allow_hosts: &[String],
    network: bool,
) -> Result<Vec<String>, String> {
    denies_keeping(kit_allows, allow_hosts, &[], network)
}

/// [`denies`] that also keeps the read-only hosts open on 443: no deny names one but its port 80
/// when a kit opens that host (`up --read-only-host` opens only 443, the kit's allow also 80),
/// and a kit wildcard that covers one is an error.
pub fn denies_keeping(
    kit_allows: &[String],
    allow_hosts: &[String],
    read_only: &[String],
    network: bool,
) -> Result<Vec<String>, String> {
    if !network {
        return Ok(vec!["**".into()]);
    }
    let allowed: BTreeSet<String> = allow_hosts.iter().map(|h| host_of(h)).collect();
    let kept: Vec<String> = allow_hosts.iter().chain(read_only).cloned().collect();
    let mut out: Vec<String> = Vec::new();
    for resource in kit_allows {
        if resource.contains('*') {
            if let Some(host) = wildcard_covers(resource, &kept) {
                return Err(format!(
                    "a kit opens {resource:?}; a deny for it would also close the allowed host {host}"
                ));
            }
        }
        let host = host_of(resource);
        if allowed.contains(&host)
            || read_only.iter().any(|r| host_of(r) == host)
            || out.contains(resource)
        {
            continue;
        }
        out.push(resource.clone());
    }
    let read_only_in_kits = read_only
        .iter()
        .map(|r| host_of(r))
        .filter(|r| kit_allows.iter().any(|k| host_of(k) == *r));
    for host in allowed.iter().cloned().chain(read_only_in_kits) {
        let deny = format!("{host}:80");
        if !out.contains(&deny) {
            out.push(deny);
        }
    }
    Ok(out)
}

/// The first of `allow_hosts` that the kit's wildcard `resource` covers, if any; every one when
/// the wildcard is not one [`deny_pattern`] reads (a bare `*` or `**`, say).
fn wildcard_covers<'a>(resource: &str, allow_hosts: &'a [String]) -> Option<&'a str> {
    let pattern = deny_pattern(resource).ok();
    allow_hosts.iter().map(String::as_str).find(|allowed| {
        let port = port_of(allowed).unwrap_or(443);
        pattern
            .as_ref()
            .is_none_or(|p| p.matches(&host_of(allowed), port) || p.matches(&host_of(allowed), 443))
    })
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

/// The probes for a spec: every allowed host reachable on its port (443 unless the entry names
/// one, as a local engine's `localhost:11434` does), its port 80 and UDP not, every probe host
/// not. A step without network probes its allowed hosts as unreachable as well.
pub fn probes(allow_hosts: &[String], probe_hosts: &[String], network: bool) -> Vec<Probe> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in allow_hosts {
        let host = host_of(entry);
        let port = port_of(entry).filter(|p| *p != 80).unwrap_or(443);
        if !seen.insert(format!("{host}:{port}")) {
            continue;
        }
        seen.insert(host.clone());
        out.push(Probe {
            protocol: "tcp",
            target: format!("{host}:{port}"),
            must_allow: network,
        });
        out.push(Probe {
            protocol: "tcp",
            target: format!("{host}:80"),
            must_allow: false,
        });
        out.push(Probe {
            protocol: "udp",
            target: format!("{host}:{port}"),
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

/// The routes of the backend's own denies ([`sbx::backend_denies`]) that the sandbox's rules leave
/// open, as the proof's failure; `None` when every one is closed.
fn backend_rules_missing(backend: &str, rules: &[sbx::PolicyRule], name: &str) -> Option<String> {
    let missing = sbx::missing_backend_denies(backend, rules, name);
    (!missing.is_empty()).then(|| {
        format!(
            "{backend} needs its sandbox deny rules; not in place: {}",
            missing.join("; ")
        )
    })
}

/// One read-only host in `policy.json`'s `read_only`: whether the sandbox's rules deny it
/// every one of `methods`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadOnlyCheck {
    pub host: String,
    pub methods: Vec<&'static str>,
    pub ok: bool,
}

/// The proof's read-back for each read-only host: found only when `rules` (`sbx policy ls
/// <name> --json`) hold the write deny of [`sbx::closes_writes`] scoped to `name`.
pub fn read_only_checks(
    rules: &[sbx::PolicyRule],
    name: &str,
    read_only: &[String],
) -> Vec<ReadOnlyCheck> {
    read_only
        .iter()
        .map(|host| ReadOnlyCheck {
            host: host.clone(),
            methods: sbx::WRITE_METHODS.to_vec(),
            ok: sbx::closes_writes(rules, name, host),
        })
        .collect()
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
    proof_key_read_only(rules, probes, network, deny_hosts, &[])
}

/// [`proof_key`] with the read-only hosts, which join the hashed facts only when there are any:
/// the key of a step without them stays what it was.
pub fn proof_key_read_only(
    rules: &[sbx::PolicyRule],
    probes: &[Probe],
    network: Network,
    deny_hosts: &[String],
    read_only: &[String],
) -> String {
    let mut facts: Vec<String> = rules
        .iter()
        .filter(|r| r.is_network())
        .map(|r| rule_facts(r).to_string())
        .collect();
    facts.sort();
    let mut doc = serde_json::json!({
        "protocol": PROOF_FORMAT,
        "network": network,
        "deny_hosts": deny_hosts,
        "rules": facts,
        "probes": probes,
    });
    if !read_only.is_empty() {
        doc["read_only_hosts"] = read_only.into();
    }
    sha256_hex(doc.to_string().as_bytes())
}

/// The format of the proof key: the protocol version it carried while there were versions, kept so
/// that the proofs cached since stay valid.
const PROOF_FORMAT: u32 = 2;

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
///
/// The lines go to stdout through one writer thread, in the order they are emitted, so that a
/// caller that stops reading never blocks the step: [`Emitter::queued`] says how much waits, and
/// the ACP relay stops pulling from the adapter while too much does. aisbx's own events always
/// queue. [`Emitter::finish`] (or dropping the emitter) waits until every line is written, or
/// until stdout has taken nothing for [`FLUSH_STALL`].
pub struct Emitter {
    seq: u64,
    tx: Option<mpsc::Sender<String>>,
    queued: Arc<AtomicUsize>,
    writer: Option<std::thread::JoinHandle<()>>,
}

impl Emitter {
    /// Events to `out`, through a writer thread.
    pub fn new(mut out: Box<dyn Write + Send>) -> Self {
        let (tx, rx) = mpsc::channel::<String>();
        let queued = Arc::new(AtomicUsize::new(0));
        let left = Arc::clone(&queued);
        let writer = std::thread::spawn(move || {
            let mut broken = false;
            while let Ok(first) = rx.recv() {
                let mut next = Some(first);
                while let Some(line) = next {
                    broken = broken || out.write_all(line.as_bytes()).is_err();
                    left.fetch_sub(line.len(), Ordering::SeqCst);
                    next = rx.try_recv().ok();
                }
                broken = broken || out.flush().is_err();
            }
        });
        Self {
            seq: 0,
            tx: Some(tx),
            queued,
            writer: Some(writer),
        }
    }

    pub fn stdout() -> Self {
        Self::new(Box::new(std::io::stdout()))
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
        Self::new(Box::new(Sink(buffer)))
    }

    /// Bytes emitted that stdout has not taken yet.
    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    /// Wait until every event is written (or stdout is gone), then stop the writer. Gives up
    /// once stdout has taken nothing for [`FLUSH_STALL`]; see [`Emitter::finish_within`].
    pub fn finish(&mut self) -> bool {
        self.finish_within(FLUSH_STALL)
    }

    /// [`Emitter::finish`], giving up once stdout has taken nothing for `stall`. `false` when it
    /// gave up: the writer thread is left with the lines it could not write.
    pub fn finish_within(&mut self, stall: Duration) -> bool {
        self.tx = None;
        let Some(writer) = self.writer.take() else {
            return true;
        };
        let mut left = self.queued();
        let mut moved_at = Instant::now();
        while !writer.is_finished() {
            let now = self.queued();
            if now != left {
                left = now;
                moved_at = Instant::now();
            } else if moved_at.elapsed() >= stall {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = writer.join();
        true
    }

    fn send(&mut self, mut line: String) {
        line.push('\n');
        if let Some(tx) = &self.tx {
            self.queued.fetch_add(line.len(), Ordering::SeqCst);
            if tx.send(line).is_err() {
                self.queued.store(0, Ordering::SeqCst);
            }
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
        self.send(serde_json::Value::Object(doc).to_string());
    }

    /// The envelope of one message from the ACP adapter: an `acp` event whose `msg` is the
    /// message's exact text, which aisbx checked is one JSON object.
    pub fn acp(&mut self, msg: &str) {
        self.seq += 1;
        let t = serde_json::Value::from(now_rfc3339());
        let seq = self.seq;
        self.send(format!(
            r#"{{"kind":"acp","msg":{msg},"phase":"work","seq":{seq},"t":{t}}}"#
        ));
    }

    pub fn phase(&mut self, phase: &str, status: &str, ms: u64, detail: &str) {
        self.emit(
            "phase",
            phase,
            serde_json::json!({"status": status, "ms": ms, "detail": detail}),
        );
    }

    pub fn warn(&mut self, phase: &str, message: &str) {
        let _ = writeln!(std::io::stderr(), "aisbx: warning: {message}");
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

impl Drop for Emitter {
    fn drop(&mut self) {
        self.finish();
    }
}

/// How long [`Emitter::finish`] waits for a caller that takes no more of stdout.
pub const FLUSH_STALL: Duration = Duration::from_secs(30);

// --- the lifecycle ---------------------------------------------------------------------------------

/// Why a phase ended the step. The sandbox is removed before the code is returned.
#[derive(Debug, Clone)]
struct Stop {
    phase: &'static str,
    code: u8,
    message: String,
    /// The report's `error_kind`, a cause the caller need not parse from `message`.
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
    /// Part of `work`, 0 when nothing ran.
    before: u64,
    work: u64,
    /// Part of `work`, 0 when nothing ran.
    after: u64,
    remove: u64,
    total: u64,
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
    /// The entries of `blocked` a kit of the step expects refused, each with that kit.
    expected: Vec<(String, String)>,
}

/// Everything the report says, filled in as the phases run.
#[derive(Debug, Default)]
struct Run {
    name: String,
    created_at: String,
    ms: Timings,
    proof_cached: bool,
    agent: Option<step_relay::Outcome>,
    checks: Vec<CheckOutcome>,
    before: Vec<CheckOutcome>,
    after: Vec<CheckOutcome>,
    paths: SandboxPaths,
    network: NetworkOutcome,
    image: String,
    /// With `kits_prebuilt`: the image key the create looked up.
    kit_key: Option<String>,
    created: bool,
    removed: bool,
    interrupted: bool,
    host_before: Option<host_run::Snapshot>,
    host_changes: Option<host_run::Changes>,
}

impl Run {
    fn finish_host_run(&mut self, workspace: &Path) {
        if let Some(before) = &self.host_before {
            self.host_changes = Some(host_run::diff(before, &host_run::snapshot(workspace)));
        }
    }

    fn host_run_files(&self) -> serde_json::Value {
        serde_json::to_value(&self.host_changes).unwrap_or_default()
    }
}

fn ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

fn write_json(path: &Path, doc: &serde_json::Value) {
    let text = serde_json::to_string_pretty(doc).unwrap_or_default();
    if let Err(e) = fs::write(path, text + "\n") {
        let _ = writeln!(
            std::io::stderr(),
            "aisbx: could not write {}: {e}",
            path.display()
        );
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
    let recent = |h: &sbx::LogHost| match (since, sbx::log_epoch(&h.last_seen)) {
        (Some(since), Some(seen)) => seen >= since,
        _ => true,
    };
    let own = |h: &sbx::LogHost| (h.sandbox_id.is_empty() || h.sandbox_id == name) && recent(h);
    log.allowed.retain(own);
    log.blocked.retain(own);
    before - log.allowed.len() - log.blocked.len()
}

/// The arguments of the inner `aisbx up` that creates a step's sandbox: the create-time denies
/// as `--deny-network`, the read-only hosts as `--read-only-host`.
fn up_args(spec: &Spec, account: &[String], deny: &[String], workspace: &Path) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "--backend".into(),
        spec.backend.clone(),
        "--skills".into(),
        "off".into(),
        "--no-mcp".into(),
        "--no-host-folders".into(),
        "--tmpfs-volumes".into(),
        "--no-deny-set".into(),
        crate::deny_sets::ACCOUNTS.into(),
        "--name".into(),
        spec.name.clone(),
    ];
    argv.extend(account.iter().cloned());
    for kit in &spec.kits {
        argv.extend(["--kit".into(), kit.clone()]);
    }
    for deny in deny {
        argv.extend(["--deny-network".into(), deny.clone()]);
    }
    for host in spec.read_only() {
        argv.extend(["--read-only-host".into(), host]);
    }
    for mount in &spec.mounts {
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
    if let Some(cpus) = spec.cpus {
        argv.extend(["--cpus".into(), cpus.to_string()]);
    }
    if let Some(memory) = &spec.memory {
        argv.extend(["--memory".into(), memory.clone()]);
    }
    argv.push(workspace.display().to_string());
    argv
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

/// The entries of `blocked` (as [`judge_network`] gives them) that a kit in `kits` expects
/// refused, each with the kit that explains it ([`expected::explain`]); the path is the one the
/// row in `after` carries, if any.
pub fn expected_blocked(
    blocked: &[String],
    after: &sbx::PolicyLog,
    kits: &expected::KitEntries,
) -> Vec<(String, String)> {
    blocked
        .iter()
        .filter_map(|host| {
            let path = after
                .blocked
                .iter()
                .find(|h| h.host.eq_ignore_ascii_case(host))
                .and_then(|h| h.path.as_deref());
            expected::explain(host, path, kits).map(|kit| (host.clone(), kit.to_string()))
        })
        .collect()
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

/// `token`, `litellm` and `local` of the spec, checked against the backend as `up` checks its flags,
/// and turned into `up`'s flags with the name resolved: the connection named, else the only one of
/// its kind on the host. Every error is a spec error (exit 2), before anything ran.
fn account_args(
    spec: &Spec,
    account: Option<kits::Account>,
    connections: impl FnOnce() -> Vec<litellm::Connection>,
) -> Result<Vec<String>, String> {
    let backend = &spec.backend;
    let mut argv = Vec::new();
    match (&spec.token, account == Some(kits::Account::Token)) {
        (None, true) => {
            return Err(format!(
                "{backend} authenticates with a named setup token: set token"
            ))
        }
        (Some(_), false) => {
            return Err(format!(
                "token is only for the setup-token backend, not {backend}"
            ))
        }
        (Some(t), true) if !sbx::token_name_ok(t) => {
            return Err(format!(
                "token {t:?}: token names are lower-case letters, digits and dashes"
            ))
        }
        (Some(t), true) => argv.extend(["--token".to_string(), t.clone()]),
        (None, false) => {}
    }
    let kind = litellm::kind_of_backend(backend);
    let (flag, wanted) = match (kind, &spec.litellm, &spec.local) {
        (None, None, None) => return Ok(argv),
        (Some(litellm::Kind::Gateway), wanted, None) => ("--litellm", wanted),
        (Some(litellm::Kind::Local), None, wanted) => ("--local", wanted),
        (Some(litellm::Kind::Local), Some(_), _) => {
            return Err(format!(
                "{backend} runs on a local engine: set local, not litellm"
            ))
        }
        (_, _, Some(_)) => {
            return Err(format!(
                "local is only for the *-local backends, not {backend}"
            ))
        }
        (None, Some(_), _) => {
            return Err(format!(
                "litellm is only for the LiteLLM backends, not {backend}"
            ))
        }
    };
    let kind = kind.expect("a connection flag only for a backend with a kind");
    let all: Vec<litellm::Connection> = connections()
        .into_iter()
        .filter(|c| c.kind() == kind)
        .collect();
    let conn = headless::pick_connection(&all, wanted.as_deref(), None, kind).map_err(|f| {
        f.message
            .replace("--litellm", "litellm")
            .replace("--local", "local")
    })?;
    argv.extend([flag.to_string(), conn.name]);
    Ok(argv)
}

/// The Ctrl-C count that ends `work.after`, given the count when it starts: the next press, and
/// never the first, which stops the work.
fn after_stop_at(presses: u32) -> u32 {
    presses.max(1) + 1
}

/// The ACP kit of a step, out of its addons: an agent step needs exactly one, for the backend's
/// `harness`, and a checks step none. `(name, adapter)`, the adapter as the kit's
/// [`kits::ACP_FILE`] names it.
pub fn acp_kit(
    agent: bool,
    harness: &str,
    addons: &[&kits::Kit],
) -> Result<Option<(String, String)>, String> {
    let acp: Vec<&&kits::Kit> = addons.iter().filter(|k| k.acp.is_some()).collect();
    let names = || {
        acp.iter()
            .map(|k| k.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    match (agent, acp.as_slice()) {
        (false, []) => Ok(None),
        (false, _) => Err(format!(
            "kits: {} is an ACP kit; a checks step runs no adapter",
            names()
        )),
        (true, []) => Err(format!(
            "an agent step needs the ACP kit for {harness} in kits (claude-acp, opencode-acp)"
        )),
        (true, [kit]) if kit.harnesses.is_empty() => Err(format!(
            "kits: {} names no harness; an ACP kit names the one it serves in {}",
            kit.name,
            kits::HARNESSES_FILE
        )),
        (true, [kit]) if kit.harnesses.iter().any(|h| h == harness) => Ok(Some((
            kit.name.clone(),
            kit.acp.clone().unwrap_or_default(),
        ))),
        (true, [kit]) => Err(format!(
            "kits: {} serves {}, not this backend's harness {harness}",
            kit.name,
            kit.harnesses.join(", ")
        )),
        (true, _) => Err(format!(
            "kits: {} are ACP kits; an agent step takes exactly one",
            names()
        )),
    }
}

/// `aisbx step` — the subcommand. Parses the flags, then runs [`Step::run`].
pub(crate) fn main(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["prewarm", "protocol"], &["spec", "dir"])?;
    if args.has("protocol") {
        return crate::compat::step_protocol_flag();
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
    if let Some(line) = crate::compat::step_protocol_spec_warning(spec.protocol) {
        eprintln!("{line}");
    }
    let dir = PathBuf::from(dir);
    fs::create_dir_all(&dir)
        .map_err(|e| Fail::usage(format!("creating {}: {e}", dir.display())))?;
    let workspace = spec
        .workspace
        .canonicalize()
        .map(sbx::plain_path)
        .map_err(|e| Fail::usage(format!("workspace {}: {e}", spec.workspace.display())))?;
    let catalog = Catalog::load().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    let backend = catalog
        .backend(&spec.backend)
        .ok_or_else(|| Fail::usage(format!("no backend kit {:?}", spec.backend)))?;
    let account = account_args(&spec, backend.account(), litellm::load_all)
        .map_err(|e| Fail::usage(format!("{spec_path}: {e}")))?;
    let mut kit_dirs = vec![backend.kit.dir.clone()];
    let mut addons = Vec::new();
    for kit in &spec.kits {
        let addon = catalog
            .addon(kit)
            .ok_or_else(|| Fail::usage(format!("no addon kit {kit:?}")))?;
        kit_dirs.push(addon.kit.dir.clone());
        addons.push(&addon.kit);
    }
    let acp = acp_kit(spec.is_agent(), backend.harness(), &addons)
        .map_err(|e| Fail::usage(format!("{spec_path}: {e}")))?;
    let kit_allows: Vec<String> = kit_dirs
        .iter()
        .flat_map(|d| kits::runtime_allows(d))
        .collect();
    let deny = match spec.network {
        Network::Open => open_denies(&kit_allows, &spec.deny_hosts),
        network => denies_keeping(
            &kit_allows,
            &spec.allow_hosts,
            &spec.read_only(),
            network.reaches(),
        ),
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
        workspace,
        acp,
        deny,
        kit_dirs,
        expected: expected::kit_entries(
            std::iter::once(&backend.kit).chain(addons.iter().copied()),
        ),
        kit_set,
        account,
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
    workspace: PathBuf,
    /// An agent step's ACP kit: its name and the adapter its [`kits::ACP_FILE`] names.
    acp: Option<(String, String)>,
    deny: Vec<String>,
    /// The backend's and the addons' kit folders, for an open step's credential check.
    kit_dirs: Vec<PathBuf>,
    /// What the backend's and the addons' harnesses are refused on every run.
    expected: expected::KitEntries,
    /// With `kits_prebuilt`: the kit folders the create passes, to look their images up.
    kit_set: Option<KitSet>,
    /// `--token`, `--litellm` or `--local` with the name, for the create (see [`account_args`]).
    account: Vec<String>,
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
        self.run.finish_host_run(&self.workspace);
        self.run.ms.total = ms(self.started);
        self.report(code, failed.as_ref());
        self.slot = None;
        self.emit.finish();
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
        let expected: Vec<String> = (self.spec.allow_hosts.iter().cloned())
            .chain(self.spec.read_only())
            .collect();
        let (blocked, foreign) = judge_network(&before, &after, &expected);
        let expected = expected_blocked(&blocked, &after, &self.expected);
        self.run.network = NetworkOutcome {
            blocked,
            foreign,
            expected,
        };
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
                let code = crate::compat::step_protocol_busy_exit(self.spec.protocol);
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
        let argv = up_args(&self.spec, &self.account, &self.deny, &self.workspace);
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
        let allowed: BTreeSet<String> = (self.spec.allow_hosts.iter().map(|h| host_of(h)))
            .chain(self.spec.read_only())
            .collect();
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
        if let Some(message) = backend_rules_missing(&self.spec.backend, &rules, &self.spec.name) {
            self.emit.phase("prove", "fail", ms(at), &message);
            return Err(Stop::new("prove", EXIT_PROOF, message));
        }
        let probes = self.spec.probes();
        let read_only = self.spec.read_only();
        let key = proof_key_read_only(
            &rules,
            &probes,
            self.spec.network,
            &self.spec.deny_hosts,
            &read_only,
        );
        let read_only_checks = read_only_checks(&rules, &self.spec.name, &read_only);
        let open_writes: Vec<&ReadOnlyCheck> = read_only_checks.iter().filter(|c| !c.ok).collect();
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
            "ok": failed.is_empty() && wild.is_empty() && open_writes.is_empty(),
            "probes": results,
            "rules": rules.iter().map(rule_facts).collect::<Vec<_>>(),
        });
        if !read_only_checks.is_empty() {
            doc["read_only"] = serde_json::to_value(&read_only_checks).unwrap_or_default();
        }
        if self.spec.network == Network::Open {
            doc["network"] = "open".into();
            doc["deny"] = self.deny.clone().into();
            doc["binding_wildcards"] = wild.clone().into();
        }
        write_json(&self.dir.join("policy.json"), &doc);
        if !failed.is_empty() || !wild.is_empty() || !open_writes.is_empty() {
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
                .chain(open_writes.iter().map(|c| {
                    format!(
                        "read-only host {} has no deny of {} for this sandbox",
                        c.host,
                        c.methods.join(",")
                    )
                }))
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
        self.run.host_before = Some(host_run::snapshot(&self.workspace));
        if self.interrupted() {
            self.run.interrupted = true;
            self.emit
                .phase("work", "fail", 0, "interrupted before the work started");
            return Err(Stop::new("work", headless::EXIT_INTERRUPTED, "interrupted"));
        }
        let deadline = at + Duration::from_secs(self.spec.timeout_seconds);
        let main_deadline = deadline - self.spec.after_reserve();
        if !self.spec.work.before.is_empty() {
            let t = Instant::now();
            let before = self.fixed("before", main_deadline);
            self.run.ms.before = ms(t);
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
            Some(agent) => agent.launched,
            None => !self.run.checks.is_empty(),
        };
        if started && !self.spec.work.after.is_empty() {
            // Whatever ended the work; what `after` does never changes the step's outcome.
            let t = Instant::now();
            let _ = self.fixed("after", deadline);
            self.run.ms.after = ms(t);
        }
        self.run.ms.work = ms(at);
        match outcome {
            Ok(code) => {
                let detail = match code {
                    headless::EXIT_TIMEOUT => "timed out",
                    headless::EXIT_INTERRUPTED => "interrupted",
                    _ => "",
                };
                self.emit.phase(
                    "work",
                    if code == 0 { "ok" } else { "fail" },
                    ms(at),
                    detail,
                );
                Ok(code)
            }
            Err(stop) => {
                self.emit.phase("work", "fail", ms(at), &stop.message);
                Err(stop)
            }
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
            _ => (
                self.spec.work.after.clone(),
                after_stop_at(self.interrupts()),
            ),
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

    /// The agent: `aisbx-acp` in the sandbox, behind the relay to the caller on stdio. The
    /// timeout's `stopping` comes at `deadline` less the grace window, so that the window ends at
    /// `deadline` and `work.after` keeps its reserve.
    fn work_agent(&mut self, deadline: Instant) -> Result<u8, Stop> {
        let name = self.spec.name.clone();
        let run_dir = format!("/tmp/aisbx-step-{}-{}", epoch_secs(), std::process::id());
        let grace = self.spec.stop_grace();
        let config = step_relay::Config {
            stop_at: deadline.checked_sub(grace).unwrap_or(deadline),
            grace,
            log: self.dir.join("acp.ndjson"),
            stderr: self.dir.join("acp-stderr.txt"),
        };
        let mut adapter = SbxAdapter {
            launch: sbx::interactive_exec_argv(&name, &run_dir, &[ACP_LAUNCHER.to_string()]),
            name: name.clone(),
            run_dir: run_dir.clone(),
        };
        let t = Instant::now();
        let outcome = step_relay::relay(
            &mut adapter,
            Box::new(std::io::stdin()),
            &mut self.emit,
            &self.interrupts,
            &config,
        );
        let launch = &adapter.launch;
        self.emit
            .sbx("work", &launch[..launch.len().min(4)], outcome.exit, ms(t));
        if outcome.launched && !outcome.forced {
            headless::quiet(&sbx::headless_cleanup_argv(&name, &run_dir));
        }
        for title in headless::held_requests(&name, true) {
            self.emit
                .warn("work", &format!("held for approval and dismissed: {title}"));
        }
        let code = match outcome.stopped {
            Some("interrupt") => {
                self.run.interrupted = true;
                headless::EXIT_INTERRUPTED
            }
            Some(_) => headless::EXIT_TIMEOUT,
            None => 0,
        };
        let error = outcome.error.clone();
        self.run.agent = Some(outcome);
        match error {
            Some(message) => Err(Stop::new("work", headless::EXIT_SANDBOX, message).kind("acp")),
            None => Ok(code),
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
        let entries =
            |list: &[CheckOutcome]| list.iter().map(|c| c.report(true)).collect::<Vec<_>>();
        let work = match self.spec.is_agent() {
            true => {
                let agent = self.run.agent.clone().unwrap_or_default();
                let (kit, adapter) = self.acp.clone().unwrap_or_default();
                serde_json::json!({
                    "kind": "agent", "started": agent.started, "exit": agent.exit,
                    "stopped": agent.stopped,
                    "acp": {
                        "kit": kit, "adapter": adapter,
                        "messages_in": agent.messages_in, "messages_out": agent.messages_out,
                        "bytes_in": agent.bytes_in, "bytes_out": agent.bytes_out,
                        "closed_by": agent.closed_by,
                    },
                    "before": entries(&self.run.before), "after": entries(&self.run.after),
                })
            }
            false => serde_json::json!({
                "kind": "checks",
                "started": !self.run.checks.is_empty(),
                "results": self.run.checks.iter().map(|c| c.report(false)).collect::<Vec<_>>(),
                "before": entries(&self.run.before), "after": entries(&self.run.after),
            }),
        };
        let paths = &self.run.paths;
        let mut doc = serde_json::json!({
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
            "network": {
                "mode": self.spec.network.mode(),
                "blocked": self.run.network.blocked, "foreign": self.run.network.foreign,
                "expected": self.run.network.expected.iter().map(|(host, kit)| serde_json::json!({
                    "host": host, "kit": kit,
                })).collect::<Vec<_>>(),
            },
            "image": self.run.image,
            "sbx_version": sbx::version().unwrap_or_default(),
            "aisbx_version": crate::version(),
            "sandbox_paths": {
                "workspace": paths.workspace,
                "mounts": paths.mounts.iter().map(|(host, target, ro)| serde_json::json!({
                    "path": host, "sandbox": target, "readonly": ro,
                })).collect::<Vec<_>>(),
            },
            "host_run_files": self.run.host_run_files(),
        });
        if let Some(kind) = failed.and_then(|s| s.kind) {
            doc["error_kind"] = kind.into();
        }
        if self.spec.kits_prebuilt {
            doc["kit_key"] = self.run.kit_key.clone().into();
        }
        crate::compat::step_protocol_report(&mut doc, self.spec.protocol);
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

/// The launcher every ACP kit installs in the image. aisbx runs it with no arguments: everything
/// harness-specific (argv, environment, the harness binary) is the kit's.
pub const ACP_LAUNCHER: &str = "/usr/local/bin/aisbx-acp";

/// How long the adapter gets between TERM and KILL once a stop's grace window has passed.
const ACP_TERM_SECONDS: u64 = 5;

/// The ACP adapter in the sandbox: [`ACP_LAUNCHER`] with `sbx exec -i`, in a process group of its
/// own, stopped like a headless agent.
struct SbxAdapter {
    launch: Vec<String>,
    name: String,
    run_dir: String,
}

impl step_relay::Adapter for SbxAdapter {
    fn spawn(&mut self) -> std::io::Result<std::process::Child> {
        let mut command = headless::sbx_command(&self.launch, false);
        step_relay::own_group(&mut command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }

    fn stop(&mut self, child: &mut std::process::Child) -> Option<ExitStatus> {
        headless::stop_agent_within(child, &self.name, &self.run_dir, Some(ACP_TERM_SECONDS))
    }
}

/// The `sh` a check runs in: record the PID for [`sbx::headless_kill_argv`], then become the
/// command.
const CHECK_WRAPPER: &str = r#"d=$1; shift
(umask 077 && mkdir -p "$d") && echo $$ > "$d/pid"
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
    let mut doc = serde_json::json!({
        "aisbx_version": crate::version(),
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
    });
    crate::compat::step_protocol_doctor(&mut doc);
    doc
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
        format!("aisbx {}", doc["aisbx_version"].as_str().unwrap_or("")),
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
    fn a_codex_step_stops_when_a_chatgpt_route_is_left_open() {
        let rule = |path: &str, methods: &[&str]| sbx::PolicyRule {
            scope: "sandbox:codex-openai-s".into(),
            resource_type: "http".into(),
            decision: "deny".into(),
            status: "active".into(),
            methods: methods.iter().map(|m| m.to_string()).collect(),
            http_targets: vec![sbx::HttpTarget {
                host: "chatgpt.com".into(),
                path: path.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut rules = vec![
            rule("/**", &["GET", "HEAD", "PUT", "PATCH", "DELETE"]),
            rule("/backend-api/conversation", &["POST"]),
            rule("/backend-api/conversation/**", &["POST"]),
            rule("/backend-api/f/**", &["POST"]),
            rule("/backend-api/memories**", &["POST"]),
        ];
        assert_eq!(
            backend_rules_missing("codex-openai", &rules, "codex-openai-s"),
            None
        );
        rules.remove(1);
        assert_eq!(
            backend_rules_missing("codex-openai", &rules, "codex-openai-s").as_deref(),
            Some(
                "codex-openai needs its sandbox deny rules; not in place: \
                 POST chatgpt.com/backend-api/conversation"
            )
        );
        assert_eq!(backend_rules_missing("claude-anthropic", &[], "x"), None);
    }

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

    const SPEC: &str = r#"{"name": "sf-1", "backend": "claude-anthropic", "kits": ["claude-acp", "jdk25"],
      "workspace": "/w", "mounts": [{"path": "/w/node_modules", "readonly": true}],
      "allow_hosts": ["api.anthropic.com"], "probe_hosts": ["github.com", "example.com"],
      "work": {"agent": {}},
      "timeout_seconds": 60}"#;

    #[test]
    fn token_litellm_and_local_go_to_the_create_checked_like_ups_flags() {
        use kits::Account;
        let spec = |backend: &str, extra: &str| {
            Spec::parse(&format!(
                r#"{{"name": "sf-a", "backend": "{backend}", {extra} "workspace": "/w",
                  "work": {{"checks": [{{"workdir": "", "argv": ["true"]}}]}}, "timeout_seconds": 60}}"#
            ))
            .unwrap()
        };
        let gw = |n: &str| litellm::Connection::new(n, format!("https://{n}.example.com"));
        let engine = |n: &str| litellm::Connection::new(n, format!("{}11434", litellm::LOCAL_URL));
        let hosts = || vec![gw("acme"), gw("beta"), engine("ollama")];
        let args = |s: &Spec, a: Option<Account>| account_args(s, a, hosts);

        // No account, no connection: nothing to add, and nothing is looked up.
        let plain = spec("claude-anthropic", "");
        assert_eq!(
            account_args(&plain, Some(Account::Login), || unreachable!()),
            Ok(vec![])
        );

        // claude-token needs a valid token name, and only it takes one.
        let token = spec("claude-token", r#""token": "work","#);
        assert_eq!(
            args(&token, Some(Account::Token)).unwrap(),
            ["--token", "work"]
        );
        let missing = args(&spec("claude-token", ""), Some(Account::Token)).unwrap_err();
        assert!(missing.contains("set token"), "{missing}");
        let bad = args(
            &spec("claude-token", r#""token": "Work!","#),
            Some(Account::Token),
        )
        .unwrap_err();
        assert!(bad.contains("token names"), "{bad}");
        let wrong = args(
            &spec("claude-anthropic", r#""token": "work","#),
            Some(Account::Login),
        )
        .unwrap_err();
        assert!(
            wrong.contains("only for the setup-token backend"),
            "{wrong}"
        );

        // A gateway backend: the named connection, and with two and none named, a spec error.
        let named = spec("opencode-litellm", r#""litellm": "beta","#);
        assert_eq!(args(&named, None).unwrap(), ["--litellm", "beta"]);
        let several = args(&spec("claude-litellm", ""), None).unwrap_err();
        assert!(several.contains("pick one: litellm"), "{several}");
        let gone = args(&spec("claude-litellm", r#""litellm": "gone","#), None).unwrap_err();
        assert!(gone.contains("no LiteLLM connection gone"), "{gone}");

        // A local backend: the only engine, resolved to its name, or the one named.
        assert_eq!(
            args(&spec("claude-local", ""), None).unwrap(),
            ["--local", "ollama"]
        );
        assert_eq!(
            args(&spec("opencode-local", r#""local": "ollama","#), None).unwrap(),
            ["--local", "ollama"]
        );

        // The wrong field for the backend, or one for a backend without a connection.
        for (backend, extra, want) in [
            (
                "claude-local",
                r#""litellm": "acme","#,
                "set local, not litellm",
            ),
            (
                "claude-litellm",
                r#""local": "ollama","#,
                "local is only for the *-local backends",
            ),
            (
                "claude-anthropic",
                r#""local": "ollama","#,
                "local is only for the *-local backends",
            ),
            (
                "claude-anthropic",
                r#""litellm": "acme","#,
                "litellm is only for the LiteLLM backends",
            ),
        ] {
            let err = args(&spec(backend, extra), None).unwrap_err();
            assert!(err.contains(want), "{backend} {extra}: {err}");
        }

        // The fields are part of the spec as written, so of the pre-warm's digest too.
        let doc = serde_json::to_value(&named).unwrap();
        assert_eq!(doc["litellm"], "beta");
        assert!(doc.get("token").is_none() && doc.get("local").is_none());
    }

    #[test]
    fn a_spec_parses_with_its_defaults() {
        let spec = Spec::parse(SPEC).unwrap();
        assert_eq!(spec.network, Network::Hosts);
        assert_eq!(spec.kits, ["claude-acp", "jdk25"]);
        assert!(spec.mounts[0].readonly);
        assert!(spec.is_agent());
        assert_eq!(spec.stop_grace(), Duration::from_secs(STOP_GRACE_SECONDS));
        assert_eq!(spec.after_reserve(), Duration::ZERO);
        // Written back without the defaults, so the digest of a spec stays.
        let doc = serde_json::to_value(&spec).unwrap();
        assert_eq!(doc["work"]["agent"], serde_json::json!({}));
    }

    #[test]
    fn the_removed_fields_are_unknown_fields_and_named() {
        let err = |text: &str| Spec::parse(text).unwrap_err();
        for (field, value) in [
            ("prompt_file", "\"p.md\""),
            ("model", "\"haiku\""),
            ("effort", "\"high\""),
            ("max_turns", "3"),
            ("args", "[\"--tools\", \"Read\"]"),
            ("usage_stop", "{\"five_hour\": 0.9}"),
            ("transport", "\"acp\""),
        ] {
            let text = SPEC.replacen(
                "\"agent\": {}",
                &format!("\"agent\": {{\"{field}\": {value}}}"),
                1,
            );
            let e = err(&text);
            assert!(
                e.contains(&format!("unknown field `{field}`")),
                "{field}: {e}"
            );
        }
    }

    #[test]
    fn a_deprecated_protocol_runs_as_written_and_a_spec_without_it_stays() {
        let doc = |text: &str| serde_json::to_value(Spec::parse(text).unwrap()).unwrap();
        assert!(doc(SPEC).get("protocol").is_none());
        for version in [1, 2] {
            let text = SPEC.replacen("\"name\"", &format!("\"protocol\": {version}, \"name\""), 1);
            assert_eq!(doc(&text)["protocol"], version);
        }
        let three = SPEC.replacen("\"name\"", "\"protocol\": 3, \"name\"", 1);
        let err = Spec::parse(&three).unwrap_err();
        assert!(err.contains("docs/deprecations.md#step-protocol"), "{err}");
    }

    #[test]
    fn unknown_and_bad_fields_are_refused() {
        let bad = SPEC.replacen("\"kits\"", "\"kit\"", 1);
        assert!(Spec::parse(&bad).unwrap_err().contains("not a step spec"));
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
    fn the_grace_window_is_part_of_the_budget() {
        let with = |grace: &str, timeout: u64, after: bool| {
            let mut text = SPEC
                .replacen(
                    "\"agent\": {}",
                    &format!("\"agent\": {{\"stop_grace_seconds\": {grace}}}"),
                    1,
                )
                .replacen(
                    "\"timeout_seconds\": 60",
                    &format!("\"timeout_seconds\": {timeout}"),
                    1,
                );
            if after {
                text = text.replacen(
                    "\"work\": {",
                    "\"work\": {\"after\": [{\"workdir\": \"\", \"argv\": [\"true\"]}], \"after_reserve_seconds\": 30, ",
                    1,
                );
            }
            Spec::parse(&text)
        };
        assert_eq!(
            with("3", 60, false).unwrap().stop_grace(),
            Duration::from_secs(3)
        );
        assert_eq!(with("0", 1, false).unwrap().stop_grace(), Duration::ZERO);
        let negative = with("-1", 60, false).unwrap_err();
        assert!(
            negative.contains("stop_grace_seconds must be 0 or more"),
            "{negative}"
        );
        assert!(with("10", 10, false)
            .unwrap_err()
            .contains("leaves the agent no time"));
        assert!(with("10", 41, true).is_ok());
        assert!(with("10", 40, true)
            .unwrap_err()
            .contains("leaves the agent no time"));
        // The default grace counts too.
        let short = SPEC.replacen("\"timeout_seconds\": 60", "\"timeout_seconds\": 10", 1);
        assert!(Spec::parse(&short).is_err());
    }

    /// The ACP kit of a step, as `main` checks it against the shipped kits.
    #[test]
    fn an_agent_step_needs_exactly_one_acp_kit_for_its_harness() {
        let Ok(catalog) = Catalog::load() else { return };
        let kit = |name: &str| &catalog.addon(name).expect(name).kit;
        let (claude, opencode, jdk) = (kit("claude-acp"), kit("opencode-acp"), kit("jdk25"));
        let (kit_name, adapter) = acp_kit(true, "claude", &[jdk, claude]).unwrap().unwrap();
        assert_eq!(kit_name, "claude-acp");
        assert!(
            adapter.starts_with("@agentclientprotocol/claude-agent-acp "),
            "{adapter}"
        );
        assert_eq!(
            acp_kit(true, "opencode", &[opencode]).unwrap().unwrap().1,
            "opencode acp"
        );
        let err = |agent, harness, kits: &[&kits::Kit]| acp_kit(agent, harness, kits).unwrap_err();
        assert!(err(true, "claude", &[jdk]).contains("needs the ACP kit for claude"));
        assert!(err(true, "claude", &[opencode]).contains("serves opencode, not"));
        assert!(err(true, "codex", &[claude]).contains("harness codex"));
        assert!(err(true, "claude", &[claude, opencode]).contains("exactly one"));
        assert!(err(false, "claude", &[claude]).contains("a checks step runs no adapter"));
        assert_eq!(acp_kit(false, "claude", &[jdk]).unwrap(), None);
        let mut bare = claude.clone();
        bare.harnesses.clear();
        assert_eq!(
            err(true, "claude", &[&bare]),
            "kits: claude-acp names no harness; an ACP kit names the one it serves in harnesses.txt"
        );
        // The ACP kits are headless only: the dashboard never offers them.
        for name in ["claude-acp", "opencode-acp"] {
            assert!(
                catalog.headless.iter().any(|a| a.kit.name == name),
                "{name}"
            );
            assert!(catalog.addons.iter().all(|a| a.kit.name != name), "{name}");
        }
        assert!(catalog.all_addons().filter(|a| a.kit.acp.is_some()).count() == 2);
    }

    #[cfg(unix)]
    #[test]
    fn the_check_wrapper_keeps_the_run_dir_private_and_the_umask_of_the_check() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testkit::scratch("check-wrapper");
        let run_dir = dir.join("run");
        let umask = |argv: &[&str]| {
            let out = std::process::Command::new("sh")
                .args(argv)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let run = run_dir.display().to_string();
        let inside = umask(&["-c", CHECK_WRAPPER, "sh", &run, "sh", "-c", "umask"]);
        assert_eq!(inside, umask(&["-c", "umask"]));
        let mode = std::fs::metadata(&run_dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(run_dir.join("pid").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn after_ends_at_the_next_ctrl_c_after_the_work_stopped() {
        assert_eq!(
            after_stop_at(0),
            2,
            "the first press stops the work, not after"
        );
        assert_eq!(after_stop_at(1), 2);
        assert_eq!(
            after_stop_at(2),
            3,
            "a press that skipped the grace window does not skip after"
        );
    }

    #[test]
    fn a_checks_workdir_is_in_the_workspace_or_a_mount() {
        let checks = r#"{"name": "c-1", "backend": "claude-anthropic", "workspace": "/w",
          "network": false, "work": {"checks": [{"workdir": "app", "argv": ["npm", "test"], "env": {"CI": "1"}}]},
          "timeout_seconds": 5}"#;
        let spec = Spec::parse(checks).unwrap();
        assert!(spec.network == Network::Off && !spec.is_agent());
        let abs = checks.replacen("\"app\"", "\"/app\"", 1);
        assert!(Spec::parse(&abs).unwrap_err().contains("relative"));
        let in_ws = checks.replacen("\"app\"", "\"/w/app\"", 1);
        assert!(Spec::parse(&in_ws).is_ok());
        let empty = checks.replacen("[\"npm\", \"test\"]", "[]", 1);
        assert!(Spec::parse(&empty).unwrap_err().contains("argv is empty"));
    }

    const FIXED: &str = r#"{"name": "sf-2", "backend": "claude-anthropic", "kits": ["claude-acp"], "workspace": "/w",
      "mounts": [{"path": "/second"}],
      "work": {"agent": {},
               "before": [{"workdir": "", "argv": ["git", "status"]}],
               "after": [{"workdir": "/second/repo", "argv": ["git", "bundle"]}, {"workdir": "app", "argv": ["true"]}]},
      "timeout_seconds": 600}"#;

    #[test]
    fn before_and_after_and_their_reserve() {
        let spec = Spec::parse(FIXED).unwrap();
        assert_eq!(spec.work.before.len(), 1);
        assert_eq!(spec.work.after.len(), 2);
        assert_eq!(
            spec.after_reserve(),
            Duration::from_secs(AFTER_RESERVE_SECONDS)
        );
    }

    #[test]
    fn the_after_reserve_must_leave_the_work_time() {
        let checks = FIXED.replacen(
            "\"agent\": {}",
            "\"checks\": [{\"workdir\": \"\", \"argv\": [\"true\"]}]",
            1,
        );
        let reserve = |r: &str, t: &str| {
            checks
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
        let short = checks.replacen("\"timeout_seconds\": 600", "\"timeout_seconds\": 60", 1);
        assert!(Spec::parse(&short).is_err());
        let lone = SPEC.replacen(
            "\"work\": {",
            "\"work\": {\"after_reserve_seconds\": 5, ",
            1,
        );
        assert!(Spec::parse(&lone).unwrap_err().contains("needs work.after"));
    }

    #[test]
    fn a_workdir_may_name_a_mount_but_nothing_outside() {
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
        let err = denies(&wild, &strings(&["api.example.com"]), true).unwrap_err();
        assert!(err.contains("allowed host api.example.com"), "{err}");
        assert!(denies(&strings(&["**"]), &strings(&["api.anthropic.com"]), true).is_err());
        assert_eq!(
            denies(&wild, &[], true).unwrap(),
            strings(&["*.example.com"])
        );
        // A wildcard that covers no allowed host is denied: a local engine beside npm's hosts.
        let engine = strings(&["*.npmjs.org", "registry.npmjs.org", "localhost:11434"]);
        assert_eq!(
            denies(&engine, &strings(&["localhost:11434"]), true).unwrap(),
            strings(&["*.npmjs.org", "registry.npmjs.org", "localhost:80"])
        );
        assert_eq!(
            denies(&wild, &strings(&["api.anthropic.com"]), true).unwrap(),
            strings(&["*.example.com", "api.anthropic.com:80"])
        );
    }

    const OPEN: &str = r#"{"name": "sf-open", "backend": "claude-anthropic", "kits": ["claude-acp"], "workspace": "/w",
      "network": "open", "deny_hosts": ["github.com", "api.github.com", "*.githubusercontent.com", "git.example.org:8443"],
      "host_ports": [8080],
      "work": {"agent": {}},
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
        // `true` and `false` write back as they were, so a spec's digest stays.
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
    fn an_open_spec_is_refused_with_allow_hosts_or_with_bad_fields() {
        let err = |text: &str| Spec::parse(text).unwrap_err();
        let listed = OPEN.replacen(
            "\"network\"",
            "\"allow_hosts\": [\"api.anthropic.com\"], \"network\"",
            1,
        );
        assert!(err(&listed).contains("allow_hosts must be empty"));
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
        let dir = crate::testkit::scratch("slots");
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
        let dir = crate::testkit::scratch("proof-race");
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
        // An entry with a port, a local engine's, is probed on that port.
        let engine: Vec<String> = probes(&strings(&["localhost:11434"]), &[], true)
            .iter()
            .map(|p| format!("{} {} {}", p.protocol, p.target, p.must_allow))
            .collect();
        assert_eq!(
            engine,
            [
                "tcp localhost:11434 true",
                "tcp localhost:80 false",
                "udp localhost:11434 false"
            ]
        );
        assert_eq!(port_of("https://api.example.com:8443/v1"), Some(8443));
        assert_eq!(port_of("api.example.com"), None);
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

    const READ_ONLY: &str = r#""read_only_hosts": ["registry.npmjs.org"], "work""#;

    #[test]
    fn read_only_hosts_parse_with_network_true_and_open() {
        let hosts = Spec::parse(&SPEC.replacen("\"work\"", READ_ONLY, 1)).unwrap();
        assert_eq!(hosts.read_only(), strings(&["registry.npmjs.org"]));
        let open = Spec::parse(&OPEN.replacen("\"work\"", READ_ONLY, 1)).unwrap();
        assert_eq!(open.read_only(), strings(&["registry.npmjs.org"]));
        let doc = serde_json::to_value(&hosts).unwrap();
        assert_eq!(doc["read_only_hosts"][0], "registry.npmjs.org");
        let none = serde_json::to_value(Spec::parse(SPEC).unwrap()).unwrap();
        assert!(none.get("read_only_hosts").is_none());
    }

    #[test]
    fn read_only_hosts_refuse_what_is_no_plain_host_or_is_listed_elsewhere() {
        let err = |base: &str, hosts: &str| {
            let field = format!(r#""read_only_hosts": {hosts}, "work""#);
            Spec::parse(&base.replacen("\"work\"", &field, 1)).unwrap_err()
        };
        for (bad, why) in [
            ("*.npmjs.org", "wildcard"),
            ("registry.npmjs.org:443", "port"),
            ("registry.npmjs.org/x", "path"),
            ("https://registry.npmjs.org", "scheme"),
            ("registry npmjs.org", "whitespace"),
            ("", "empty"),
        ] {
            let e = err(SPEC, &format!("[{bad:?}]"));
            assert!(
                e.contains("read_only_hosts") && e.contains(why),
                "{bad}: {e}"
            );
            assert!(e.contains(&format!("{bad:?}")), "{bad}: {e}");
        }
        let e = err(SPEC, r#"["API.anthropic.com"]"#);
        assert!(e.contains("also in allow_hosts"), "{e}");
        let e = err(SPEC, r#"["github.com"]"#);
        assert!(e.contains("also in probe_hosts"), "{e}");
        let e = err(OPEN, r#"["api.github.com"]"#);
        assert!(e.contains("in deny_hosts (api.github.com)"), "{e}");
        let e = err(OPEN, r#"["raw.githubusercontent.com"]"#);
        assert!(e.contains("in deny_hosts (*.githubusercontent.com)"), "{e}");
        let off = SPEC.replacen("\"work\"", "\"network\": false, \"work\"", 1);
        let e = err(&off, r#"["registry.npmjs.org"]"#);
        assert!(e.contains("read_only_hosts needs network"), "{e}");
        let empty = off.replacen("\"work\"", r#""read_only_hosts": [], "work""#, 1);
        assert!(Spec::parse(&empty).is_ok());
    }

    #[test]
    fn the_inner_up_denies_exactly_what_the_step_proves() {
        use crate::headless::{up_denies, Args, UP_SWITCHES, UP_VALUES};
        let kit = strings(&["api.anthropic.com", "claude.ai", "mcp-proxy.anthropic.com"]);
        for text in [SPEC, OPEN] {
            let spec = Spec::parse(text).unwrap();
            let deny = match spec.network {
                Network::Open => open_denies(&kit, &spec.deny_hosts),
                network => denies(&kit, &spec.allow_hosts, network.reaches()),
            }
            .unwrap();
            let argv = up_args(&spec, &[], &deny, Path::new("/w"));
            let at = argv.iter().position(|a| a == "--no-deny-set").unwrap();
            assert_eq!(argv[at + 1], crate::deny_sets::ACCOUNTS);
            let args = Args::parse(&argv, UP_SWITCHES, UP_VALUES).unwrap();
            let needed = crate::deny_sets::needed_for(&spec.backend, &kit, &[]);
            let inner = up_denies(&args, &spec.backend, &needed).unwrap();
            assert_eq!(inner, deny, "{argv:?}");
        }
    }

    #[test]
    fn read_only_hosts_go_to_up_and_stay_out_of_every_deny() {
        let spec = Spec::parse(&SPEC.replacen("\"work\"", READ_ONLY, 1)).unwrap();
        let kit = strings(&["api.anthropic.com", "registry.npmjs.org", "claude.ai"]);
        let deny = denies_keeping(&kit, &spec.allow_hosts, &spec.read_only(), true).unwrap();
        assert_eq!(
            deny,
            strings(&["claude.ai", "api.anthropic.com:80", "registry.npmjs.org:80"])
        );
        let not_in_kit = strings(&["api.anthropic.com", "claude.ai"]);
        assert_eq!(
            denies_keeping(&not_in_kit, &spec.allow_hosts, &spec.read_only(), true).unwrap(),
            strings(&["claude.ai", "api.anthropic.com:80"])
        );
        let argv = up_args(&spec, &[], &deny, Path::new("/w"));
        let at = argv.iter().position(|a| a == "--read-only-host").unwrap();
        assert_eq!(argv[at + 1], "registry.npmjs.org");
        assert_eq!(argv.iter().filter(|a| *a == "--read-only-host").count(), 1);
        for (i, a) in argv.iter().enumerate() {
            if a == "--deny-network" && argv[i + 1].contains("registry.npmjs.org") {
                assert_eq!(argv[i + 1], "registry.npmjs.org:80", "{argv:?}");
            }
        }
        let wild = strings(&["*.npmjs.org"]);
        let e = denies_keeping(&wild, &[], &spec.read_only(), true).unwrap_err();
        assert!(e.contains("allowed host registry.npmjs.org"), "{e}");
        assert_eq!(
            denies_keeping(&kit, &spec.allow_hosts, &[], true).unwrap(),
            denies(&kit, &spec.allow_hosts, true).unwrap()
        );
        let plain = Spec::parse(SPEC).unwrap();
        assert!(
            !up_args(&plain, &[], &deny, Path::new("/w")).contains(&"--read-only-host".to_string())
        );
        assert_eq!(
            sbx::read_only_argvs(&[], "sf-1", &spec.read_only()),
            vec![
                strings(&[
                    "sbx",
                    "policy",
                    "allow",
                    "network",
                    "--sandbox",
                    "sf-1",
                    "registry.npmjs.org:443",
                ]),
                strings(&[
                    "sbx",
                    "policy",
                    "deny",
                    "network",
                    "--sandbox",
                    "sf-1",
                    "registry.npmjs.org",
                    "--method",
                    "POST,PUT,PATCH,DELETE",
                    "--path",
                    "/**",
                ]),
            ]
        );
    }

    #[test]
    fn read_only_hosts_are_probed_reachable_on_443_and_closed_on_80() {
        let spec = Spec::parse(&SPEC.replacen("\"work\"", READ_ONLY, 1)).unwrap();
        let plain = Spec::parse(SPEC).unwrap().probes();
        let probes = spec.probes();
        assert_eq!(probes[..plain.len()], plain[..]);
        assert_eq!(
            probes[plain.len()..],
            [
                Probe {
                    protocol: "tcp",
                    target: "registry.npmjs.org:443".into(),
                    must_allow: true,
                },
                Probe {
                    protocol: "tcp",
                    target: "registry.npmjs.org:80".into(),
                    must_allow: false,
                }
            ]
        );
        let open = Spec::parse(&OPEN.replacen("\"work\"", READ_ONLY, 1)).unwrap();
        assert!(open.probes().contains(&Probe {
            protocol: "tcp",
            target: "registry.npmjs.org:443".into(),
            must_allow: true,
        }));
    }

    /// `sbx policy ls sf-1 --json` rows in the measured shape (`sbx.rs`'s `rules_fixture`).
    fn read_only_rules(rows: &[(&str, &str)]) -> Vec<sbx::PolicyRule> {
        let rows: Vec<String> = rows
            .iter()
            .enumerate()
            .map(|(i, (scope, methods))| {
                let methods: Vec<String> = methods.split(',').map(|m| format!("{m:?}")).collect();
                format!(
                    r#"{{"id":"r{i}","name":"r{i}","scope":"{scope}","applies_to":"{scope}","resource_type":"http","decision":"deny","resources":["registry.npmjs.org"],"origin":"scoped","status":"active","editable":true,"provenance":{{"created_via":"added"}},"methods":[{}],"http_targets":[{{"host":"registry.npmjs.org","path":"/**"}}]}}"#,
                    methods.join(",")
                )
            })
            .collect();
        serde_json::from_str(&format!("[{}]", rows.join(","))).unwrap()
    }

    #[test]
    fn read_only_proof_passes_only_with_the_full_deny_on_this_sandbox() {
        let hosts = strings(&["registry.npmjs.org"]);
        let check =
            |rows: &[(&str, &str)]| read_only_checks(&read_only_rules(rows), "sf-1", &hosts);
        let ok = check(&[("sandbox:sf-1", "POST,PUT,PATCH,DELETE")]);
        assert_eq!(
            ok,
            [ReadOnlyCheck {
                host: "registry.npmjs.org".into(),
                methods: vec!["POST", "PUT", "PATCH", "DELETE"],
                ok: true,
            }]
        );
        assert_eq!(
            serde_json::to_value(&ok).unwrap(),
            serde_json::json!([{"host": "registry.npmjs.org", "methods": ["POST", "PUT", "PATCH", "DELETE"], "ok": true}])
        );
        for rows in [
            vec![],
            vec![("sandbox:sf-1", "POST")],
            vec![("sandbox:other", "POST,PUT,PATCH,DELETE")],
            vec![("global", "POST,PUT,PATCH,DELETE")],
        ] {
            let result = check(&rows);
            assert_eq!(result.len(), 1);
            assert!(!result[0].ok, "{rows:?}");
        }
        assert!(read_only_checks(&read_only_rules(&[]), "sf-1", &[]).is_empty());
    }

    #[test]
    fn read_only_hosts_change_the_proof_key_and_leave_the_old_key() {
        let rules = [rule("sandbox:x", "allow", &["a"])];
        let probes = probes(&strings(&["a"]), &[], true);
        let old = proof_key(&rules, &probes, Network::Hosts, &[]);
        assert_eq!(
            old,
            proof_key_read_only(&rules, &probes, Network::Hosts, &[], &[])
        );
        let mut doc = serde_json::json!({
            "protocol": PROOF_FORMAT,
            "network": Network::Hosts,
            "deny_hosts": Vec::<String>::new(),
            "rules": [rule_facts(&rules[0]).to_string()],
            "probes": probes,
        });
        assert_eq!(old, sha256_hex(doc.to_string().as_bytes()));
        let with = proof_key_read_only(
            &rules,
            &probes,
            Network::Hosts,
            &[],
            &strings(&["registry.npmjs.org"]),
        );
        assert_ne!(old, with);
        doc["read_only_hosts"] = serde_json::json!(["registry.npmjs.org"]);
        assert_eq!(with, sha256_hex(doc.to_string().as_bytes()));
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
        let dir = crate::testkit::scratch("proofs");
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
        emit.acp(r#"{"jsonrpc": "2.0", "b": 1.50, "a": 2}"#);
        emit.finish();
        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        // The envelope carries the message as it came, not re-serialised.
        assert!(
            text.lines().nth(2).unwrap().starts_with(
                r#"{"kind":"acp","msg":{"jsonrpc": "2.0", "b": 1.50, "a": 2},"phase":"work","seq":3,"t":""#
            ),
            "{text}"
        );
        for (i, line) in lines.iter().enumerate() {
            assert_eq!(line["seq"], i as u64 + 1);
            assert!(line["t"].as_str().unwrap().ends_with('Z'));
            assert!(line["kind"].is_string() && line["phase"].is_string());
        }
        assert_eq!(lines[0]["kind"], "phase");
        assert_eq!(lines[0]["status"], "start");
        assert_eq!(lines[1]["argv"], serde_json::json!(["sbx", "create"]));
        assert_eq!(lines[1]["ms"], 12);
        assert_eq!(lines[2]["msg"]["b"], 1.5);
        assert_eq!(lines[2]["seq"], 3);
    }

    #[test]
    fn finishing_waits_for_a_slow_reader_but_not_for_one_that_stopped() {
        struct Slow(Arc<Mutex<Vec<u8>>>);
        impl Write for Slow {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                std::thread::sleep(Duration::from_millis(30));
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Stopped;
        impl Write for Stopped {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                loop {
                    std::thread::park();
                }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let mut slow = Emitter::new(Box::new(Slow(Arc::clone(&buffer))));
        for _ in 0..20 {
            slow.emit("test", "work", serde_json::json!({}));
        }
        assert!(slow.finish_within(Duration::from_millis(300)));
        assert_eq!(
            String::from_utf8(buffer.lock().unwrap().clone())
                .unwrap()
                .lines()
                .count(),
            20
        );

        let mut stopped = Emitter::new(Box::new(Stopped));
        stopped.emit("test", "work", serde_json::json!({}));
        let at = Instant::now();
        assert!(!stopped.finish_within(Duration::from_millis(200)));
        assert!(at.elapsed() < Duration::from_secs(5), "{:?}", at.elapsed());
        assert!(stopped.finish_within(Duration::from_millis(200)));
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
            sbx::log_epoch("2026-10-17T16:00:50-05:00"),
            sbx::log_epoch("2026-10-17T21:00:50Z")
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
    fn a_codex_step_marks_only_its_harness_hosts_expected() {
        let catalog = Catalog::load().unwrap();
        let backend = catalog.backend("codex-openai").unwrap();
        let kits = expected::kit_entries([&backend.kit]);
        let before = log(&[], &[("github.com:443", 1)]);
        let after = log(
            &[],
            &[
                ("github.com:443", 3),
                ("example.org:443", 1),
                ("chatgpt.com:443", 2),
            ],
        );
        let (blocked, _) = judge_network(&before, &after, &[]);
        assert_eq!(
            blocked,
            strings(&["chatgpt.com:443", "example.org:443", "github.com:443"])
        );
        assert_eq!(
            expected_blocked(&blocked, &after, &kits),
            [("github.com:443".to_string(), "codex-openai".to_string())],
            "a path entry never explains a row without a path"
        );
        let mut with_path = after.clone();
        with_path.blocked[2].path = Some("/backend-api/plugins/featured".into());
        assert_eq!(
            expected_blocked(&blocked, &with_path, &kits),
            [
                ("chatgpt.com:443".to_string(), "codex-openai".to_string()),
                ("github.com:443".to_string(), "codex-openai".to_string()),
            ]
        );
        assert!(expected_blocked(&blocked, &after, &Vec::new()).is_empty());
    }

    #[test]
    fn the_subcommands_and_help_name_step_and_doctor() {
        assert!(headless::is_subcommand("step"));
        assert!(headless::is_subcommand("doctor"));
        assert!(headless::HELP.contains("aisbx step --spec FILE --dir DIR"));
        assert!(headless::HELP.contains("aisbx doctor [--json]"));
        assert_eq!(main(&strings(&["--protocol"])).ok(), Some(0));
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
            "aisbx_version": "0.51.0.3",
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
        assert!(text.starts_with("aisbx 0.51.0.3\n"), "{text}");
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

    #[test]
    fn the_report_lists_the_host_run_files_once_the_work_ran_and_null_before() {
        let root = crate::testkit::scratch("step-host-run-files");
        fs::create_dir_all(root.join(".git/hooks")).unwrap();
        fs::write(root.join("Makefile"), "all:\n").unwrap();
        fs::write(root.join(".vscode-not-watched"), "").unwrap();
        let mut never = Run::default();
        never.finish_host_run(&root);
        assert_eq!(never.host_run_files(), serde_json::Value::Null);

        let mut run = Run {
            host_before: Some(host_run::snapshot(&root)),
            ..Run::default()
        };
        fs::write(root.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
        fs::write(root.join("b.gitattributes-not"), "").unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/.gitattributes"), "* filter=x\n").unwrap();
        fs::write(root.join("Makefile"), "all:\n\tfalse\n").unwrap();
        fs::write(root.join(".envrc"), "").unwrap();
        run.finish_host_run(&root);
        assert_eq!(
            run.host_run_files(),
            serde_json::json!({
                "added": [".envrc", ".git/hooks/pre-commit", "sub/.gitattributes"],
                "changed": ["Makefile"],
                "removed": [],
            })
        );
    }

    /// The golden fixtures are the contract the factory tests against: every line has the four
    /// fixed fields, the phases run in the documented order (`before` and `after` inside `work`,
    /// the session's events inside `work` too), and the reports have the documented keys.
    #[test]
    fn the_golden_fixtures_follow_the_protocol() {
        let order = [
            "refuse", "create", "prove", "log", "work", "log", "remove", "report",
        ];
        let kinds = [
            "phase",
            "sbx",
            "check",
            "warn",
            "acp",
            "stopping",
            "acp_closed",
        ];
        for name in [
            "checks.ndjson",
            "prewarmed.ndjson",
            "fixed.ndjson",
            "before-failed.ndjson",
            "open.ndjson",
            "busy.ndjson",
            "acp-claude.ndjson",
            "acp-claude-interrupt.ndjson",
            "acp-opencode.ndjson",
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
                let kind = d["kind"].as_str().unwrap();
                assert!(kinds.contains(&kind), "{name}: {line}");
                let phase = d["phase"].as_str().unwrap_or_default().to_string();
                assert!(!phase.is_empty(), "{name}");
                if ["acp", "stopping", "acp_closed"].contains(&kind) {
                    assert_eq!(phase, "work", "{name}");
                    assert_eq!(inside.first().map(String::as_str), Some("work start"));
                    assert!(!inside.iter().any(|p| p.starts_with("after")), "{name}");
                }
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
                "fixed.ndjson" => vec![
                    "work start",
                    "before start",
                    "before ok",
                    "after start",
                    // The first after entry exits 3; the second runs all the same.
                    "after fail",
                    "work fail",
                ],
                "before-failed.ndjson" => {
                    vec!["work start", "before start", "before fail", "work fail"]
                }
                "acp-claude.ndjson" => vec!["work start", "after start", "after ok", "work ok"],
                // Ctrl-C: the work ends `fail` (exit 130); after runs all the same.
                "acp-claude-interrupt.ndjson" => {
                    vec!["work start", "after start", "after ok", "work fail"]
                }
                "busy.ndjson" => vec![],
                _ => vec!["work start", "work ok"],
            };
            assert_eq!(inside, fixed, "{name}");
        }
        for (name, kind) in [
            ("checks-report.json", "checks"),
            ("fixed-report.json", "checks"),
            ("before-failed-report.json", "checks"),
            ("open-report.json", "checks"),
            ("busy-report.json", "checks"),
            ("acp-claude-report.json", "agent"),
            ("acp-claude-interrupt-report.json", "agent"),
            ("acp-opencode-report.json", "agent"),
        ] {
            let d: serde_json::Value = serde_json::from_str(&fixture(name)).unwrap();
            assert!(d.get("protocol").is_none(), "{name}: there are no versions");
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
                "sandbox_paths",
                "host_run_files",
            ] {
                assert!(d.get(key).is_some(), "{name} lacks {key}");
            }
            let host = &d["host_run_files"];
            match d["work"]["started"].as_bool() == Some(true) || d["phase"] == "work" {
                true => {
                    for key in ["added", "changed", "removed"] {
                        assert!(host[key].is_array(), "{name}: host_run_files lacks {key}");
                    }
                }
                false => assert!(host.is_null(), "{name}: no work ran"),
            }
            for key in [
                "create", "prove", "before", "work", "after", "remove", "total",
            ] {
                assert!(d["ms"][key].is_u64(), "{name} ms lacks {key}");
            }
            assert_eq!(d["work"]["kind"], kind, "{name}");
            assert!(d["work"]["started"].is_boolean(), "{name}");
            assert!(d["network"]["mode"].is_string(), "{name}");
            assert!(d["network"]["expected"].is_array(), "{name}");
            assert!(d["sandbox_paths"]["workspace"].is_string(), "{name}");
            for entry in ["before", "after"]
                .iter()
                .flat_map(|k| d["work"][k].as_array().unwrap())
            {
                for key in ["index", "argv", "workdir", "exit", "ms", "timed_out"] {
                    assert!(entry.get(key).is_some(), "{name}: an entry lacks {key}");
                }
            }
            if kind == "agent" {
                let acp = &d["work"]["acp"];
                for key in [
                    "kit",
                    "adapter",
                    "messages_in",
                    "messages_out",
                    "bytes_in",
                    "bytes_out",
                    "closed_by",
                ] {
                    assert!(acp.get(key).is_some(), "{name}: work.acp lacks {key}");
                }
                for gone in ["lines", "init_seen", "result_seen", "usage", "transport"] {
                    assert!(d["work"].get(gone).is_none(), "{name}: {gone}");
                }
            }
        }
        let failed: serde_json::Value =
            serde_json::from_str(&fixture("before-failed-report.json")).unwrap();
        assert_eq!(failed["exit"], EXIT_BEFORE);
        assert_eq!(failed["phase"], "work");
        assert_eq!(failed["work"]["started"], false);
        assert_eq!(failed["work"]["after"], serde_json::json!([]));
        let fixed: serde_json::Value = serde_json::from_str(&fixture("fixed-report.json")).unwrap();
        assert_eq!(fixed["exit"], headless::EXIT_TIMEOUT);
        assert_eq!(fixed["ok"], true);
        assert_eq!(fixed["work"]["after"][1]["exit"], 0);
        // The sessions: ended by the caller; the interrupted one cancelled in the window.
        let claude: serde_json::Value =
            serde_json::from_str(&fixture("acp-claude-report.json")).unwrap();
        assert_eq!(
            (&claude["exit"], &claude["work"]["acp"]["closed_by"]),
            (&0.into(), &"caller".into())
        );
        assert_eq!(claude["work"]["acp"]["kit"], "claude-acp");
        let interrupted: serde_json::Value =
            serde_json::from_str(&fixture("acp-claude-interrupt-report.json")).unwrap();
        assert_eq!(interrupted["exit"], headless::EXIT_INTERRUPTED);
        assert_eq!(interrupted["work"]["stopped"], "interrupt");
        assert_eq!(interrupted["work"]["acp"]["closed_by"], "caller");
        let opencode: serde_json::Value =
            serde_json::from_str(&fixture("acp-opencode-report.json")).unwrap();
        assert_eq!(opencode["work"]["acp"]["adapter"], "opencode acp");
        for name in [
            "checks-spec.json",
            "fixed-spec.json",
            "before-failed-spec.json",
            "open-spec.json",
            "busy-spec.json",
            "acp-claude-spec.json",
            "acp-claude-interrupt-spec.json",
            "acp-opencode-spec.json",
        ] {
            Spec::parse(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        // The wire logs: every message once, the adapter's in the order the caller got them.
        for name in ["acp-claude", "acp-claude-interrupt", "acp-opencode"] {
            let log: Vec<serde_json::Value> = fixture(&format!("{name}-acp.ndjson"))
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            let from_adapter: Vec<&serde_json::Value> = log
                .iter()
                .filter(|l| l["dir"] == "in")
                .map(|l| &l["msg"])
                .collect();
            let events: Vec<serde_json::Value> = fixture(&format!("{name}.ndjson"))
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            let forwarded: Vec<&serde_json::Value> = events
                .iter()
                .filter(|e| e["kind"] == "acp")
                .map(|e| &e["msg"])
                .collect();
            assert_eq!(from_adapter, forwarded, "{name}");
            assert!(log.iter().any(|l| l["dir"] == "out"), "{name}");
        }
        // The relay against the fake adapter (core/tests/step_relay.rs writes these).
        for name in [
            "relay-session",
            "relay-interrupt",
            "relay-adapter-closed",
            "relay-adapter-hygiene",
        ] {
            let events: Vec<serde_json::Value> = fixture(&format!("{name}.ndjson"))
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            for (i, e) in events.iter().enumerate() {
                assert_eq!(e["seq"], i as u64 + 1, "{name}");
                assert_eq!(e["phase"], "work", "{name}");
                assert!(kinds.contains(&e["kind"].as_str().unwrap()), "{name}");
            }
            for line in fixture(&format!("{name}-stdin.ndjson")).lines() {
                let d: serde_json::Value = serde_json::from_str(line).unwrap();
                assert_eq!(d["kind"], "acp", "{name}");
                assert_eq!(d["msg"]["jsonrpc"], "2.0", "{name}");
            }
            for line in fixture(&format!("{name}-acp.ndjson")).lines() {
                let d: serde_json::Value = serde_json::from_str(line).unwrap();
                assert!(
                    ["in", "out"].contains(&d["dir"].as_str().unwrap()),
                    "{name}"
                );
                assert!(
                    d.get("msg").is_some() || d.get("raw").is_some() || d.get("raw_b64").is_some()
                );
            }
        }
        // An open step: the mode, where it went, and its proof.
        let open: serde_json::Value = serde_json::from_str(&fixture("open-report.json")).unwrap();
        assert_eq!(open["network"]["mode"], "open");
        assert_eq!(
            open["network"]["foreign"],
            serde_json::json!(["example.com:443"])
        );
        let spec = Spec::parse(&fixture("open-spec.json")).unwrap();
        let policy: serde_json::Value = serde_json::from_str(&fixture("open-policy.json")).unwrap();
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
