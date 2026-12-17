//! `aisbx up | run | status | stop | rm`, `litellm`, `skills`, `skill-repo` and `skill`: the
//! dashboard's kits and sandboxes, driven by parameters, for scripts.
//!
//! Scripts depend on this contract: stdout carries only the payload (`up`: the sandbox name,
//! `run`: the agent's own output, `status --json`: one JSON document), and everything else goes to
//! stderr. `run` exits with the agent's own exit code or with one of the `EXIT_*` codes.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::companion_approvals::Decision;
use crate::kits::{self, Catalog, HeadlessRun, OutputFormat, Tools};
use crate::store_skills::{self, Scope, Switches};
use crate::{
    bindings, compat, deny_sets, folders, host_run, litellm, model, models, sbx, skill_repos,
    skill_select, skill_source, state, tmpfs, tokens,
};

/// Usage error: nothing ran.
pub const EXIT_USAGE: u8 = 2;
/// `--timeout` hit, as `timeout(1)`: the agent was stopped.
pub const EXIT_TIMEOUT: u8 = 124;
/// sbx or the sandbox failed, as `docker run`; for `run`, the agent never started.
pub const EXIT_SANDBOX: u8 = 125;
/// Interrupted by Ctrl-C: the agent was stopped.
pub const EXIT_INTERRUPTED: u8 = 130;

pub const HELP: &str = "\
HEADLESS USE — the same kits and names as the dashboard, for scripts:

    aisbx up --backend <kit> [options] [WORKSPACE]
        Create the sandbox unless it exists, and print its name.
        --name NAME            sbx name (default: <backend>-<folder>, as the dashboard derives it)
        --kit ADDON            stack an addon kit (repeatable)
        --token NAME           the named setup token, for --backend claude-token
        --litellm NAME         the LiteLLM connection, for the LiteLLM backends (default: the
                               only one; with several, required — never the dashboard's last)
        --local NAME           the local engine, for the *-local backends (the same rule)
        --clone                clone mode: the agent works on its own clone, your repo is read-only
        --skills MODE          off | readonly | readwrite (default: the host's skills.defaultMode)
        --deny-network HOST    keep this sandbox off a host (repeatable; deny beats every allow)
        --deny-set NAME        deny every host of a named set (repeatable): accounts (the account,
                               connector and bridge hosts, minus those the backend needs; on by
                               default) or github; a set that would close a needed host exits 2
        --no-deny-set NAME     leave out a set that is on by default: `--no-deny-set accounts`
                               keeps /login and the claude.ai connectors reachable
        --read-only-host HOST  allow HOST, deny POST/PUT/PATCH/DELETE to it (repeatable; GET
                               still carries data in path and query: deny a host not needed)
        --mount DIR[:ro]       an extra host folder at its own path, read-only with :ro (repeatable;
                               never your home folder, a folder holding it, or one with credentials)
        --cpus N, --memory SIZE    resource limits (default: 4 CPUs, 4g; `auto` for sbx's own:
                               every host CPU, half the host's memory)
        --page-size SIZE       the guest's memory page size, 4k, 16k or 64k, at creation only
                               (default: the host's where sbx has that kernel, else 4k; Apple
                               silicon takes 4k or 16k)
        --template REF         refused: every backend is a v3 kit workload, and sbx
                               builds no sandbox from a saved template under one
        --tmpfs-volumes        keep the kits' volumes in RAM: nothing of the sandbox stays on
                               disk after `aisbx rm` (sbx keeps a block volume, and no sbx command
                               deletes it), and their contents go at every stop
        --label TEXT           the label the dashboard shows
        --skill-on SKILL       switch a skill of sbx's shared store on for this sandbox
        --skill-off SKILL      switch one off for it (both repeatable; see `aisbx skills`)
        --skill REPO[#SKILL]   deprecated, use --skill-on: skills from a cached skill repo,
                               all of it or one skill (repeatable; see `aisbx skill`)
        --ssh-agent            forward the host SSH agent (off by default)
        --git-readonly         mount the workspace's .git folder read-only as well: the agent
                               reads the history but cannot commit or change hooks
        --no-host-folders      mount neither the folders of `aisbx folders` nor those the
                               workspace's companion.json names (each one approved is mounted
                               by default; while one is undecided, up exits 2 and creates nothing)
        --companion-approve DIR  approve a folder of the workspace's companion.json and
        --companion-decline DIR  decline one; remembered (repeatable)
        --companion-approve-all  approve, or decline, every folder it names
        --companion-decline-all
        --folder-on DIR        mount a folder of `aisbx folders` into this sandbox, also when
                               it is off for all sandboxes; kept for its rebuilds (repeatable)
        --folder-off DIR       leave a folder of `aisbx folders` out of this sandbox (repeatable)
        --no-mcp               no MCP servers and no tools to find the host's: the default at
                               creation; the flag only silences the note about it
        --mcp                  let the agent find and add the host's MCP servers; applied at
                               creation only (an existing sandbox keeps what it has)

    aisbx run NAME (--prompt TEXT | --prompt-file FILE|-) [options] [-- AGENT_ARGS]
        Run the agent once, non-interactively, and exit with its exit code.
        --model M, --effort E  passed to the agent
        --format F             json (default) | stream-json | text  — the agent's own output
        --timeout DUR          stop the agent after DUR (90s, 45m, 4h, 1h30m); exit 124
        --workdir DIR          start in DIR instead of the workspace root
        --no-update            skip the agent update that runs first
        --approvals MODE       dismiss (default) | keep — requests held for approval
        --report FILE          write a JSON summary of the run to FILE (on the host)
        --ssh-agent            forward the host SSH agent (off by default)
        --system-prompt TEXT   replace the agent's system prompt (Claude Code, Pi)
        --system-prompt-file FILE  the same, from a host file
        --tools LIST           only these tools (Claude Code, Pi; the agent's own names)
        --no-tools             no tools and no MCP server, bar those that AGENT_ARGS'
                               --mcp-config names (Claude Code, Pi)
        --strict-mcp           only the MCP servers in AGENT_ARGS' --mcp-config (Claude Code)
        --no-slash-commands    no slash commands or skills (Claude Code)
        --no-session           save no session (Claude Code, Pi)
        Agents: Claude Code, Codex, Antigravity (agy), Pi and OpenCode.

    aisbx step --spec FILE --dir DIR [--prewarm]
        One unit of work in a fresh sandbox, in one process: create, close the network, prove
        it, run the checks or an ACP session with the agent, read the proxy log, remove the
        sandbox, report. NDJSON events on stdout, the ACP messages to the agent on stdin, the
        artefacts in DIR; docs/step-protocol.md is the contract.
        --prewarm              create and prove only; a later step with the same spec continues
    aisbx kit build --kit NAME… [--backend B] [--json]
        Build (or find cached) the kit images a step with these kits and backend (default
        claude-anthropic) creates from, so that a step with kits_prebuilt never builds. Prints
        each kit's image, built or cached, and the image key the step looks up.
    aisbx doctor [--json] [--backend B] [--kit K[,K…]]…
        Versions, sign-in, the policy fallback, the kit folders; with --kit, whether the kit
        images of each set (one per --kit, kits separated by commas) are ready, missing or stale

    aisbx ls [--json]              every sandbox: name, status, agent, workspace, label
    aisbx kits [--json]            every kit --kit takes: name, kind, source (aisbx or user),
                                   folder; then the user kit folders searched and the ones
                                   skipped, with why (AISBX_KITS_PATH, else ~/.config/aisbx/kits)
    aisbx status NAME [--json]     state, agent, kits, held requests (exit 1 if unknown)
    aisbx stop NAME                stop it
    aisbx rm NAME [--volumes]      remove it (the workspace is never touched); sbx keeps its
                                   kit volumes for a new sandbox of that name, --volumes
                                   deletes them too
    aisbx prune-images [--dry-run] remove the kit images no sandbox runs, which sbx rm and
                                   sbx prune leave behind, then the unused untagged base
                                   images (sbx template prune), and print each: size (or
                                   unknown), then tag or reference. Images made in the last
                                   hour stay. --dry-run only prints
    aisbx prune-volumes [--dry-run] delete the kit volumes sbx keeps from removed sandboxes
                                   (the agents' earlier sessions), and print each: size (or
                                   unknown), volume, sandbox name. --dry-run only prints

    aisbx litellm ls [--json]      the LiteLLM connections: name, URL, models, key stored
    aisbx litellm add FILE.json [--key-stdin] [--replace]
        Add a connection ({\"name\", \"url\": \"https://…\"}). --key-stdin reads its key from
        stdin and stores it with sbx (never in a file or argv); the connection is written only
        once sbx stored the key, and its model list is fetched then. An existing name is
        refused unless --replace.
    aisbx litellm fetch NAME
        Fetch the connection's model list now, through its own small sandbox
        (aisbx-models-NAME), which reaches the gateway's host only.
    aisbx litellm rm NAME [--force]
        Remove a connection and its key; refused (exit 2) while a sandbox uses it, unless --force.

    aisbx local discover [--json]  the inference engines answering on this computer: the ports
                                   engine processes name, and 8080, 11434, 1234, 8000, 11234
    aisbx local add [NAME] [--port N] [--key-stdin] [--replace]
        Add the engine found on port N (without --port: the only one found that no engine
        connection is on yet) and print its name. The key: --key-stdin reads it from stdin,
        else the one the engine's process was started with (--api-key, --api-key-file), if
        any; sbx stores it for localhost. Its model list is read then.
    aisbx local ls [--json]        the local engines: name, URL, engine, models, key stored
    aisbx local fetch NAME [--key-stdin]
        Read the engine's model list now, on the host (no sandbox).
    aisbx local rm NAME [--force]  as litellm rm

    aisbx folders ls [--json]      the host folders sandboxes can mount beside their workspace,
                                   each on or off for all sandboxes
    aisbx folders add DIR [--write] [--purpose TEXT]
                      [--git REPO [--subpath SUB] [--sync-every MINUTES]]
        Add a folder, or change one listed: read-only unless --write. The purpose goes into the
        agent's instructions with the folder's path. A new folder starts off. --git clones REPO
        into DIR, which must be missing or empty; --subpath mounts only that folder of it.
        --sync-every (1 to 1440) fetches and fast-forwards it that often while the dashboard
        runs; s on the folder in F syncs it at once.
    aisbx folders on DIR           mount it into every sandbox from its next create or rebuild,
                                   as the folders its workspace's companion.json names
    aisbx folders off DIR          mount it only into sandboxes switched on for it
    aisbx folders rm DIR           drop it from the list
    aisbx folders companion ls [--workspace DIR] [--json]
        The folders the workspace's companion.json names (DIR, else the current folder): each
        approved, declined or undecided, its access and path. No sandbox is made or rebuilt on
        the workspace while one is undecided.
    aisbx folders companion approve|decline [--workspace DIR] (FOLDER ... | --all)
        Mount the folder from the next create or rebuild, or leave it out. Kept per
        companion.json; a changed path or access asks again.

    aisbx skills ls [SANDBOX] [--json]
        The skills of sbx's shared store, one line each: name, source (~/.claude/skills,
        owner/repo or -) and on or off for every sandbox; with SANDBOX also on or off for
        it, and `own` where it has its own switch. The auto-update switch is the last line,
        on stderr. --json prints one JSON document instead.
    aisbx skills on|off --global SKILL ...   switch store skills on or off for every sandbox
    aisbx skills on|off SANDBOX SKILL ...    the same for one sandbox: its own switches,
                                             which win over those for every sandbox
    aisbx skills default SANDBOX [SKILL ...] drop the sandbox's own switches (all of them
                                             without SKILL)
    aisbx skills auto-update [on|off]        print on or off, or set the daily update of
                                             the store's Git skills, which the dashboard runs
    aisbx skills update [--track REPO]       bring the skills of each repository added on K
                                             in step: new in, changed replaced, deleted out;
                                             one line per repository that changed, failed
                                             or is paused; --track keeps REPO in step from
                                             now on
    aisbx skills repo ls [--json]            the repositories the update keeps in step: the
                                             source, updating or paused, its skills
    aisbx skills repo pause|resume REPO      skip REPO in every update, or take it in again
    aisbx skills repo rm REPO                remove REPO's skills from the store (sbx skills
                                             rm) and stop keeping it in step; prints each
                                             skill removed
        Every skill is off until you switch it on. aisbx run and the dashboard link the
        skills switched on for a sandbox before its agent starts; a sandbox that mounts the
        store read-write gets every skill. A name the store does not hold yet is kept, with
        a note. The switches are store-skills.json in aisbx's state folder. Exit codes: 2 a
        refused name or a repository not kept in step, 125 no such sandbox or sbx failed, 1
        that file cannot be read or written.

    Deprecated (docs/deprecations.md#skill-repos): aisbx skill-repo, aisbx skill and
    up --skill. They keep working and warn once on stderr. Put the skills into the
    shared store with `sbx skills add REPO`, then switch them with `aisbx skills`.

    aisbx skill-repo add SOURCE [--ref REF] [--via auto|gh|ssh|token|git]
        Keep a skill repository in aisbx's list and print its id. SOURCE is owner/repo
        (GitHub), https://host/path, ssh://[user@]host/path or user@host:path — never a token
        or a URL with a user or password. --via token reads GITHUB_TOKEN at fetch time only.
    aisbx skill-repo rm ID|SOURCE      drop it from the list and delete its local cache
    aisbx skill-repo ls [--json]       the list, with the cached commit as git reports it,
                                       and the auto-update switch (last line on stderr)
    aisbx skill-repo fetch [ID|SOURCE …] [--json]
        Clone or update the local cache of each (all of them without arguments); exit 1 if
        any failed. Sandboxes take skills from the cache only (`aisbx skill`), never the remote.
        Reports, per repo, the skills added (+), removed (-) and changed (~) since the previous
        cache, and each sandbox whose selection they touch with what its next start does.
        --json prints that report as one JSON document on stdout.
    aisbx skill-repo auto-update [on|off]
        Without an argument, print on or off. On (the default): each sandbox's start brings its
        installed skills to the cached commit. Off: a start keeps installed skills as they are
        (newly selected ones still arrive, deselected ones still go); `aisbx skill sync NAME`
        updates them.

    aisbx skill add NAME REPO[#SKILL] …   select skills of a cached repo for a sandbox: REPO
                                          (an id or source) is all of its skills, REPO#SKILL one
    aisbx skill rm NAME REPO[#SKILL] …    drop them from the selection
    aisbx skill add|rm --global REPO[#SKILL] …
                                          the same for every sandbox, existing and new: global
                                          picks are merged with each sandbox's own at its sync
    aisbx skill ls [NAME] [--json]        the selection, global entries included, with each
                                          repo's cached commit
    aisbx skill sync NAME                 copy the selected skills from the cache into the
                                          sandbox and link them (also before every aisbx start,
                                          as `skill sync --start NAME`, which follows the
                                          auto-update switch)
        The selection is skill-selection.json in aisbx's state folder; add and rm only edit
        it. Exit codes: 2 a refused spec, 125 no such sandbox, 1 a failed step.

    Exit codes of run: the agent's own; 2 usage, 124 timeout, 125 sandbox failure (the agent
    never started), 130 interrupted. stdout carries only the agent's output (or, for up, the
    sandbox name); everything else goes to stderr.
";

pub fn is_subcommand(arg: &str) -> bool {
    matches!(
        arg,
        "up" | "run"
            | "step"
            | "doctor"
            | "ls"
            | "kit"
            | "kits"
            | "status"
            | "stop"
            | "rm"
            | "litellm"
            | "local"
            | "folders"
            | "skills"
            | "skill-repo"
            | "skill"
            | "prune-images"
            | "prune-volumes"
    )
}

/// The command lines core's own jobs run as this very binary ([`job_argv`]), by their first
/// words. `aisbx` takes every subcommand; `aisbx-ui` hands only these to [`exit`].
pub const JOB_COMMANDS: [&[&str]; 4] = [
    &["skill"],
    &["skills", "update"],
    &["local", "fetch"],
    &["prune-images"],
];

/// Whether `args` start with one of [`JOB_COMMANDS`].
pub fn is_job_command<S: AsRef<str>>(args: &[S]) -> bool {
    JOB_COMMANDS.iter().any(|words| {
        args.len() >= words.len() && words.iter().zip(args).all(|(w, a)| a.as_ref() == *w)
    })
}

/// A job step's command line that runs this very binary with `args`, one of [`JOB_COMMANDS`].
pub fn job_argv(args: &[&str]) -> Vec<String> {
    debug_assert!(
        is_job_command(args),
        "{args:?} is not in JOB_COMMANDS: aisbx-ui would take it for its FOLDER"
    );
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "aisbx".to_string());
    std::iter::once(exe)
        .chain(args.iter().map(|a| a.to_string()))
        .collect()
}

/// Run [`main`], then exit the process with its code.
pub fn exit(args: &[String]) -> ! {
    std::process::exit(main(args).into())
}

/// Run one subcommand and hand back the process exit code.
pub fn main(args: &[String]) -> u8 {
    let (cmd, rest) = args.split_first().expect("dispatched on a subcommand");
    if runs_sandboxes(cmd) {
        telemetry_off_by_default();
        if let Some(line) = compat::no_telemetry_env_warning(compat::no_telemetry_env_found()) {
            eprintln!("{line}");
        }
        legacy_secret_headers();
    }
    if let Some(line) = skill_repos_note(cmd, rest) {
        eprintln!("{line}");
    }
    #[allow(deprecated)]
    let result = match cmd.as_str() {
        "up" => up(rest),
        "run" => run(rest),
        "step" => crate::step::main(rest),
        "doctor" => doctor(rest),
        "ls" => ls(rest),
        "kit" => crate::kit_build::main(rest),
        "kits" => kits_cmd(rest),
        "status" => status(rest),
        "stop" => stop(rest),
        "rm" => rm(rest),
        "litellm" => litellm_cmd(rest),
        "local" => local_cmd(rest),
        "folders" => folders_cmd(&state::state_dir(), rest, &mut std::io::stdout()),
        "skills" => skills_cmd(rest),
        "skill-repo" => skill_repo(rest),
        "skill" => skill(rest),
        "prune-images" => prune_images(rest),
        "prune-volumes" => prune_volumes(rest),
        other => Err(Fail::usage(format!("unknown subcommand: {other}"))),
    };
    match result {
        Ok(code) => code,
        Err(fail) => {
            // One line, not the help: the help would bury the reason in the last lines of stderr.
            eprintln!("aisbx: {}", fail.message);
            if fail.code == EXIT_USAGE {
                eprintln!("aisbx: usage: `aisbx --help`");
            }
            fail.code
        }
    }
}

/// The deprecation line `skill-repo` and `skill` print on stderr once per run
/// ([`compat::skill_repos_warning`]); none for aisbx's own pre-start sync, and none for another
/// command.
fn skill_repos_note(cmd: &str, rest: &[String]) -> Option<String> {
    match cmd {
        "skill-repo" => Some(compat::skill_repos_warning(cmd)),
        "skill" if !compat::skill_repos_quiet(rest) => Some(compat::skill_repos_warning(cmd)),
        _ => None,
    }
}

/// The subcommands that drive sandboxes, before which sbx's telemetry is turned off where nobody
/// chose a value.
fn runs_sandboxes(cmd: &str) -> bool {
    matches!(cmd, "up" | "run" | "step" | "ls" | "status" | "stop" | "rm")
}

/// [`sbx::disable_telemetry_by_default`], said on stderr; a failure only warns.
fn telemetry_off_by_default() {
    match sbx::disable_telemetry_by_default() {
        Ok(true) => eprintln!("aisbx: {}", crate::app::TELEMETRY_TURNED_OFF_HEADLESS),
        Ok(false) => {}
        Err(e) => eprintln!("aisbx: warning: could not turn sbx's telemetry off ({e:#})"),
    }
}

/// [`crate::local::KEY_NOT_SENT`] on stderr, unless sbx sends stored keys to this computer over
/// HTTP ([`sbx::local_keys_sent`]).
fn key_not_sent_warning() {
    if !sbx::local_keys_sent() {
        eprintln!("aisbx: warning: {}", crate::local::KEY_NOT_SENT);
    }
}

/// [`sbx::bind_legacy_secret_headers`], said on stderr; a failure only warns.
fn legacy_secret_headers() {
    match sbx::bind_legacy_secret_headers() {
        Ok(bound) => {
            if let Some(text) = crate::app::secret_headers_bound(&bound) {
                eprintln!("aisbx: {text}");
            }
        }
        Err(e) => eprintln!("aisbx: warning: could not bind the headers of a stored key ({e:#})"),
    }
}

#[derive(Debug)]
pub(crate) struct Fail {
    pub(crate) code: u8,
    pub(crate) message: String,
}

impl Fail {
    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_USAGE,
            message: message.into(),
        }
    }

    pub(crate) fn sandbox(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_SANDBOX,
            message: message.into(),
        }
    }

    /// Exit 1: the command ran and did not work out.
    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }
}

pub(crate) type Outcome = Result<u8, Fail>;

// --- argument parsing ------------------------------------------------------------------------------

/// A minimal `--flag value` / `--flag=value` / positional parser; `--` ends the options, and what
/// follows is kept verbatim (for `run`, the agent's own arguments).
#[derive(Debug, Default)]
pub(crate) struct Args {
    flags: Vec<(String, Option<String>)>,
    pub(crate) positional: Vec<String>,
    pub(crate) trailing: Vec<String>,
}

impl Args {
    pub(crate) fn parse(raw: &[String], switches: &[&str], valued: &[&str]) -> Result<Self, Fail> {
        let mut out = Self::default();
        let mut it = raw.iter();
        while let Some(arg) = it.next() {
            if arg == "--" {
                out.trailing = it.by_ref().cloned().collect();
                break;
            }
            let Some(body) = arg.strip_prefix("--") else {
                if arg.starts_with('-') && arg.len() > 1 {
                    return Err(Fail::usage(format!("unknown option: {arg}")));
                }
                out.positional.push(arg.clone());
                continue;
            };
            let (key, inline) = match body.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (body, None),
            };
            if switches.contains(&key) {
                if inline.is_some() {
                    return Err(Fail::usage(format!("--{key} takes no value")));
                }
                out.flags.push((key.to_string(), None));
            } else if valued.contains(&key) {
                let value = match inline {
                    Some(v) => v,
                    None => it
                        .next()
                        .cloned()
                        .ok_or_else(|| Fail::usage(format!("--{key} needs a value")))?,
                };
                out.flags.push((key.to_string(), Some(value)));
            } else {
                return Err(Fail::usage(format!("unknown option: --{key}")));
            }
        }
        Ok(out)
    }

    pub(crate) fn has(&self, key: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == key)
    }

    pub(crate) fn one(&self, key: &str) -> Result<Option<String>, Fail> {
        let mut values = self.all(key);
        match values.len() {
            0 => Ok(None),
            1 => Ok(values.pop()),
            _ => Err(Fail::usage(format!("--{key} given more than once"))),
        }
    }

    pub(crate) fn all(&self, key: &str) -> Vec<String> {
        self.flags
            .iter()
            .filter(|(k, _)| k == key)
            .filter_map(|(_, v)| v.clone())
            .collect()
    }

    /// The single positional `NAME` the sandbox commands take.
    fn name(&self) -> Result<String, Fail> {
        match self.positional.as_slice() {
            [name] => Ok(name.clone()),
            [] => Err(Fail::usage("which sandbox? Pass its name")),
            more => Err(Fail::usage(format!(
                "one sandbox name, not {}",
                more.join(" ")
            ))),
        }
    }
}

/// `sbx` that never asks ([`sbx::no_input`]: no person answers a headless run), without the host
/// SSH agent unless `ssh_agent`: sbx forwards the agent of every client that creates, starts or
/// joins a sandbox.
pub(crate) fn sbx_command(argv: &[String], ssh_agent: bool) -> Command {
    let argv = sbx::no_input(argv);
    let (program, args) = argv.split_first().expect("an argv names its program");
    let mut cmd = crate::proc::command(program);
    cmd.args(args);
    if !ssh_agent {
        cmd.env_remove("SSH_AUTH_SOCK");
    }
    cmd
}

/// The model fetcher's steps ([`crate::model_fetch::steps`]) as a headless fetch runs them: never
/// asking, like every headless sbx call.
fn fetch_steps(conn: &litellm::Connection, kit: &Path, exists: bool) -> Vec<crate::job::Step> {
    crate::model_fetch::steps(conn, kit, exists)
        .into_iter()
        .map(|mut step| {
            step.argv = sbx::no_input(&step.argv);
            step
        })
        .collect()
}

/// A child's stdout routed to our stderr, so stdout stays what the contract says it is.
pub(crate) fn stderr_stdio() -> Stdio {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        if let Ok(fd) = std::io::stderr().as_fd().try_clone_to_owned() {
            return Stdio::from(fd);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        if let Ok(handle) = std::io::stderr().as_handle().try_clone_to_owned() {
            return Stdio::from(handle);
        }
    }
    Stdio::null()
}

/// Run an sbx step whose output belongs on stderr, and say whether it succeeded.
pub(crate) fn step(argv: &[String], ssh_agent: bool) -> std::io::Result<ExitStatus> {
    sbx_command(argv, ssh_agent)
        .stdin(Stdio::null())
        .stdout(stderr_stdio())
        .stderr(Stdio::inherit())
        .status()
}

/// Runs `cmd`, a `sbx create`, as [`step`] does, its stderr passed on line by line, and says
/// whether sbx refused it for the storage an older sbx kept ([`sbx::LEGACY_STORAGE`]).
pub(crate) fn create_step(mut cmd: Command) -> std::io::Result<(ExitStatus, bool)> {
    use std::io::BufRead;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(stderr_stdio())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut refused = false;
    if let Some(err) = child.stderr.take() {
        let mut reader = std::io::BufReader::new(err);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            let _ = std::io::stderr().write_all(&line);
            refused |= String::from_utf8_lossy(&line).contains(sbx::LEGACY_STORAGE);
            line.clear();
        }
    }
    Ok((child.wait()?, refused))
}

/// Creates with `argv` over `kit_dirs` through `run`; when sbx refuses for the storage an older
/// sbx kept under the name, creates once more from the relocated copies ([`crate::relocate`]).
/// Each argv is echoed on stderr first.
pub(crate) fn create_trying_relocated(
    kit_dirs: &[PathBuf],
    argv: impl Fn(&[PathBuf]) -> Vec<String>,
    mut run: impl FnMut(&[String]) -> std::io::Result<(ExitStatus, bool)>,
) -> std::io::Result<ExitStatus> {
    let first = argv(kit_dirs);
    eprintln!("aisbx: {}", first.join(" "));
    let (status, refused) = run(&first)?;
    if status.success() || !refused || crate::relocate::targets(kit_dirs) == kit_dirs {
        return Ok(status);
    }
    eprintln!("aisbx: {}", crate::relocate::NOTE);
    let moved =
        crate::relocate::copies(kit_dirs).map_err(|e| std::io::Error::other(format!("{e:#}")))?;
    let again = argv(&moved);
    eprintln!("aisbx: {}", again.join(" "));
    run(&again).map(|(status, _)| status)
}

/// Run an sbx step quietly; `true` when it exited 0.
pub(crate) fn quiet(argv: &[String]) -> bool {
    sbx_command(argv, false)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The agent's headless command line for `run`, or the usage error that stops `run` before it
/// starts anything.
pub(crate) fn agent_argv(
    name: &str,
    agent: &str,
    run: &HeadlessRun<'_>,
) -> Result<Vec<String>, Fail> {
    if run.effort.is_some() && !kits::accepts_effort(agent) {
        return Err(Fail::usage(format!(
            "{name} runs {agent:?}; OpenCode has no effort flag: drop --effort"
        )));
    }
    if let Some(option) = kits::unsupported_run_option(agent, run) {
        return Err(Fail::usage(format!(
            "{name} runs {agent:?}, whose headless command has no flag for {option}: drop {option}"
        )));
    }
    kits::headless_argv(agent, run).ok_or_else(|| {
        Fail::usage(format!(
            "{name} runs {agent:?}; headless runs know Claude Code, Codex, agy, Pi and OpenCode"
        ))
    })
}

pub(crate) fn find(name: &str) -> Result<Option<sbx::LsEntry>, Fail> {
    let list = sbx::list().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    Ok(list.into_iter().find(|e| e.name == name))
}

// --- up --------------------------------------------------------------------------------------------

fn up(raw: &[String]) -> Outcome {
    let name = up_inner(raw)?;
    println!("{name}");
    Ok(0)
}

pub(crate) const UP_SWITCHES: &[&str] = &[
    "clone",
    "ssh-agent",
    "tmpfs-volumes",
    "git-readonly",
    "no-host-folders",
    "no-mcp",
    "mcp",
    "companion-approve-all",
    "companion-decline-all",
];

pub(crate) const UP_VALUES: &[&str] = &[
    "backend",
    "name",
    "kit",
    "token",
    "litellm",
    "local",
    "skills",
    "deny-network",
    "deny-set",
    "no-deny-set",
    "read-only-host",
    "mount",
    "cpus",
    "memory",
    "page-size",
    "label",
    "template",
    "skill",
    "skill-on",
    "skill-off",
    "folder-on",
    "folder-off",
    "companion-approve",
    "companion-decline",
];

/// The create-time denies of `up`: `--deny-network`, then the hosts of the deny sets
/// (docs/network.md, *Deny sets*) for a backend that needs `needed`, each host once.
pub(crate) fn up_denies(
    args: &Args,
    backend: &str,
    needed: &[String],
) -> Result<Vec<String>, Fail> {
    let sets = deny_sets::resolve(
        &args.all("deny-set"),
        &args.all("no-deny-set"),
        backend,
        needed,
    )
    .map_err(Fail::usage)?;
    Ok(deny_sets::merge(&args.all("deny-network"), &sets))
}

/// `up` without its one line of stdout: the sandbox's name, created or reused. `aisbx step`
/// creates its sandbox through it, so both commands make the same sandbox from the same flags.
pub(crate) fn up_inner(raw: &[String]) -> Result<String, Fail> {
    let args = Args::parse(raw, UP_SWITCHES, UP_VALUES)?;
    if !args.trailing.is_empty() {
        return Err(Fail::usage("up takes no agent arguments"));
    }
    let page_size = page_size_arg(args.one("page-size")?)?;
    let read_only = read_only_hosts(&args)?;
    check_mcp_flags(&args)?;
    let skill_specs = args.all("skill");
    if let Some(line) = up_skill_note(&skill_specs) {
        eprintln!("{line}");
    }
    parse_specs(&skill_specs)?;
    let store_switches = store_switch_flags(&args)?;
    let catalog = Catalog::load().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    let backend_name = args.one("backend")?.ok_or_else(|| {
        Fail::usage("--backend is required (a kit in kits/, e.g. claude-anthropic)")
    })?;
    let backend = catalog.backend(&backend_name).ok_or_else(|| {
        let known: Vec<&str> = catalog
            .backends
            .iter()
            .map(|b| b.kit.name.as_str())
            .collect();
        Fail::usage(format!(
            "no backend kit {backend_name:?} — one of: {}",
            known.join(", ")
        ))
    })?;

    let mut addons: Vec<String> = Vec::new();
    for name in args.all("kit") {
        if !addons.contains(&name) {
            addons.push(name);
        }
    }
    for addon in &addons {
        if catalog.addon(addon).is_none() {
            let known: Vec<&str> = catalog.all_addons().map(|a| a.kit.name.as_str()).collect();
            return Err(Fail::usage(format!(
                "no addon kit {addon:?} — one of: {}",
                known.join(", ")
            )));
        }
    }
    if let Some(line) = compat::host_skills_warning(&addons) {
        eprintln!("{line}");
    }
    let template = template_arg(args.one("template")?, &backend_name)?;

    let token = args.one("token")?;
    let token_backend = backend.account() == Some(kits::Account::Token);
    match (&token, token_backend) {
        (None, true) => {
            return Err(Fail::usage(format!(
                "{backend_name} authenticates with a named setup token: pass --token NAME"
            )))
        }
        (Some(_), false) => {
            return Err(Fail::usage(format!(
                "--token is only for the setup-token backend, not {backend_name}"
            )))
        }
        (Some(t), true) if !sbx::token_name_ok(t) => {
            return Err(Fail::usage(
                "token names are lower-case letters, digits and dashes",
            ))
        }
        _ => {}
    }
    let kind = litellm::kind_of_backend(&backend.kit.name);
    let wanted = connection_flag(
        kind,
        args.one("litellm")?,
        args.one("local")?,
        &backend_name,
    )?;
    let connection = match (litellm::Agent::of_backend(&backend.kit.name), kind) {
        (Some(agent), Some(kind)) => {
            let all: Vec<litellm::Connection> = (litellm::load_all().into_iter())
                .filter(|c| c.kind() == kind)
                .collect();
            // Read only to name it in the "pick one" message.
            let registry = (all.len() > 1).then(state::Registry::load);
            let last = registry.as_ref().and_then(|r| r.last_litellm());
            let conn = pick_connection(&all, wanted.as_deref(), last, kind)?;
            eprintln!(
                "aisbx: {}: {} ({})",
                kind.noun(),
                conn.name,
                litellm::place(&conn.url)
            );
            if conn.is_local() && engine_key_stored(&conn) {
                key_not_sent_warning();
            }
            Some((conn, agent))
        }
        _ => None,
    };
    let extra: Vec<String> = connection
        .iter()
        .map(|(c, _)| litellm::allow_entry(c))
        .collect();
    let needed = deny_sets::needed_hosts(backend, &extra);

    let workspace = match args.positional.as_slice() {
        [] => {
            std::env::current_dir().map_err(|e| Fail::usage(format!("current directory: {e}")))?
        }
        [path] => PathBuf::from(path),
        more => {
            return Err(Fail::usage(format!(
                "one workspace, not {}",
                more.join(" ")
            )))
        }
    };
    let workspace = workspace
        .canonicalize()
        .map(sbx::plain_path)
        .map_err(|e| Fail::usage(format!("workspace {}: {e}", workspace.display())))?;

    let wanted = match args.one("name")? {
        Some(n) if valid_sandbox_name(&n) => Some(n),
        Some(n) => {
            return Err(Fail::usage(format!(
                "{n:?} is not an sbx name: letters, digits, '.' and '-', at most 63, ending in a \
                 letter or digit"
            )))
        }
        None => None,
    };
    let ssh_agent = args.has("ssh-agent");
    let tmpfs_volumes = args.has("tmpfs-volumes");
    let folder_switches = folder_switch_flags(&args, model::home_dir().as_deref())?;
    let companion_picks = companion_flags(&args)?;

    let list = sbx::list().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    let names: Vec<String> = list.iter().map(|e| e.name.clone()).collect();
    let mounted = workspace_mounts(&list, &workspace);
    let name = up_name(wanted, &backend.kit.name, &workspace, &names)?;
    if let Some(existing) = list.into_iter().find(|e| e.name == name) {
        template_reuse(&name, template.as_deref())?;
        if let Some(refusal) = reuse_refusal(&name, &existing.agent, &backend_name, &backend.agent)
        {
            return Err(Fail::usage(refusal));
        }
        let inspected = sbx::inspect(&name);
        if let (Some((conn, _)), Err(e)) = (&connection, &inspected) {
            return Err(Fail::sandbox(format!(
                "could not read {name}'s kit list ({e:#}) — cannot tell whether it is on \
                 connection {}",
                conn.name
            )));
        }
        if let (Some((conn, _)), Ok(i)) = (&connection, &inspected) {
            let on = connection_of_kits(&i.kits).map(|(c, _)| c);
            if on.as_deref() != Some(conn.name.as_str()) {
                return Err(Fail::usage(format!(
                    "a sandbox named {name} exists, but it is on {} — not connection {}; pick \
                     another --name, or `aisbx rm {name}`",
                    on.map(|c| format!("connection {c}"))
                        .unwrap_or_else(|| "no LiteLLM connection".into()),
                    conn.name
                )));
            }
        }
        match &inspected {
            Ok(i) => {
                if let Some(refusal) = volumes_refusal(&name, &i.kits, tmpfs_volumes) {
                    return Err(Fail::usage(refusal));
                }
            }
            Err(e) if tmpfs_volumes => {
                return Err(Fail::sandbox(format!(
                    "could not read {name}'s kit list ({e:#}) - cannot tell whether its volumes \
                     are in RAM"
                )))
            }
            Err(_) => {}
        }
        if !addons.is_empty() {
            let have = match &inspected {
                Ok(i) => &i.kits,
                Err(e) => {
                    return Err(Fail::sandbox(format!(
                        "could not read {name}'s kit list ({e:#}) — cannot tell whether it \
                         has {}",
                        addons.join(", ")
                    )))
                }
            };
            let missing: Vec<&kits::Addon> = missing_addons(&addons, have)
                .into_iter()
                .filter_map(|a| catalog.addon(a))
                .collect();
            if let Some(refusal) = create_time_refusal(&name, &missing) {
                return Err(Fail::usage(refusal));
            }
            add_addons(&name, &missing, tmpfs_volumes, ssh_agent)?;
            let account = model::label_account(
                backend,
                token.as_deref(),
                connection.as_ref().map(|(c, _)| c.name.as_str()),
            );
            let mut registry = state::Registry::load();
            let current = registry.display_name(&name);
            let backend = &backend.kit.name;
            if let Some(label) = label_after_add(
                &catalog,
                current,
                backend,
                account.as_deref(),
                have,
                &missing,
            ) {
                registry.set_display_name(&name, Some(label));
                if let Err(e) = registry.save() {
                    eprintln!("aisbx: could not record the sandbox's label ({e:#}) — harmless");
                }
            }
        }
        for flag in [
            "no-mcp",
            "mcp",
            "deny-set",
            "no-deny-set",
            "mount",
            "folder-on",
            "folder-off",
        ] {
            if args.has(flag) {
                eprintln!(
                    "aisbx: warning: --{flag} only applies when a sandbox is created; it cannot \
                     be checked or changed on the existing {name}"
                );
            }
        }
        if let Ok(i) = &inspected {
            warn_all(&refresh_reused(
                i,
                &existing.workspaces,
                model::home_dir().as_deref(),
                &state::state_dir(),
            ));
        }
        eprintln!("aisbx: {name} exists ({}) — reusing it", existing.status);
        readd_backend_denies(&name, &backend.kit.name, ssh_agent)?;
        make_read_only(&name, &read_only, ssh_agent)?;
        match inspected {
            Ok(inspected) => approve_credentials(&inspected.kits),
            Err(e) => eprintln!("aisbx: could not read the kit list ({e:#}) — no credential check"),
        }
        if !store_switches.is_empty() {
            set_store_switches(&state::state_dir(), &name, &store_switches, false).map_err(
                |e| {
                    Fail::failed(format!(
                        "the skill switches of {name} were not recorded ({e:#})"
                    ))
                },
            )?;
            note_not_in_store(&store_switches);
        }
        if !skill_specs.is_empty() {
            let notes =
                skill_select::add(&state::state_dir(), &name, &skill_specs).map_err(select_fail)?;
            warn_all(&notes);
            sync_after_up(&name);
        }
        return Ok(name);
    }
    let deny_network = up_denies(&args, &backend.kit.name, &needed)?;
    if let Some(refusal) = read_only_denied(&read_only, &deny_network) {
        return Err(Fail::usage(refusal));
    }
    // Checked before anything is created; recorded once the sandbox exists.
    let (skill_picks, skill_notes) =
        skill_select::prepare(&state::state_dir(), &skill_specs).map_err(select_fail)?;

    let skills =
        match args.one("skills")? {
            Some(s) => Some(sbx::SkillsMode::parse(&s).ok_or_else(|| {
                Fail::usage(format!("--skills {s:?}: off, readonly or readwrite"))
            })?),
            None => backend.shares_skills().then(sbx::skills_default_mode),
        };
    if skills == Some(sbx::SkillsMode::Readwrite) {
        eprintln!("{READWRITE_WARNING}");
    }
    let (cpus, memory) = limit_args(args.one("cpus")?, args.one("memory")?)?;
    let home = model::home_dir();
    let extra_mounts = args
        .all("mount")
        .iter()
        .map(|raw| mount_arg(raw, home.as_deref()))
        .collect::<Result<Vec<_>, _>>()?;

    if sbx::network_policy_needs_init() == Some(true) {
        return Err(Fail::sandbox(sbx::POLICY_INIT_HINT));
    }
    warn_about_host(
        backend,
        token.as_deref(),
        connection.as_ref().map(|(c, _)| c),
    );

    let mut kit_dirs: Vec<PathBuf> = vec![backend.kit.dir.clone()];
    // The connection's generated kit goes right after the backend kit it configures.
    if let Some((conn, agent)) = &connection {
        let dir = litellm::ensure_kit(conn, *agent).map_err(|e| Fail::sandbox(format!("{e:#}")))?;
        kit_dirs.push(dir);
        // Claude Code's saved picks ride a kit; OpenCode and Pi have theirs in the files above.
        if let Some(dir) = claude_pins_kit(&litellm::dir(), &name, conn, *agent)? {
            kit_dirs.push(dir);
        }
    }
    for addon in catalog.all_addons() {
        if addons.iter().any(|a| a == &addon.kit.name) {
            kit_dirs.push(addon.kit.dir.clone());
        }
    }
    if let Some(token) = &token {
        let dir = tokens::ensure_kit(token).map_err(|e| Fail::sandbox(format!("{e:#}")))?;
        kit_dirs.push(dir);
    }
    // A refused package cache only warns: the sandbox works without it, only slower.
    let kit_mounts = model::kit_mounts(&addons);
    for note in &kit_mounts.notes {
        eprintln!("aisbx: warning: {note}");
    }
    let generated_mounts = kit_mounts.mounts.clone();
    let mut mounts = kit_mounts.mounts;
    if args.has("git-readonly") {
        match folders::git_guard(&workspace) {
            Some(spec) => mounts.insert(0, spec),
            None => eprintln!("aisbx: warning: --git-readonly: the workspace has no .git folder"),
        }
    }
    mounts.extend(extra_mounts);
    let (folder_plan, folder_own) = match args.has("no-host-folders") {
        true => (folders::Plan::default(), folders::Own::default()),
        false => up_folders(
            &state::state_dir(),
            &workspace,
            &folder_switches,
            &companion_picks,
            &mounted,
        )?,
    };
    for note in &folder_plan.notes {
        eprintln!("aisbx: warning: {note}");
    }
    for spec in folder_plan.sbx_specs() {
        if !mounts.contains(&spec) {
            mounts.push(spec);
        }
    }
    let git_guard = args.has("git-readonly") && folders::git_guard(&workspace).is_some();
    if let Some(dir) = folders::ensure_kit(&name, &folder_plan.folders, git_guard)
        .map_err(|e| Fail::sandbox(format!("{e:#}")))?
    {
        kit_dirs.push(dir);
    }
    // This swaps the backend kit too: its copy keeps the folder name, so the agent stays the same.
    let kit_dirs = match tmpfs_volumes {
        false => kit_dirs,
        true => {
            let copies = tmpfs::copies(&kit_dirs).map_err(|e| Fail::sandbox(format!("{e:#}")))?;
            eprintln!("aisbx: {}", ram_note(&kit_dirs, &copies));
            copies
        }
    };
    let mut beside = match model::copies_host_files(&addons) {
        true => model::mount_inventory(&state::state_dir()).map_err(stage_fail)?,
        false => Vec::new(),
    };
    let stage_dir = state::state_dir().join(model::GRADLE_PROPERTIES_STAGE_DIR);
    let addon_mount_hosts = model::mount_hosts(&generated_mounts);
    let mut own: Vec<PathBuf> = vec![workspace.clone()];
    let mut skipped_addon_mount = addon_mount_hosts.contains(&stage_dir);
    for host in model::mount_hosts(&mounts) {
        if skipped_addon_mount && host == stage_dir {
            skipped_addon_mount = false;
            continue;
        }
        own.push(host);
    }
    own.extend(model::mount_hosts(&folder_plan.sbx_specs()));
    if let Some(refusal) = model::stage_exposure_refusal(&addons, &state::state_dir(), &own) {
        return Err(Fail::usage(format!("{refusal}; nothing was created")));
    }
    beside.extend(own);
    model::stage_host_files_in(&addons, home.as_deref(), &state::state_dir(), &beside)
        .map_err(stage_fail)?;
    approve_credentials(&kit_dirs);
    let static_mcp = static_mcp_for(&args);
    if !args.has("mcp") && !args.has("no-mcp") {
        eprintln!("{}", compat::mcp_default_warning());
    }
    if let Some(line) =
        compat::accounts_default_note(&args.all("deny-set"), &args.all("no-deny-set"))
    {
        eprintln!("{line}");
    }
    let label_flag = args.one("label")?;
    let create = |kit_dirs: &[PathBuf]| {
        let kit_refs: Vec<&Path> = kit_dirs.iter().map(PathBuf::as_path).collect();
        sbx::create_argv(sbx::Create {
            name: &name,
            agent: &backend.agent,
            // The backend kit is the first of them.
            agent_kit: backend.kit.is_workload.then_some(kit_dirs[0].as_path()),
            kit_dirs: &kit_refs,
            workspace: &workspace,
            mounts: &mounts,
            clone: args.has("clone"),
            ports: &[],
            skills,
            deny_network: &deny_network,
            static_mcp: &static_mcp,
            cpus,
            memory: memory.as_deref(),
            page_size,
            template: template.as_deref(),
        })
    };
    match create_trying_relocated(&kit_dirs, create, |argv| {
        create_step(sbx_command(argv, ssh_agent))
    }) {
        Ok(status) if status.success() => {}
        Ok(status) => {
            return Err(Fail::sandbox(format!(
                "sbx create {name} failed ({status})"
            )));
        }
        Err(e) => return Err(Fail::sandbox(format!("could not run sbx: {e}"))),
    }
    after_create(
        || {
            add_backend_denies(
                &sbx::backend_deny_argvs(&backend.kit.name, &name),
                |argv| match step(argv, ssh_agent) {
                    Ok(status) if status.success() => Ok(()),
                    Ok(status) => Err(format!("{status}")),
                    Err(e) => Err(format!("could not run sbx: {e}")),
                },
            )?;
            make_read_only(&name, &read_only, ssh_agent)
        },
        || {
            // What sbx bakes in and reports nowhere — the same split the dashboard keeps.
            let mut registry = state::Registry::load();
            let account = model::label_account(
                backend,
                token.as_deref(),
                connection.as_ref().map(|(c, _)| c.name.as_str()),
            );
            let label = label_flag.unwrap_or_else(|| {
                model::auto_label(&catalog, &backend.kit.name, account.as_deref(), &addons)
            });
            registry.set_display_name(&name, Some(label));
            registry.set_clone(&name, args.has("clone"));
            registry.set_skills(&name, skills);
            registry.set_static_mcp(&name, static_mcp);
            registry.set_page_size(&name, page_size);
            registry.set_started_at(&name, state::now_epoch());
            if let Some(token) = &token {
                registry.set_last_token(token);
            }
            if let Some((conn, _)) = &connection {
                registry.set_last_litellm(&conn.name);
            }
            if let Err(e) = registry.save() {
                eprintln!(
                    "aisbx: could not record the sandbox's label and rebuild facts ({e:#}); a dashboard \
                     rebuild cannot repeat --clone, --skills, --mcp or --page-size"
                );
            }
            // A selection left under this name by an earlier sandbox is replaced, never inherited.
            let selected = !skill_picks.is_empty();
            match skill_select::replace(&state::state_dir(), &name, skill_picks) {
                Ok(()) => {
                    warn_all(&skill_notes);
                    if selected {
                        sync_after_up(&name);
                    }
                }
                Err(e) => eprintln!("aisbx: warning: the skill selection was not recorded ({e:#})"),
            }
            match set_store_switches(&state::state_dir(), &name, &store_switches, true) {
                Ok(_) => note_not_in_store(&store_switches),
                Err(e) => {
                    eprintln!(
                        "aisbx: warning: the skill switches of {name} were not recorded ({e:#})"
                    )
                }
            }
            if let Err(e) = folders::set_own(&state::state_dir(), &name, folder_own) {
                eprintln!(
                    "aisbx: warning: the folder switches of {name} were not recorded ({e:#}); a \
                     rebuild mounts the folders that are on for all sandboxes"
                );
            }
        },
    )?;
    Ok(name)
}

/// After a successful `sbx create`: add the sandbox's rules, then record what `up` keeps about
/// it also when a rule failed, so the `up` that reuses it finds the same rebuild facts.
fn after_create(
    rules: impl FnOnce() -> Result<(), Fail>,
    record: impl FnOnce(),
) -> Result<(), Fail> {
    let added = rules();
    record();
    added
}

/// The first read-only host that a create-time deny of `deny_network` closes: `up` exits 2 for
/// it, since the deny beats the allow and the host could never be reached. A wildcard that
/// [`crate::step::deny_pattern`] cannot read (`**`, `*:443`, `**.org`) counts as closing every
/// host on 443.
fn read_only_denied(read_only: &[String], deny_network: &[String]) -> Option<String> {
    let closes = |pattern: &str, host: &str| match crate::step::deny_pattern(pattern) {
        Ok(d) => d.matches(host, 443),
        Err(_) => {
            pattern.contains('*') && crate::step::port_of(pattern).is_none_or(|port| port == 443)
        }
    };
    read_only.iter().find_map(|host| {
        let pattern = deny_network.iter().find(|p| closes(p, host))?;
        Some(format!(
            "--read-only-host {host}: the sandbox denies it ({pattern}, from --deny-network or a \
             deny set), so it could never be reached; drop one of them"
        ))
    })
}

/// `--folder-on` and `--folder-off`: this sandbox's own switches for folders of `aisbx folders`,
/// each path as typed and once. A path named by both, or either with `--no-host-folders`, exits 2.
fn folder_switch_flags(args: &Args, home: Option<&Path>) -> Result<Vec<(PathBuf, bool)>, Fail> {
    let mut out: Vec<(PathBuf, bool)> = Vec::new();
    for (flag, on) in [("folder-on", true), ("folder-off", false)] {
        for raw in args.all(flag) {
            let path = folders::typed_path(&raw, home)
                .map_err(|e| Fail::usage(format!("--{flag}: {e}")))?;
            match out.iter().find(|(p, _)| p == &path) {
                Some((_, was)) if *was != on => {
                    return Err(Fail::usage(format!(
                        "--folder-on and --folder-off both name {}",
                        path.display()
                    )))
                }
                Some(_) => {}
                None => out.push((path, on)),
            }
        }
    }
    if !out.is_empty() && args.has("no-host-folders") {
        return Err(Fail::usage(
            "--folder-on and --folder-off switch folders of `aisbx folders`, which \
             --no-host-folders leaves out",
        ));
    }
    Ok(out)
}

/// Add a new sandbox's backend rules ([`sbx::backend_deny_argvs`]) one by one; the first that
/// fails stops `up` with the sandbox exit code and the rule's command.
pub(crate) fn add_backend_denies(
    argvs: &[Vec<String>],
    mut run: impl FnMut(&[String]) -> Result<(), String>,
) -> Result<(), Fail> {
    for argv in argvs {
        eprintln!("aisbx: {}", argv.join(" "));
        if let Err(why) = run(argv) {
            return Err(Fail::sandbox(format!(
                "could not add the rule `{}` ({why}); the sandbox exists without it",
                argv.join(" ")
            )));
        }
    }
    Ok(())
}

/// `up`'s `--read-only-host HOST`s, each once, checked by [`sbx::read_only_host`] (exit 2).
fn read_only_hosts(args: &Args) -> Result<Vec<String>, Fail> {
    let mut out: Vec<String> = Vec::new();
    for entry in args.all("read-only-host") {
        let host = sbx::read_only_host(&entry)
            .map_err(|e| Fail::usage(format!("--read-only-host: {e}")))?;
        if !out.contains(&host) {
            out.push(host);
        }
    }
    Ok(out)
}

/// Make `hosts` read-only for the sandbox `name`: read its rules, then add the allow and the
/// write deny that are not there yet ([`sbx::read_only_argvs`]). An unreadable rule list or a
/// failed command is the sandbox exit, naming the host.
fn make_read_only(name: &str, hosts: &[String], ssh_agent: bool) -> Result<(), Fail> {
    if hosts.is_empty() {
        return Ok(());
    }
    let rules = sbx::policy_rules(name).map_err(|e| {
        Fail::sandbox(format!(
            "could not read {name}'s rules ({e:#}) — {} not made read-only",
            hosts.join(", ")
        ))
    })?;
    add_read_only_rules(
        &sbx::read_only_argvs(&rules, name, hosts),
        |argv| match step(argv, ssh_agent) {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("{status}")),
            Err(e) => Err(format!("could not run sbx: {e}")),
        },
    )
}

/// On reuse, add the backend rules ([`sbx::backend_denies`]) that the sandbox `name` lacks, as
/// after a create; a backend without such rules reads nothing. An unreadable rule list is the
/// sandbox exit.
fn readd_backend_denies(name: &str, backend: &str, ssh_agent: bool) -> Result<(), Fail> {
    if sbx::backend_denies(backend).is_empty() {
        return Ok(());
    }
    let rules = sbx::policy_rules(name).map_err(|e| {
        Fail::sandbox(format!(
            "could not read {name}'s rules ({e:#}) — cannot tell whether its {backend} deny \
             rules are in place"
        ))
    })?;
    add_backend_denies(
        &sbx::missing_backend_deny_argvs(backend, &rules, name),
        |argv| match step(argv, ssh_agent) {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("{status}")),
            Err(e) => Err(format!("could not run sbx: {e}")),
        },
    )
}

/// Run the commands of [`make_read_only`] one by one; the first that fails stops `up` with the
/// sandbox exit code, naming its host.
pub(crate) fn add_read_only_rules(
    argvs: &[Vec<String>],
    mut run: impl FnMut(&[String]) -> Result<(), String>,
) -> Result<(), Fail> {
    for argv in argvs {
        eprintln!("aisbx: {}", argv.join(" "));
        if let Err(why) = run(argv) {
            let host = argv.get(6).map(String::as_str).unwrap_or_default();
            let host = host.strip_suffix(":443").unwrap_or(host);
            return Err(Fail::sandbox(format!(
                "read-only host {host}: could not add the rule `{}` ({why}); the sandbox \
                 exists without it",
                argv.join(" ")
            )));
        }
    }
    Ok(())
}

/// `up`'s exit for host files it did not stage: 2 for a refusal, 125 when sbx or the copy failed.
fn stage_fail(e: model::StageError) -> Fail {
    match e {
        model::StageError::Refused(text) => Fail::usage(format!("{text}; nothing was created")),
        model::StageError::Failed(text) => Fail::sandbox(format!("{text}; nothing was created")),
    }
}

/// What `up` prints on stderr before it creates a sandbox with the shared skills read-write, by
/// `--skills readwrite` or by the host's default.
pub const READWRITE_WARNING: &str = "aisbx: warning: the shared skills are read-write in this \
     sandbox: its agent can change the skills that every other sandbox loads; pass --skills \
     readonly unless you write skills in it (docs/skills.md#share-modes)";

/// The deprecation line `up --skill` prints on stderr, once however many `--skill` it has.
fn up_skill_note(specs: &[String]) -> Option<String> {
    (!specs.is_empty()).then(compat::skill_repos_up_warning)
}

/// `up`'s `--skill-on SKILL` and `--skill-off SKILL`: each store skill once, with its switch for
/// the sandbox. A name [`store_skills::valid_name`] refuses, or one given to both flags, is a
/// usage error.
fn store_switch_flags(args: &Args) -> Result<Vec<(String, bool)>, Fail> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for (flag, on) in [("skill-on", true), ("skill-off", false)] {
        for skill in skill_names(&args.all(flag), &format!("--{flag} "))? {
            match out.iter().find(|(s, _)| *s == skill) {
                Some((_, was)) if *was != on => {
                    return Err(Fail::usage(format!(
                        "--skill-on and --skill-off both name {skill}"
                    )))
                }
                Some(_) => {}
                None => out.push((skill, on)),
            }
        }
    }
    Ok(out)
}

/// Record `up`'s store-skill switches for `name` in `store-skills.json`. A new sandbox (`fresh`)
/// starts on exactly these, so none of an earlier sandbox of the name stays; a reused one keeps
/// its other own switches. A switch that matches the one for every sandbox is not kept: the
/// sandbox follows that one, as with `aisbx skills on|off SANDBOX`.
fn set_store_switches(
    state_dir: &Path,
    name: &str,
    flags: &[(String, bool)],
    fresh: bool,
) -> anyhow::Result<Switches> {
    store_skills::update(&store_skills::config_path(state_dir), |s| {
        if fresh {
            let mut own = store_skills::Own::default();
            for (skill, on) in flags {
                own.set(skill, *on, s.global(skill));
            }
            s.replace_own(name, own);
        } else {
            for (skill, on) in flags {
                s.set(Scope::Sandbox(name), skill, *on);
            }
        }
        Ok(())
    })
}

/// `up`'s note for the switched skills the store does not hold yet; nothing when sbx cannot list
/// the store.
fn note_not_in_store(flags: &[(String, bool)]) {
    if flags.is_empty() {
        return;
    }
    let skills: Vec<String> = flags.iter().map(|(s, _)| s.clone()).collect();
    if let Some(line) = sbx::skills_ls()
        .ok()
        .and_then(|store| not_in_store_note(&skills, &store.skills))
    {
        eprintln!("{line}");
    }
}

/// The fixed MCP set `up` asks sbx for: none at all, unless `--mcp` keeps sbx's default (no flag).
fn static_mcp_for(args: &Args) -> Vec<String> {
    match args.has("mcp") {
        true => Vec::new(),
        false => vec![sbx::STATIC_MCP_NONE.to_string()],
    }
}

fn check_mcp_flags(args: &Args) -> Result<(), Fail> {
    match args.has("mcp") && args.has("no-mcp") {
        true => Err(Fail::usage("--mcp and --no-mcp exclude each other")),
        false => Ok(()),
    }
}

/// `up`'s sync: its status lines go to stderr (stdout is the name), and a failure is a warning.
fn sync_after_up(name: &str) {
    match skill_select::sync(
        &state::state_dir(),
        name,
        skill_select::SyncMode::Full,
        &mut std::io::stderr(),
    ) {
        Ok(true) => {}
        Ok(false) => eprintln!(
            "aisbx: warning: the skill sync into {name} did not fully work; \
             `aisbx skill sync {name}` retries it"
        ),
        Err(e) => eprintln!("aisbx: warning: no skill sync into {name} ({e:#})"),
    }
}

/// What `up` says before it creates anything: a missing secret, and a local policy that lets more
/// out than the kits do.
fn warn_about_host(
    backend: &kits::Backend,
    token: Option<&str>,
    connection: Option<&litellm::Connection>,
) {
    match sbx::secrets() {
        Ok(secrets) => {
            if let Some(conn) = connection.filter(|c| !c.is_local()) {
                if key_stored(Some(&secrets), conn) != Some(true) {
                    eprintln!(
                        "aisbx: warning: no key is stored for connection {} on {}, so the agent \
                         will have no access — aisbx litellm add <file> --key-stdin --replace",
                        conn.name,
                        litellm::host(&conn.url)
                    );
                }
            }
            for service in backend.required_services() {
                if !secrets.has_service(&service) {
                    eprintln!(
                        "aisbx: warning: {service} is not stored on this host, so the agent will \
                         have no access — {}",
                        kits::secret_set_hint(&service)
                    );
                }
            }
            if let Some(token) = token {
                if !secrets.holds(&sbx::named_token_placeholder(token)) {
                    eprintln!(
                        "aisbx: warning: no setup token named {token:?} is stored — add it in the \
                         dashboard (S), or: sbx secret set-custom --host api.anthropic.com \
                         --placeholder {} --header Authorization --header X-Api-Key",
                        sbx::named_token_placeholder(token)
                    );
                }
            }
        }
        Err(e) => eprintln!("aisbx: warning: could not read the stored secrets ({e:#})"),
    }
    match sbx::global_network_allows() {
        Ok(hosts) if !hosts.is_empty() => eprintln!(
            "aisbx: warning: the local network policy allows {} host pattern(s) to every sandbox \
             ({}{}) — the kits' allow-lists are the whole story only under `sbx policy init deny-all`",
            hosts.len(),
            hosts.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
            if hosts.len() > 4 { ", …" } else { "" }
        ),
        Ok(_) => {}
        Err(e) => eprintln!("aisbx: warning: could not read the local network policy ({e:#})"),
    }
}

/// `--mount DIR[:ro]`: a host folder as an extra workspace at its own absolute path, read-write
/// unless `:ro`. Refuses home, a folder holding it, and credential folders.
fn mount_arg(raw: &str, home: Option<&Path>) -> Result<String, Fail> {
    let (path, read_only) = match raw.strip_suffix(":ro") {
        Some(p) => (p, true),
        None => (raw, false),
    };
    let given = PathBuf::from(path);
    if !given.is_absolute() {
        return Err(Fail::usage(format!(
            "--mount {raw:?}: an absolute path, please"
        )));
    }
    let real = given
        .canonicalize()
        .map(sbx::plain_path)
        .map_err(|e| Fail::usage(format!("--mount {raw:?}: {e}")))?;
    if !real.is_dir() {
        return Err(Fail::usage(format!("--mount {raw:?}: not a directory")));
    }
    if let Some(home) = home.and_then(|h| h.canonicalize().ok().map(sbx::plain_path)) {
        if let Some(why) = model::mount_refusal(&real, &home) {
            return Err(Fail::usage(format!("--mount {raw:?}: {why}")));
        }
    }
    let text = real
        .to_str()
        .ok_or_else(|| Fail::usage(format!("--mount {raw:?}: not UTF-8")))?;
    // sbx reads `PATH[:TARGET][:ro]` and keeps a drive letter (`C:\data`) as part of the path
    let body = sbx::without_drive(text);
    if body.contains(':') || body.contains(',') {
        return Err(Fail::usage(format!(
            "--mount {raw:?}: sbx cannot take a path with ':' or ','"
        )));
    }
    Ok(if read_only {
        format!("{text}:ro")
    } else {
        text.to_string()
    })
}

/// `--page-size`: one of [`sbx::PAGE_SIZES`], on any host; sbx says why it refuses one the host
/// cannot boot.
fn page_size_arg(size: Option<String>) -> Result<Option<&'static str>, Fail> {
    let Some(size) = size else {
        return Ok(None);
    };
    sbx::PAGE_SIZES
        .into_iter()
        .find(|s| *s == size)
        .map(Some)
        .ok_or_else(|| {
            Fail::usage(format!(
                "--page-size {size:?}: one of {}",
                sbx::PAGE_SIZES.join(", ")
            ))
        })
}

/// `--cpus` / `--memory`: absent is aisbx's default, `auto` is sbx's own, which
/// `sbx::create_argv` spells as no flag. sbx judges the memory size.
fn limit_args(
    cpus: Option<String>,
    memory: Option<String>,
) -> Result<(Option<u32>, Option<String>), Fail> {
    let cpus = match cpus.as_deref() {
        None => None,
        Some("auto") => Some(0),
        Some(c) => Some(
            c.parse::<u32>()
                .map_err(|_| Fail::usage(format!("--cpus {c:?}: a whole number or auto")))?,
        ),
    };
    let memory = memory.map(|m| if m == "auto" { String::new() } else { m });
    Ok((cpus, memory))
}

/// Why an existing sandbox cannot be handed back for this backend: its agent is another one.
/// The sandbox `up` makes or reuses: `--name` as given, else [`model::reusable_sandbox_name`] over
/// the host's sandbox `names`. A given name that only another case of exists is a usage error,
/// since `sbx create` refuses it.
fn up_name(
    wanted: Option<String>,
    prefix: &str,
    workspace: &Path,
    names: &[String],
) -> Result<String, Fail> {
    let Some(name) = wanted else {
        return Ok(model::reusable_sandbox_name(prefix, workspace, names));
    };
    match model::case_twin(&name, names) {
        Some(twin) if !names.contains(&name) => Err(Fail::usage(format!(
            "a sandbox named {twin} exists, and sbx does not tell sandbox names apart by case; \
             pick another --name, or `aisbx rm {twin}`"
        ))),
        _ => Ok(name),
    }
}

fn reuse_refusal(
    name: &str,
    agent: &str,
    backend_name: &str,
    backend_agent: &str,
) -> Option<String> {
    if agent == backend_agent {
        return None;
    }
    Some(format!(
        "a sandbox named {name} exists, but its agent is {agent} — not {backend_name}'s \
         {backend_agent}; pick another --name, or `aisbx rm {name}`"
    ))
}

/// Why an existing sandbox cannot be handed back to an `up` with (`want_ram`) or without
/// `--tmpfs-volumes`: its kit volumes are of the other kind. A kit list with no volume suits both.
fn volumes_refusal(name: &str, kits: &[String], want_ram: bool) -> Option<String> {
    let in_ram = kits.iter().any(|k| tmpfs::is_copy(Path::new(k)));
    let on_disk = kits.iter().any(|k| {
        !tmpfs::is_copy(Path::new(k)) && tmpfs::declares_disk_volumes(Path::new(k)).unwrap_or(false)
    });
    match want_ram {
        true if on_disk => Some(format!(
            "a sandbox named {name} exists with its kit volumes on disk, not in RAM; pick another \
             --name, or `aisbx rm {name}`"
        )),
        false if in_ram => Some(format!(
            "a sandbox named {name} exists with its kit volumes in RAM; pass --tmpfs-volumes, \
             pick another --name, or `aisbx rm {name}`"
        )),
        _ => None,
    }
}

/// The label `up` gives an existing sandbox after adding `added` to the kit dirs `kits` it had:
/// the one generated for its new addons, if `current` is the one generated for its old ones.
fn label_after_add(
    catalog: &Catalog,
    current: Option<&str>,
    backend: &str,
    account: Option<&str>,
    kits: &[String],
    added: &[&kits::Addon],
) -> Option<String> {
    let before: Vec<String> = kits
        .iter()
        .filter_map(|k| Path::new(k).file_name().and_then(|n| n.to_str()))
        .filter(|n| catalog.addon(n).is_some())
        .map(str::to_string)
        .collect();
    let mut after = before.clone();
    after.extend(added.iter().map(|a| a.kit.name.clone()));
    model::regenerated_label(
        catalog,
        current,
        model::LabelParts {
            backend,
            account,
            addons: &before,
        },
        model::LabelParts {
            backend,
            account,
            addons: &after,
        },
    )
}

/// `up` on an existing sandbox: the host files its installed kits copy are staged again. The kits
/// are those `sbx inspect` reports, not this call's `--kit`.
fn refresh_reused(
    inspected: &sbx::InspectEntry,
    workspaces: &[String],
    home: Option<&Path>,
    state: &Path,
) -> Vec<String> {
    let installed: Vec<String> = (inspected.kits.iter())
        .filter_map(|k| Path::new(k).file_name()?.to_str().map(String::from))
        .collect();
    let exposed = match model::copies_host_files(&installed) {
        true => model::mount_inventory(state),
        false => Ok(Vec::new()),
    };
    model::refresh_host_files_in(&installed, home, state, workspaces, exposed)
}

/// The requested addons, in request order, that no kit dir in `kits` is named after.
fn missing_addons<'a>(wanted: &'a [String], kits: &[String]) -> Vec<&'a str> {
    let have: Vec<&str> = kits
        .iter()
        .filter_map(|k| Path::new(k).file_name().and_then(|n| n.to_str()))
        .collect();
    let mut missing: Vec<&str> = Vec::new();
    for kit in wanted {
        if !have.contains(&kit.as_str()) && !missing.contains(&kit.as_str()) {
            missing.push(kit);
        }
    }
    missing
}

/// Why `up` cannot add these missing addons to the existing sandbox: some can only be set at
/// creation ([`kits::Addon::create_time_reason`]).
fn create_time_refusal(name: &str, missing: &[&kits::Addon]) -> Option<String> {
    let mut refused: Vec<String> = Vec::new();
    for addon in missing {
        if let Some(reason) = addon.create_time_reason() {
            let kit = &addon.kit.name;
            refused.push(format!("{kit} ({reason} — set when a sandbox is created)"));
        }
    }
    if refused.is_empty() {
        return None;
    }
    Some(format!(
        "a sandbox named {name} exists without {}; `aisbx rm {name}`, then `aisbx up` again",
        refused.join(", ")
    ))
}

/// `sbx kit add` for each addon in turn, stopping at the first that fails.
fn add_addons(
    name: &str,
    addons: &[&kits::Addon],
    in_ram: bool,
    ssh_agent: bool,
) -> Result<(), Fail> {
    if addons.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = addons.iter().map(|a| a.kit.name.as_str()).collect();
    eprintln!("{}", crate::compat::kit_add_reuse_warning(name, &names));
    let dirs: Vec<&Path> = addons.iter().map(|a| a.kit.dir.as_path()).collect();
    approve_credentials(&dirs);
    let emptied = match in_ram {
        true => "; its volumes in RAM come back empty",
        false => "",
    };
    let mut added: Vec<&str> = Vec::new();
    for addon in addons {
        let kit = addon.kit.name.as_str();
        eprintln!("aisbx: adding {kit} to {name} (sbx kit add recreates the container{emptied})");
        let why = match step(&sbx::kit_add_argv(name, &addon.kit.dir), ssh_agent) {
            Ok(status) if status.success() => {
                eprintln!("aisbx: added {kit} to {name}");
                added.push(kit);
                continue;
            }
            Ok(status) => format!("sbx kit add failed ({status})"),
            Err(e) => format!("could not run sbx: {e}"),
        };
        return Err(Fail::failed(add_failure(name, kit, &added, &why)));
    }
    Ok(())
}

/// What `up` says when `sbx kit add` of `kit` failed after `added` went in.
fn add_failure(name: &str, kit: &str, added: &[&str], why: &str) -> String {
    let before = match added {
        [] => "no kit was added".to_string(),
        added => format!("added before it: {}", added.join(", ")),
    };
    format!("could not add {kit} to {name} ({why}); {before}")
}

/// What `up --tmpfs-volumes` says about the kits it swapped for their copies (`dirs` → `copies`).
fn ram_note(dirs: &[PathBuf], copies: &[PathBuf]) -> String {
    let moved: Vec<String> = dirs
        .iter()
        .zip(copies)
        .filter(|(dir, copy)| dir != copy)
        .filter_map(|(dir, _)| dir.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    match moved.is_empty() {
        true => "no kit here keeps a volume on disk: nothing to move to RAM".into(),
        false => format!(
            "volumes in RAM: {} (copies in {})",
            moved.join(", "),
            tmpfs::kits_dir().display()
        ),
    }
}

/// `--template REF` (a saved sbx template): always a usage error, before anything is created. sbx
/// builds no sandbox from a saved template under a v3 workload, and every backend is one.
fn template_arg(raw: Option<String>, backend: &str) -> Result<Option<String>, Fail> {
    match raw {
        None => Ok(None),
        Some(reference) => Err(Fail::usage(format!(
            "--template {reference:?}: {backend} is a v3 kit workload, and sbx builds no \
             sandbox from a saved template under one (\"saved image carries no kit descriptor\")"
        ))),
    }
}

/// `--template` only ever creates a sandbox: one that already has the name is refused, not reused.
fn template_reuse(name: &str, template: Option<&str>) -> Result<(), Fail> {
    match template {
        Some(_) => Err(Fail::usage(format!(
            "a sandbox named {name} exists — --template only ever creates a new one; pick another \
             --name, or `aisbx rm {name}`"
        ))),
        None => Ok(()),
    }
}

/// sbx's naming rule, as `model::unique_sandbox_name` produces it: `^[a-zA-Z0-9][a-zA-Z0-9.-]+$`,
/// at most 63 characters, ending in a letter or digit, never `default`.
pub(crate) fn valid_sandbox_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (2..=63).contains(&bytes.len())
        && name != "default"
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-')
}

// --- run -------------------------------------------------------------------------------------------

/// The longest system prompt `run` passes, in bytes: it is one argument of the agent's argv.
const SYSTEM_PROMPT_MAX: usize = 64 * 1024;

/// [`SYSTEM_PROMPT_MAX`] on Windows, where one command line holds at most 32,767 characters.
const SYSTEM_PROMPT_MAX_WINDOWS: usize = 24 * 1024;

fn system_prompt_max(windows: bool) -> usize {
    match windows {
        true => SYSTEM_PROMPT_MAX_WINDOWS,
        false => SYSTEM_PROMPT_MAX,
    }
}

/// `run`'s options that narrow the agent's context and tools.
#[derive(Debug, Default, PartialEq, Eq)]
struct LeanRun {
    system_prompt: Option<String>,
    no_tools: bool,
    tools: Option<String>,
    strict_mcp: bool,
    no_slash_commands: bool,
    no_session: bool,
}

impl LeanRun {
    fn parse(args: &Args) -> Result<Self, Fail> {
        let system_prompt = match (args.one("system-prompt")?, args.one("system-prompt-file")?) {
            (Some(_), Some(_)) => {
                return Err(Fail::usage(
                    "--system-prompt or --system-prompt-file, not both",
                ))
            }
            (Some(text), None) => Some(text),
            (None, Some(f)) if f == "-" => {
                return Err(Fail::usage(
                    "--system-prompt-file takes a file, not - (stdin may hold the prompt)",
                ))
            }
            (None, Some(f)) => Some(
                std::fs::read_to_string(&f)
                    .map_err(|e| Fail::usage(format!("reading the system prompt from {f}: {e}")))?,
            ),
            (None, None) => None,
        };
        if let Some(text) = &system_prompt {
            if text.trim().is_empty() {
                return Err(Fail::usage("the system prompt is empty"));
            }
            if text.contains('\0') {
                return Err(Fail::usage(
                    "the system prompt has a NUL byte, which no command line can carry",
                ));
            }
            if text == sbx::PROMPT_SLOT {
                return Err(Fail::usage(format!(
                    "the system prompt is aisbx's prompt placeholder {}",
                    sbx::PROMPT_SLOT
                )));
            }
            let max = system_prompt_max(cfg!(windows));
            if text.len() > max {
                return Err(Fail::usage(format!(
                    "the system prompt has {} bytes, more than {max}",
                    text.len()
                )));
            }
        }
        let no_tools = args.has("no-tools");
        let tools = args.one("tools")?;
        if no_tools && tools.is_some() {
            return Err(Fail::usage("--tools or --no-tools, not both"));
        }
        if tools.as_deref().is_some_and(|t| t.trim().is_empty()) {
            return Err(Fail::usage("--tools is empty: pass --no-tools for none"));
        }
        if tools.as_deref() == Some(sbx::PROMPT_SLOT) {
            return Err(Fail::usage(format!(
                "--tools is aisbx's prompt placeholder {}",
                sbx::PROMPT_SLOT
            )));
        }
        Ok(Self {
            system_prompt,
            no_tools,
            tools,
            strict_mcp: args.has("strict-mcp"),
            no_slash_commands: args.has("no-slash-commands"),
            no_session: args.has("no-session"),
        })
    }

    fn tools(&self) -> Tools<'_> {
        match (&self.tools, self.no_tools) {
            (Some(list), _) => Tools::Only(list),
            (None, true) => Tools::None,
            (None, false) => Tools::Default,
        }
    }
}

/// What a headless run reports with `--report`, besides its exit code.
#[derive(Debug, Default)]
struct Report {
    started: bool,
    timed_out: bool,
    interrupted: bool,
    agent_exit_code: Option<i32>,
    blocked: Vec<String>,
}

fn run(raw: &[String]) -> Outcome {
    let args = Args::parse(
        raw,
        &[
            "no-update",
            "ssh-agent",
            "no-tools",
            "strict-mcp",
            "no-slash-commands",
            "no-session",
        ],
        &[
            "prompt",
            "prompt-file",
            "model",
            "effort",
            "format",
            "timeout",
            "workdir",
            "approvals",
            "report",
            "system-prompt",
            "system-prompt-file",
            "tools",
        ],
    )?;
    let name = args.name()?;
    let prompt = match (args.one("prompt")?, args.one("prompt-file")?) {
        (Some(p), None) => p,
        (None, Some(f)) if f == "-" => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                .map_err(|e| Fail::usage(format!("reading the prompt from stdin: {e}")))?;
            text
        }
        (None, Some(f)) => std::fs::read_to_string(&f)
            .map_err(|e| Fail::usage(format!("reading the prompt from {f}: {e}")))?,
        (Some(_), Some(_)) => return Err(Fail::usage("--prompt or --prompt-file, not both")),
        (None, None) => {
            return Err(Fail::usage(
                "no prompt: pass --prompt TEXT or --prompt-file FILE",
            ))
        }
    };
    if prompt.trim().is_empty() {
        return Err(Fail::usage("the prompt is empty"));
    }
    let format = match args.one("format")? {
        Some(f) => OutputFormat::parse(&f)
            .ok_or_else(|| Fail::usage(format!("--format {f:?}: json, stream-json or text")))?,
        None => OutputFormat::Json,
    };
    let timeout = match args.one("timeout")? {
        Some(t) => Some((
            parse_duration(&t)
                .ok_or_else(|| Fail::usage(format!("--timeout {t:?}: e.g. 90s, 45m, 4h, 1h30m")))?,
            t,
        )),
        None => None,
    };
    let dismiss = match args.one("approvals")?.as_deref() {
        None | Some("dismiss") => true,
        Some("keep") => false,
        Some(other) => {
            return Err(Fail::usage(format!(
                "--approvals {other:?}: dismiss or keep"
            )))
        }
    };
    let lean = LeanRun::parse(&args)?;
    let ssh_agent = args.has("ssh-agent");
    let workdir = args.one("workdir")?.map(PathBuf::from);
    let report_path = args.one("report")?.map(PathBuf::from);

    let entry = find(&name)?.ok_or_else(|| Fail::sandbox(format!("no sandbox named {name}")))?;
    let model = args.one("model")?;
    let effort = args.one("effort")?;
    let print_timeout = timeout.as_ref().map_or("0".to_string(), |(_, t)| t.clone());
    let agent_argv = agent_argv(
        &name,
        &entry.agent,
        &HeadlessRun {
            model: model.as_deref(),
            effort: effort.as_deref(),
            format,
            print_timeout: &print_timeout,
            extra: &args.trailing,
            system_prompt: lean.system_prompt.as_deref(),
            tools: lean.tools(),
            strict_mcp: lean.strict_mcp,
            no_slash_commands: lean.no_slash_commands,
            no_session: lean.no_session,
        },
    )?;

    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&interrupted);
        // Ctrl-C ends the `sbx exec` client too, but the agent in the sandbox keeps going, so
        // `watch` stops it.
        let _ = ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst));
    }

    // Link the kits' skills before the agent starts: a kit's startup hook races the agent's first
    // skill scan. Never fatal, and `--no-update` does not skip it.
    // The skill-repo sync needs the selection, not the kits: it runs also when `inspect` fails.
    let mut connection = None;
    let mut kit_dirs: Vec<String> = Vec::new();
    let addons = match sbx::inspect(&name) {
        Ok(inspected) => {
            approve_credentials(&inspected.kits);
            connection = connection_of_kits(&inspected.kits);
            kit_dirs = inspected.kits.clone();
            skill_source::addons_from_kit_dirs(&inspected.kits)
        }
        Err(e) => {
            eprintln!(
                "aisbx: could not read the kit list ({e:#}) - no store-skills link, no host-skills \
                 sync, no credential check"
            );
            Vec::new()
        }
    };
    let switches_file = store_skills::config_path(&state::state_dir());
    match store_link_step(&name, &kit_dirs, || store_skills::load(&switches_file)) {
        Ok(None) => {}
        Ok(Some(argv)) => match step(&argv, ssh_agent) {
            Ok(s) if s.success() => {}
            Ok(s) => eprintln!("aisbx: the store-skills link exited {s} - running anyway"),
            Err(e) => eprintln!("aisbx: the store-skills link did not run ({e}) - running anyway"),
        },
        Err(why) => eprintln!(
            "aisbx: the skill switches cannot be read ({why}) - {name} keeps its store links"
        ),
    }
    for source in skill_source::sources_for(&name, &addons) {
        let what = source.step_label();
        match step(&source.install_argv(&name), ssh_agent) {
            Ok(s) if s.success() => {}
            Ok(s) => eprintln!("aisbx: {what} exited {s} — running anyway"),
            Err(e) => eprintln!("aisbx: {what} did not run ({e}) — running anyway"),
        }
    }

    // Put the connection's model list and picks into the agent's config before it starts. Local
    // work, so `--no-update` does not skip it.
    if let Some(argv) = connection.and_then(|(name_, agent)| {
        push_argv_in(&litellm::dir(), &name, &litellm::load(&name_)?, agent)
    }) {
        match step(&argv, ssh_agent) {
            Ok(s) if s.success() => {}
            Ok(s) => eprintln!("aisbx: writing the model list exited {s} — running anyway"),
            Err(e) => eprintln!("aisbx: the model list was not written ({e}) — running anyway"),
        }
    }

    // The agent applies a self-update only at its next launch, so update it before the run.
    if !args.has("no-update") {
        if let Some(update) = kits::agent_update(&entry.agent) {
            let argv = sbx::exec_argv(&name, update);
            match step(&argv, ssh_agent) {
                Ok(s) if s.success() => {}
                Ok(s) => {
                    eprintln!("aisbx: the agent update exited {s} — running on what is installed")
                }
                Err(e) => eprintln!("aisbx: could not run the agent update ({e}) — running anyway"),
            }
        }
    }

    let run_dir = format!(
        "/tmp/aisbx-run-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default(),
        std::process::id()
    );
    upload_prompt(&name, &run_dir, &prompt, ssh_agent)?;

    let host_workspace = host_workspace(&entry.workspaces);
    let host_before = host_workspace.as_deref().map(host_run::snapshot);
    let started_at = Instant::now();
    let launch = sbx::headless_exec_argv(&name, workdir.as_deref(), &run_dir, &agent_argv);
    let mut child = sbx_command(&launch, ssh_agent)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| Fail::sandbox(format!("could not run sbx: {e}")))?;

    let mut report = Report::default();
    let deadline = timeout.as_ref().map(|(d, _)| started_at + *d);
    let status = watch(
        &mut child,
        deadline,
        || interrupted.load(Ordering::SeqCst),
        &mut report,
        |child| stop_agent(child, &name, &run_dir),
    );

    let stopped = report.timed_out || report.interrupted;
    report.started = stopped || quiet(&sbx::headless_started_argv(&name, &run_dir));
    if !stopped {
        quiet(&sbx::headless_cleanup_argv(&name, &run_dir));
    }
    report.agent_exit_code = status.and_then(|s| s.code());
    report.blocked = held_requests(&name, dismiss);

    let code = if report.interrupted {
        EXIT_INTERRUPTED
    } else if report.timed_out {
        EXIT_TIMEOUT
    } else if !report.started {
        EXIT_SANDBOX
    } else {
        report
            .agent_exit_code
            .map_or(EXIT_SANDBOX, |c| u8::try_from(c).unwrap_or(1))
    };
    // Not gated on `report.started`: the agent can remove the file that check reads.
    for line in host_run_lines(&name, host_workspace.as_deref(), host_before.as_ref()) {
        eprintln!("{line}");
    }
    match code {
        EXIT_TIMEOUT => eprintln!(
            "aisbx: {name}: stopped the agent after {}",
            timeout.map(|(_, t)| t).unwrap_or_default()
        ),
        EXIT_INTERRUPTED => eprintln!("aisbx: {name}: interrupted — the agent was stopped"),
        EXIT_SANDBOX => eprintln!("aisbx: {name}: the agent never started — the sandbox failed"),
        _ => {}
    }
    if let Some(path) = report_path {
        write_report(
            &path,
            &name,
            &entry.agent,
            code,
            started_at.elapsed(),
            &report,
        );
    }
    Ok(code)
}

/// The stderr lines for the files host tools may run that changed in `root` since `before`; none
/// for a mountless sandbox.
fn host_run_lines(
    name: &str,
    root: Option<&Path>,
    before: Option<&host_run::Snapshot>,
) -> Vec<String> {
    match (root, before) {
        (Some(root), Some(before)) => {
            host_run::stderr_lines(name, &host_run::diff(before, &host_run::snapshot(root)))
        }
        _ => Vec::new(),
    }
}

/// The host folder of a sandbox's primary workspace, `None` for a mountless one.
fn host_workspace(workspaces: &[String]) -> Option<PathBuf> {
    let first = workspaces.first()?;
    let path = first.strip_suffix(":ro").unwrap_or(first);
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// `run`'s first skill step ([`store_skills::link_argv`]): link the store skills switched on for
/// `name` into the agent skills folders its kit dirs name ([`kits::skill_dirs_of`]). `Ok(None)`
/// where none of them links the store, and then `switches` is not read; `Err` with the reason
/// where it cannot be read.
fn store_link_step(
    name: &str,
    kit_dirs: &[String],
    switches: impl FnOnce() -> anyhow::Result<Switches>,
) -> Result<Option<Vec<String>>, String> {
    let mut dirs: Vec<String> = Vec::new();
    for kit in kit_dirs {
        for dir in kits::skill_dirs_of(Path::new(kit)) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    if dirs.is_empty() {
        return Ok(None);
    }
    let switches = switches().map_err(|e| format!("{e:#}"))?;
    Ok(Some(store_skills::link_argv(
        name,
        &dirs,
        &switches.linked(name),
    )))
}

/// Approve the kits' credentials in sbx's bindings file (see [`crate::bindings`]). Reported on
/// stderr and never fatal: without it the sandbox only runs with those credentials withheld.
fn approve_credentials<P: AsRef<Path>>(dirs: &[P]) {
    if let Some((err, text)) = bindings::note(&bindings::ensure(dirs)) {
        eprintln!("aisbx: {}{text}", if err { "warning: " } else { "" });
    }
}

/// Copy the prompt into the sandbox's run dir, through `sbx exec -i`'s stdin.
pub(crate) fn upload_prompt(
    name: &str,
    run_dir: &str,
    prompt: &str,
    ssh_agent: bool,
) -> Result<(), Fail> {
    let mut child = sbx_command(&sbx::prompt_upload_argv(name, run_dir), ssh_agent)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| Fail::sandbox(format!("could not run sbx: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(prompt.as_bytes())
            .map_err(|e| Fail::sandbox(format!("handing the prompt to {name}: {e}")))?;
    }
    match child.wait() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(Fail::sandbox(format!(
            "could not put the prompt into {name} ({s})"
        ))),
        Err(e) => Err(Fail::sandbox(format!("handing the prompt to {name}: {e}"))),
    }
}

/// Wait for the agent, enforcing the deadline and Ctrl-C. On either, `stop` stops the agent
/// inside the sandbox ([`stop_agent`]: killing the `sbx exec` client leaves it running). An
/// interrupt wins over the client's end, a deadline does not.
fn watch(
    child: &mut Child,
    deadline: Option<Instant>,
    interrupted: impl Fn() -> bool,
    report: &mut Report,
    stop: impl FnOnce(&mut Child) -> Option<ExitStatus>,
) -> Option<ExitStatus> {
    loop {
        let ended = match child.try_wait() {
            Ok(ended) => ended,
            Err(_) => return None,
        };
        if interrupted() || (ended.is_some() && interrupt_follows(&interrupted)) {
            report.interrupted = true;
            return stop(child);
        }
        if ended.is_some() {
            return ended;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            report.timed_out = true;
            return stop(child);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// How long a wait loop gives an interrupt to show once the `sbx exec` client has ended.
pub(crate) const INTERRUPT_GRACE: Duration = Duration::from_millis(100);

/// Whether `interrupted` turns true within [`INTERRUPT_GRACE`]: Ctrl-C can end the `sbx exec`
/// client before the handler records it.
pub(crate) fn interrupt_follows(interrupted: impl Fn() -> bool) -> bool {
    let end = Instant::now() + INTERRUPT_GRACE;
    loop {
        if interrupted() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Stop the agent inside the sandbox (its whole process tree, by the PID its launch recorded),
/// wait up to fifteen seconds for the `sbx exec` client to end, and stop the sandbox itself if
/// the agent stays. `aisbx run` and `aisbx step` share it.
pub(crate) fn stop_agent(child: &mut Child, name: &str, run_dir: &str) -> Option<ExitStatus> {
    stop_agent_within(child, name, run_dir, None)
}

/// [`stop_agent`] with `term_seconds` between TERM and KILL instead of ten.
pub(crate) fn stop_agent_within(
    child: &mut Child,
    name: &str,
    run_dir: &str,
    term_seconds: Option<u64>,
) -> Option<ExitStatus> {
    quiet(&sbx::headless_kill_argv_within(name, run_dir, term_seconds));
    let grace = Instant::now() + Duration::from_secs(15);
    while Instant::now() < grace {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    eprintln!("aisbx: {name}: the agent did not stop — stopping the sandbox");
    let _ = child.kill();
    quiet(&sbx::stop_argv(name));
    child.wait().ok()
}

/// The requests `name` holds, out of one read of every pending request, or the warning to print
/// when the read failed. Never a quiet empty list: a report would then claim nothing was blocked.
fn held_by(
    name: &str,
    read: anyhow::Result<Vec<sbx::Approval>>,
) -> Result<Vec<sbx::Approval>, String> {
    match read {
        Ok(all) => Ok(all.into_iter().filter(|a| a.sandbox == name).collect()),
        Err(e) => Err(format!(
            "aisbx: warning: could not read the requests {name} holds for approval ({e:#})"
        )),
    }
}

/// The requests this sandbox is holding for approval, reported on stderr — and dismissed unless
/// the caller asked to keep them for the dashboard.
pub(crate) fn held_requests(name: &str, dismiss: bool) -> Vec<String> {
    let mine = match held_by(name, sbx::approvals()) {
        Ok(mine) => mine,
        Err(warning) => {
            eprintln!("{warning}");
            return Vec::new();
        }
    };
    for request in &mine {
        eprintln!(
            "aisbx: {name}: blocked {} ({}){}",
            request.title,
            request.reason(),
            if dismiss {
                " — dismissed"
            } else {
                " — left for approval (aisbx: y)"
            }
        );
        if dismiss && request.offers("dismiss") {
            quiet(&sbx::approval_respond_argv(&request.id, "dismiss"));
        }
    }
    mine.into_iter().map(|a| a.title).collect()
}

fn write_report(
    path: &Path,
    name: &str,
    agent: &str,
    code: u8,
    elapsed: Duration,
    report: &Report,
) {
    let doc = serde_json::json!({
        "sandbox": name,
        "agent": agent,
        "exit_code": code,
        "agent_exit_code": report.agent_exit_code,
        "started": report.started,
        "timed_out": report.timed_out,
        "interrupted": report.interrupted,
        "duration_ms": elapsed.as_millis() as u64,
        "blocked_hosts": report.blocked,
    });
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    if let Err(e) = std::fs::write(path, text + "\n") {
        eprintln!(
            "aisbx: could not write the report to {}: {e}",
            path.display()
        );
    }
}

/// `90s`, `45m`, `4h`, `1h30m`: the Go duration subset, because agy's `--print-timeout` gets the
/// same text. Zero is refused.
fn parse_duration(text: &str) -> Option<Duration> {
    let mut total = 0u64;
    let mut number = String::new();
    let mut any = false;
    for c in text.trim().chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let value: u64 = number.parse().ok()?;
        number.clear();
        total += value
            * match c {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                _ => return None,
            };
        any = true;
    }
    (any && number.is_empty() && total > 0).then(|| Duration::from_secs(total))
}

// --- ls, status, stop, rm --------------------------------------------------------------------------

fn ls(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &[])?;
    if let Some(extra) = args.positional.first().or(args.trailing.first()) {
        return Err(Fail::usage(format!("ls takes no argument: {extra}")));
    }
    let entries = sbx::list().map_err(|e| Fail::sandbox(one_line(&format!("{e:#}"))))?;
    let registry = state::Registry::load();
    let out = render_ls(&entries, &registry, args.has("json"));
    if !out.is_empty() {
        println!("{out}");
    }
    Ok(0)
}

fn kits_cmd(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &[])?;
    if let Some(extra) = args.positional.first().or(args.trailing.first()) {
        return Err(Fail::usage(format!("kits takes no argument: {extra}")));
    }
    let catalog = Catalog::load().map_err(|e| Fail::sandbox(one_line(&format!("{e:#}"))))?;
    println!("{}", render_kits(&catalog, args.has("json")));
    Ok(0)
}

fn render_kits(catalog: &Catalog, json: bool) -> String {
    let kits = catalog
        .backends
        .iter()
        .map(|b| (&b.kit, "backend"))
        .chain(catalog.all_addons().map(|a| (&a.kit, "addon")));
    if json {
        let rows: Vec<serde_json::Value> = kits
            .map(|(kit, kind)| {
                serde_json::json!({
                    "name": kit.name,
                    "kind": kind,
                    "source": if kit.user { "user" } else { "aisbx" },
                    "dir": kit.dir,
                    "description": kit.description,
                })
            })
            .collect();
        let doc = serde_json::json!({
            "kits": rows,
            "user_dirs": catalog.user_dirs,
            "skipped": catalog.user_problems,
        });
        return serde_json::to_string_pretty(&doc).unwrap_or_default();
    }
    let mut lines: Vec<String> = kits
        .map(|(kit, kind)| {
            let source = if kit.user { "user" } else { "aisbx" };
            format!("{}\t{kind}\t{source}\t{}", kit.name, kit.dir.display())
        })
        .collect();
    for dir in &catalog.user_dirs {
        let state = if dir.is_dir() { "" } else { " (missing)" };
        lines.push(format!("# user kits: {}{state}", dir.display()));
    }
    for problem in &catalog.user_problems {
        lines.push(format!("# skipped: {problem}"));
    }
    lines.join("\n")
}

fn one_line(text: &str) -> String {
    text.split(['\n', '\r'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn render_ls(entries: &[sbx::LsEntry], registry: &state::Registry, json: bool) -> String {
    if json {
        let mut rows = Vec::new();
        for e in entries {
            let label = registry.display_name(&e.name);
            rows.push(serde_json::json!({
                "name": e.name,
                "status": e.status,
                "agent": e.agent,
                "workspaces": e.workspaces,
                "label": label,
            }));
        }
        return serde_json::to_string_pretty(&rows).unwrap_or_default();
    }
    let cell = |text: &str| text.replace(['\t', '\n', '\r'], " ");
    let mut lines = Vec::new();
    for e in entries {
        let primary = e.workspaces.first().map_or("", String::as_str);
        let label = registry.display_name(&e.name).unwrap_or("");
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}",
            cell(&e.name),
            cell(&e.status),
            cell(&e.agent),
            cell(primary),
            cell(label)
        ));
    }
    lines.join("\n")
}

fn status(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &[])?;
    let name = args.name()?;
    let entry = find(&name)?;
    let pending: Vec<String> = match held_by(&name, sbx::approvals()) {
        Ok(mine) => mine.into_iter().map(|a| a.title).collect(),
        Err(warning) => {
            eprintln!("{warning}");
            Vec::new()
        }
    };
    let kits_list = entry
        .as_ref()
        .and_then(|_| sbx::inspect(&name).ok())
        .map(|i| i.kits)
        .unwrap_or_default();
    if args.has("json") {
        let doc = serde_json::json!({
            "name": name,
            "exists": entry.is_some(),
            "status": entry.as_ref().map(|e| e.status.clone()),
            // Kept running after its sessions end.
            "detached": entry.as_ref().map(|e| e.detached),
            "agent": entry.as_ref().map(|e| e.agent.clone()),
            "workspaces": entry.as_ref().map(|e| e.workspaces.clone()).unwrap_or_default(),
            "kits": kits_list,
            "pending_approvals": pending,
        });
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    } else if let Some(e) = &entry {
        let detached = if e.detached { " (detached)" } else { "" };
        println!(
            "{name}: {}{detached} · agent {} · {}",
            e.status,
            e.agent,
            e.workspaces.join(" ")
        );
        for kit in &kits_list {
            println!("  kit  {kit}");
        }
        for title in &pending {
            println!("  held {title}");
        }
    } else {
        println!("{name}: no such sandbox");
    }
    Ok(if entry.is_some() { 0 } else { 1 })
}

fn stop(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &[], &[])?;
    let name = args.name()?;
    match step(&sbx::stop_argv(&name), false) {
        Ok(s) if s.success() => Ok(0),
        Ok(s) => Err(Fail::sandbox(format!("sbx stop {name} failed ({s})"))),
        Err(e) => Err(Fail::sandbox(format!("could not run sbx: {e}"))),
    }
}

fn rm(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["volumes"], &[])?;
    let name = args.name()?;
    rm_inner(&name)?;
    if args.has("volumes") {
        let all = sbx::volumes().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
        let mut remove = |argv: &[String]| step(argv, false).is_ok_and(|s| s.success());
        rm_volumes(&name, &all, &mut remove)?;
    }
    Ok(0)
}

/// `rm --volumes` after the sandbox went: delete the kit volumes sbx keeps for `name`.
fn rm_volumes(
    name: &str,
    all: &[sbx::Volume],
    remove: &mut dyn FnMut(&[String]) -> bool,
) -> Result<(), Fail> {
    let names: Vec<&str> = (sbx::volumes_of(all, name).iter())
        .map(|v| v.name.as_str())
        .collect();
    if names.is_empty() {
        eprintln!("aisbx: sbx keeps no kit volume for {name}");
        return Ok(());
    }
    if !remove(&sbx::volume_rm_argv(&names)) {
        return Err(Fail::failed(format!(
            "{name} is removed, but sbx volume rm failed: its kit volumes stay"
        )));
    }
    eprintln!("aisbx: deleted the {} kit volume(s) of {name}", names.len());
    Ok(())
}

/// `aisbx prune-volumes [--dry-run]`: [`sbx::kept_volumes`], removed one at a time.
fn prune_volumes(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["dry-run"], &[])?;
    if let Some(extra) = args.positional.first().or(args.trailing.first()) {
        return Err(Fail::usage(format!(
            "prune-volumes takes no argument: {extra}"
        )));
    }
    let names: Vec<String> = (sbx::list().map_err(|e| Fail::sandbox(format!("{e:#}")))?)
        .into_iter()
        .map(|s| s.name)
        .collect();
    let all = sbx::volumes().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    let disk = sbx::disk_usage().ok();
    let mut remove = |argv: &[String]| step(argv, false).is_ok_and(|s| s.success());
    prune_volumes_in(
        &all,
        &names,
        disk.as_ref(),
        args.has("dry-run"),
        &mut remove,
        &mut std::io::stdout(),
    )
}

/// [`prune_volumes`] on what sbx reported: one stdout line per volume, `<size>\t<volume>\t<sandbox>`,
/// the size `unknown` where `sbx df` did not measure it.
pub(crate) fn prune_volumes_in(
    all: &[sbx::Volume],
    sandboxes: &[String],
    disk: Option<&sbx::DiskUsage>,
    dry_run: bool,
    remove: &mut dyn FnMut(&[String]) -> bool,
    out: &mut dyn Write,
) -> Outcome {
    let live: Vec<&str> = sandboxes.iter().map(String::as_str).collect();
    let (mut freed, mut unknown, mut failed) = (0, 0, 0);
    for volume in sbx::kept_volumes(all, &live) {
        if !dry_run && !remove(&sbx::volume_rm_argv(&[volume.name.as_str()])) {
            failed += 1;
            continue;
        }
        let size = disk.and_then(|d| d.volume_size(&volume.name));
        match size {
            Some(bytes) => freed += bytes,
            None => unknown += 1,
        }
        let shown = size.map_or_else(|| "unknown".to_string(), crate::stats::disk_size);
        let _ = writeln!(out, "{shown}\t{}\t{}", volume.name, volume.sandbox_name);
    }
    let verb = if dry_run { "would free" } else { "freed" };
    let unmeasured = match unknown {
        0 => String::new(),
        n => format!(", and {n} volume(s) sbx could not measure"),
    };
    eprintln!(
        "aisbx: {verb} {}{unmeasured}",
        crate::stats::disk_size(freed)
    );
    match failed {
        0 => Ok(0),
        n => Err(Fail::failed(format!("{n} volume(s) not removed"))),
    }
}

/// `rm` for one name: the sandbox, then what aisbx remembers about it. `aisbx step` removes its
/// sandbox through it.
pub(crate) fn rm_inner(name: &str) -> Result<(), Fail> {
    match step(&sbx::rm_argv(name), false) {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(Fail::sandbox(format!("sbx rm {name} failed ({s})"))),
        Err(e) => return Err(Fail::sandbox(format!("could not run sbx: {e}"))),
    }
    // As the dashboard's delete. A named token stays: other sandboxes may use it.
    let mut registry = state::Registry::load();
    registry.forget(name);
    let _ = registry.save();
    let _ = models::remove_kit(name);
    let _ = folders::remove_kit(name);
    // Its skill selection too: a later sandbox of this name starts with none.
    if let Err(e) = skill_select::forget(&state::state_dir(), name) {
        eprintln!("aisbx: warning: the skill selection of {name} was not dropped ({e:#})");
    }
    if let Err(e) = forget_store_switches(&state::state_dir(), name) {
        eprintln!("aisbx: warning: the skill switches of {name} were not dropped ({e:#})");
    }
    if let Err(e) = folders::forget_sandbox(&state::state_dir(), name) {
        eprintln!("aisbx: warning: the folder switches of {name} were not dropped ({e:#})");
    }
    Ok(())
}

/// Drop a removed sandbox's own store-skill switches, as the dashboard's delete does.
fn forget_store_switches(state_dir: &Path, name: &str) -> anyhow::Result<Switches> {
    store_skills::update(&store_skills::config_path(state_dir), |s| {
        s.forget_sandbox(name);
        Ok(())
    })
}

/// `aisbx prune-images [--dry-run]`: [`sbx::DiskUsage::unused_kit_images`], removed, then the
/// unused base images [`sbx::template_prune_argv`] selects.
fn prune_images(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["dry-run"], &[])?;
    if let Some(extra) = args.positional.first().or(args.trailing.first()) {
        return Err(Fail::usage(format!(
            "prune-images takes no argument: {extra}"
        )));
    }
    let disk = sbx::disk_usage().map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    let names: Vec<String> = (sbx::list().map_err(|e| Fail::sandbox(format!("{e:#}")))?)
        .into_iter()
        .map(|s| s.name)
        .collect();
    let mut remove = |argv: &[String]| step(argv, false).is_ok_and(|s| s.success());
    let mut base = |argv: &[String]| captured(argv);
    prune_images_in(
        &disk,
        &names,
        state::now_epoch(),
        args.has("dry-run"),
        &mut remove,
        &mut base,
        &mut std::io::stdout(),
    )
}

/// Run an sbx step whose stdout is an answer to read, its stderr on ours. `None` when it could
/// not run or did not exit 0.
fn captured(argv: &[String]) -> Option<Vec<u8>> {
    let out = sbx_command(argv, false)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// [`prune_images`] on what sbx reported: one stdout line per image, `<size>\t<name>`, the size
/// `unknown` where sbx could not measure it. It removes nothing when `sbx df` lists no container
/// for one of `sandboxes`: the images that sandbox runs would look unused. `base` runs
/// [`sbx::template_prune_argv`] and hands back its stdout; when it cannot (sbx refuses while it
/// builds an image), a warning says so and the base images wait for the next run.
pub(crate) fn prune_images_in(
    disk: &sbx::DiskUsage,
    sandboxes: &[String],
    now: u64,
    dry_run: bool,
    remove: &mut dyn FnMut(&[String]) -> bool,
    base: &mut dyn FnMut(&[String]) -> Option<Vec<u8>>,
    out: &mut dyn Write,
) -> Outcome {
    if let Some(name) = sandboxes.iter().find(|n| disk.container_of(n).is_none()) {
        return Err(Fail::sandbox(format!(
            "sbx df lists no container for {name}: no image removed"
        )));
    }
    let (mut freed, mut unknown, mut failed) = (0, 0, 0);
    let mut report = |out: &mut dyn Write, size: Option<u64>, name: &str| {
        match size {
            Some(bytes) => freed += bytes,
            None => unknown += 1,
        }
        let shown = size.map_or_else(|| "unknown".to_string(), crate::stats::disk_size);
        let _ = writeln!(out, "{shown}\t{name}");
    };
    for image in disk.unused_kit_images(now) {
        if !dry_run && !remove(&sbx::template_rm_argv(&image.id)) {
            failed += 1;
            continue;
        }
        let tag = image
            .names
            .first()
            .map_or(image.id.as_str(), |n| n.as_str());
        report(out, image.unique_size, tag);
    }
    let answer = base(&sbx::template_prune_argv(dry_run))
        .and_then(|stdout| sbx::parse_template_prune(&stdout).ok());
    if answer.is_none() {
        eprintln!(
            "aisbx: warning: sbx template prune did not run: the unused base images stay until \
             the next prune-images"
        );
    }
    if let Some(answer) = answer {
        let images = if dry_run {
            answer.candidates()
        } else {
            answer.removed()
        };
        for image in images {
            let size = (disk.images.iter())
                .find(|i| !image.id.is_empty() && i.id == image.id)
                .and_then(|i| i.unique_size);
            report(out, size, &image.name);
        }
        let skipped = answer.skipped().len();
        if skipped > 0 {
            eprintln!("aisbx: sbx kept {skipped} image(s) that changed or came into use meanwhile");
        }
    }
    let verb = if dry_run { "would free" } else { "freed" };
    let unmeasured = match unknown {
        0 => String::new(),
        n => format!(", and {n} image(s) sbx could not measure"),
    };
    eprintln!(
        "aisbx: {verb} {}{unmeasured}",
        crate::stats::disk_size(freed)
    );
    match failed {
        0 => Ok(0),
        n => Err(Fail::failed(format!("{n} image(s) not removed"))),
    }
}

/// `aisbx doctor [--json]`: what a script needs to know before its first `up` or `step`.
fn doctor(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &["kit", "backend"])?;
    if let Some(extra) = args.positional.first().or(args.trailing.first()) {
        return Err(Fail::usage(format!("doctor takes no argument: {extra}")));
    }
    let mut doc = crate::step::doctor_json();
    let sets: Vec<Vec<String>> = args
        .all("kit")
        .iter()
        .map(|v| crate::kit_build::split_kits(std::slice::from_ref(v)))
        .collect();
    if !sets.is_empty() || args.has("backend") {
        let backend = args
            .one("backend")?
            .unwrap_or_else(|| crate::kit_build::DEFAULT_BACKEND.into());
        let sets = match sets.is_empty() {
            true => vec![Vec::new()],
            false => sets,
        };
        let (rows, problems) = crate::kit_build::doctor_kit_images(&backend, &sets);
        doc["kit_images"] = rows;
        if let Some(list) = doc["problems"].as_array_mut() {
            list.extend(problems.into_iter().map(serde_json::Value::from));
            doc["ok"] = list.is_empty().into();
        }
    }
    if args.has("json") {
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    } else {
        println!("{}", crate::step::doctor_text(&doc));
    }
    Ok(0)
}

// --- litellm -------------------------------------------------------------------------------------

/// `aisbx litellm ls | add | rm | fetch` — the LiteLLM connections ([`litellm`]). A key goes to sbx on
/// stdin, never in argv or a file, and `connection.json` is written only once sbx stored it.
/// The folders a new sandbox mounts beside `workspace`: its companion.json's, and those of the
/// host's list that `switches` (`--folder-on`, `--folder-off`) or else the switch for all turn on;
/// with the own switches to record once the sandbox exists, each flag kept also where it equals the
/// switch for all. Switches an earlier sandbox of the
/// same name left are not taken. A list that does not load, or a switched folder not in it, exits 2.
fn host_folders(
    state: &Path,
    workspace: &Path,
    switches: &[(PathBuf, bool)],
    mounted: &[(PathBuf, folders::Access)],
) -> Result<(folders::Plan, folders::Own), Fail> {
    let config =
        folders::load(&folders::config_path(state)).map_err(|e| Fail::usage(format!("{e:#}")))?;
    let mut own = folders::Own::default();
    for (path, on) in switches {
        if !config.folders.iter().any(|e| &e.path == path) {
            return Err(Fail::usage(format!(
                "{} is not in the list of `aisbx folders`; add it with `aisbx folders add`, or \
                 mount it into this sandbox alone with --mount",
                path.display()
            )));
        }
        own.pin(path, *on);
    }
    let home = model::home_dir();
    let (plan, warned) = crate::companion_approvals::plan_in(
        state,
        workspace,
        &config.mounted(&own),
        home.as_deref(),
        mounted,
    );
    if let Some(warning) = warned {
        eprintln!("{warning}");
    }
    Ok((plan, own))
}

/// The folders `up` mounts beside `workspace`, after it records the `companion.json` decisions of
/// its flags; exit 2 while one of its folders is not decided.
fn up_folders(
    state: &Path,
    workspace: &Path,
    switches: &[(PathBuf, bool)],
    picks: &CompanionPicks,
    mounted: &[(PathBuf, folders::Access)],
) -> Result<(folders::Plan, folders::Own), Fail> {
    companion_decide(state, workspace, picks)?;
    let (plan, own) = host_folders(state, workspace, switches, mounted)?;
    companion_gate(&plan)?;
    Ok((plan, own))
}

/// The host folders the sandboxes on `workspace` in `list` mount beside it.
fn workspace_mounts(list: &[sbx::LsEntry], workspace: &Path) -> Vec<(PathBuf, folders::Access)> {
    let on_it = |e: &&sbx::LsEntry| {
        (e.workspaces.first()).is_some_and(|w| Path::new(folders::spec_host(w).0) == workspace)
    };
    (list.iter().filter(on_it))
        .flat_map(|e| e.workspaces.iter().skip(1))
        .map(|w| {
            let (path, read_only) = folders::spec_host(w);
            let access = match read_only {
                true => folders::Access::Read,
                false => folders::Access::Write,
            };
            (PathBuf::from(path), access)
        })
        .collect()
}

/// A decision for some `companion.json` folders: those named, or all of them with `all`.
#[derive(Debug, Default, PartialEq, Eq)]
struct CompanionPicks {
    named: Vec<(String, Decision)>,
    all: Option<Decision>,
}

fn companion_flags(args: &Args) -> Result<CompanionPicks, Fail> {
    let mut picks = CompanionPicks::default();
    for (flag, decision) in [
        ("companion-approve", Decision::Approved),
        ("companion-decline", Decision::Declined),
    ] {
        picks
            .named
            .extend(args.all(flag).into_iter().map(|d| (d, decision)));
        if args.has(&format!("{flag}-all")) {
            if picks.all.is_some() {
                return Err(Fail::usage(
                    "--companion-approve-all and --companion-decline-all exclude each other",
                ));
            }
            picks.all = Some(decision);
        }
    }
    if args.has("no-host-folders") && (picks.all.is_some() || !picks.named.is_empty()) {
        return Err(Fail::usage(
            "--companion-approve and --companion-decline decide folders of companion.json, which \
             --no-host-folders leaves out",
        ));
    }
    Ok(picks)
}

/// Record `picks` for the `companion.json` of `workspace`, and return the folders it names. A
/// named folder that it does not list is a usage error, and then nothing is recorded.
fn companion_decide(
    state: &Path,
    workspace: &Path,
    picks: &CompanionPicks,
) -> Result<Vec<folders::CompanionFolder>, Fail> {
    let listed = match folders::companion_folders(workspace) {
        Ok(listed) => listed.unwrap_or_default(),
        Err(_) if picks.named.is_empty() && picks.all.is_none() => return Ok(Vec::new()),
        Err(e) => return Err(Fail::usage(format!("{e:#}"))),
    };
    let mut chosen: Vec<(&folders::CompanionFolder, Decision)> = Vec::new();
    if let Some(decision) = picks.all {
        chosen.extend(listed.iter().map(|f| (f, decision)));
    }
    for (dir, decision) in &picks.named {
        let typed = folders::typed_path(dir, model::home_dir().as_deref())
            .map_err(|e| Fail::usage(format!("{dir}: {e}")))?;
        let real = std::fs::canonicalize(&typed)
            .map(sbx::plain_path)
            .unwrap_or(typed.clone());
        let Some(f) = (listed.iter()).find(|f| f.path == real || f.path == typed) else {
            return Err(Fail::usage(format!(
                "{}: not a folder of {}",
                typed.display(),
                workspace.join(folders::COMPANION_FILE).display()
            )));
        };
        chosen.retain(|(c, _)| c.key() != f.key());
        chosen.push((f, *decision));
    }
    if !chosen.is_empty() {
        crate::companion_approvals::update(&crate::companion_approvals::path(state), |a| {
            for (f, decision) in &chosen {
                a.set(f, *decision);
            }
        })
        .map_err(|e| Fail::usage(format!("{e:#}")))?;
    }
    Ok(listed)
}

/// Exit 2 when a `companion.json` folder is not decided yet: one line per folder with the
/// commands that decide it.
fn companion_gate(plan: &folders::Plan) -> Result<(), Fail> {
    if plan.blocked().is_none() {
        return Ok(());
    }
    let lines: Vec<String> = (plan.undecided.iter())
        .map(|f| {
            format!(
                "error: {}: not decided; run: {}",
                f.path.display(),
                f.command("approve|decline")
            )
        })
        .collect();
    Err(Fail::usage(format!(
        "{}\naisbx: error: or decide them in this call with --companion-approve DIR, \
         --companion-decline DIR, --companion-approve-all or --companion-decline-all",
        lines.join("\naisbx: ")
    )))
}

fn companion_cmd(state: &Path, raw: &[String], out: &mut dyn Write) -> Outcome {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage(
            "folders companion needs ls, approve or decline",
        ));
    };
    let args = Args::parse(rest, &["json", "all"], &["workspace"])?;
    let workspace = match args.one("workspace")? {
        Some(dir) => folders::typed_path(&dir, model::home_dir().as_deref())
            .map_err(|e| Fail::usage(format!("--workspace: {e}")))?,
        None => std::env::current_dir().map_err(|e| Fail::usage(format!("{e}")))?,
    };
    let workspace = std::fs::canonicalize(&workspace)
        .map(sbx::plain_path)
        .map_err(|e| Fail::usage(format!("{}: {e}", workspace.display())))?;
    let decision = match sub.as_str() {
        "ls" => None,
        "approve" => Some(Decision::Approved),
        "decline" => Some(Decision::Declined),
        other => {
            return Err(Fail::usage(format!(
                "unknown folders companion command: {other} (ls, approve or decline)"
            )))
        }
    };
    let picks = match decision {
        None if args.has("all") || !args.positional.is_empty() => {
            return Err(Fail::usage("folders companion ls takes no folder"))
        }
        None => CompanionPicks::default(),
        Some(_) if args.has("all") == !args.positional.is_empty() => {
            return Err(Fail::usage(format!(
                "folders companion {sub} takes one or more folders, or --all"
            )))
        }
        Some(d) => CompanionPicks {
            named: args.positional.iter().map(|p| (p.clone(), d)).collect(),
            all: args.has("all").then_some(d),
        },
    };
    if let Err(e) = folders::companion_folders(&workspace) {
        return Err(Fail::usage(format!("{e:#}")));
    }
    let listed = companion_decide(state, &workspace, &picks)?;
    if decision.is_some() {
        return Ok(0);
    }
    let file = crate::companion_approvals::path(state);
    let approvals =
        crate::companion_approvals::load(&file).map_err(|e| Fail::usage(format!("{e:#}")))?;
    let state_of =
        |f: &folders::CompanionFolder| approvals.get(f).map_or("undecided", Decision::as_str);
    let text = match args.has("json") {
        true => {
            let rows: Vec<serde_json::Value> = (listed.iter())
                .map(|f| {
                    serde_json::json!({
                        "path": f.path,
                        "entry": f.entry,
                        "access": f.access.as_str(),
                        "public": f.public,
                        "decision": state_of(f),
                    })
                })
                .collect();
            format!(
                "{}\n",
                serde_json::to_string_pretty(&rows).unwrap_or_default()
            )
        }
        false => (listed.iter())
            .map(|f| {
                format!(
                    "{}\t{}\t{}\n",
                    state_of(f),
                    f.access.as_str(),
                    f.path.display()
                )
            })
            .collect(),
    };
    let _ = out.write_all(text.as_bytes());
    Ok(0)
}

// --- folders ---------------------------------------------------------------------------------------

fn folders_cmd(state: &Path, raw: &[String], out: &mut dyn Write) -> Outcome {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage("folders needs ls, add, rm, on or off"));
    };
    let path = folders::config_path(state);
    let typed = |args: &Args| -> Result<PathBuf, Fail> {
        let [dir] = args.positional.as_slice() else {
            return Err(Fail::usage(format!("folders {sub} takes one folder")));
        };
        folders::typed_path(dir, model::home_dir().as_deref())
            .map_err(|e| Fail::usage(format!("folders {sub}: {e}")))
    };
    match sub.as_str() {
        "ls" => {
            let args = Args::parse(rest, &["json"], &[])?;
            if !args.positional.is_empty() {
                return Err(Fail::usage("folders ls takes no arguments"));
            }
            let config = folders::load(&path).map_err(|e| Fail::usage(format!("{e:#}")))?;
            let text = match args.has("json") {
                true => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&config.folders).unwrap_or_default()
                ),
                false => config
                    .folders
                    .iter()
                    .map(|f| {
                        let purpose = match f.purpose.as_str() {
                            "" => String::new(),
                            p => format!("  {p}"),
                        };
                        let state = if f.enabled { "on" } else { "off" };
                        format!(
                            "{}\t{}\t{state}{purpose}\n",
                            f.access.as_str(),
                            f.path.display()
                        )
                    })
                    .collect(),
            };
            let _ = out.write_all(text.as_bytes());
            Ok(0)
        }
        "add" => {
            let valued = &["purpose", "git", "subpath", "sync-every"];
            let args = Args::parse(rest, &["write"], valued)?;
            let dir = typed(&args)?;
            let repo = args.one("git")?;
            let subpath = args.one("subpath")?;
            if subpath.is_some() && repo.is_none() {
                return Err(Fail::usage("folders add: --subpath needs --git"));
            }
            let every = match args.one("sync-every")? {
                Some(_) if repo.is_none() => {
                    return Err(Fail::usage("folders add: --sync-every needs --git"))
                }
                Some(n) => folders::parse_sync_minutes(&n)
                    .ok()
                    .flatten()
                    .ok_or_else(|| {
                        Fail::usage(format!(
                            "folders add: --sync-every takes whole minutes from 1 to {}",
                            folders::MAX_SYNC_MINUTES
                        ))
                    })
                    .map(Some)?,
                None => None,
            };
            let listed = folders::load(&path).map_err(|e| Fail::usage(format!("{e:#}")))?;
            let was = listed.folders.iter().find(|e| e.path == dir);
            let enabled = was.is_some_and(|e| e.enabled);
            let source = match &repo {
                Some(r) => folders::Source::git(r.trim(), subpath.map(PathBuf::from))
                    .with_sync_minutes(every),
                None => was.map(|e| e.source.clone()).unwrap_or_default(),
            };
            let entry = folders::Entry {
                path: dir,
                access: match args.has("write") {
                    true => folders::Access::Write,
                    false => folders::Access::Read,
                },
                purpose: args.one("purpose")?.unwrap_or_default().trim().to_string(),
                enabled,
                source,
            };
            folders::check_entry(&entry).map_err(|e| Fail::usage(format!("folders add: {e}")))?;
            if let (Some(_), folders::Source::Git { repo, subpath, .. }) = (&repo, &entry.source) {
                let env = crate::skill_repos::Env::from_host();
                let routes = crate::git_folders::routes(repo, &env)
                    .map_err(|e| Fail::usage(format!("folders add: {e}")))?;
                crate::git_folders::clone_routes(routes, subpath.as_deref(), &entry.path, &env)
                    .map_err(|e| Fail::failed(format!("folders add: {e}")))?;
            } else if !entry.path.is_dir() {
                eprintln!(
                    "aisbx: warning: {} is not a folder now; a sandbox mounts it once it is",
                    entry.path.display()
                );
            }
            let shown = entry.path.display().to_string();
            folders::put(state, entry).map_err(|e| Fail::usage(format!("{e:#}")))?;
            match enabled {
                true => eprintln!("aisbx: sandboxes mount it from their next create or rebuild"),
                false => eprintln!(
                    "aisbx: it is off; `aisbx folders on {shown}` mounts it into every new or \
                     rebuilt sandbox"
                ),
            }
            Ok(0)
        }
        "on" | "off" => {
            let args = Args::parse(rest, &[], &[])?;
            let dir = typed(&args)?;
            let on = sub == "on";
            match folders::set_enabled(state, &dir, on)
                .map_err(|e| Fail::usage(format!("{e:#}")))?
            {
                true => {
                    eprintln!("aisbx: sandboxes follow it from their next create or rebuild");
                    Ok(0)
                }
                false => Err(Fail::failed(format!(
                    "{} is not in the list",
                    dir.display()
                ))),
            }
        }
        "rm" => {
            let args = Args::parse(rest, &[], &[])?;
            let dir = typed(&args)?;
            match folders::remove(state, &dir).map_err(|e| Fail::usage(format!("{e:#}")))? {
                true => Ok(0),
                false => Err(Fail::failed(format!(
                    "{} is not in the list",
                    dir.display()
                ))),
            }
        }
        "companion" => companion_cmd(state, rest, out),
        other => Err(Fail::usage(format!(
            "unknown folders command: {other} (ls, add, rm, on, off or companion)"
        ))),
    }
}

fn litellm_cmd(raw: &[String]) -> Outcome {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage("litellm needs ls, add, rm or fetch"));
    };
    match sub.as_str() {
        "ls" => litellm_ls(rest),
        "add" => litellm_add(rest),
        "rm" => litellm_rm(rest),
        "fetch" => litellm_fetch(rest),
        other => Err(Fail::usage(format!(
            "unknown litellm command: {other} (ls, add, rm or fetch)"
        ))),
    }
}

fn litellm_ls(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &[])?;
    if !args.positional.is_empty() {
        return Err(Fail::usage("litellm ls takes no arguments"));
    }
    let all: Vec<litellm::Connection> = (litellm::load_all().into_iter())
        .filter(|c| !c.is_local())
        .collect();
    // Nothing to look up without a connection, so an empty list needs no daemon.
    let secrets = match all.is_empty() {
        true => Ok(sbx::Secrets::default()),
        false => sbx::secrets(),
    };
    let registry = state::Registry::load();
    let json = args.has("json");
    let (out, outcome) = litellm_ls_report(&all, secrets, registry.last_litellm(), json);
    print!("{out}");
    if all.is_empty() && !json {
        eprintln!(
            "aisbx: no LiteLLM connection — add one: aisbx litellm add <file.json> --key-stdin"
        );
    }
    outcome
}

/// `litellm ls`'s stdout and exit: when the secrets cannot be read, the connections are still
/// printed (key state unknown) and the command fails like any failed sbx call (125).
fn litellm_ls_report(
    all: &[litellm::Connection],
    secrets: anyhow::Result<sbx::Secrets>,
    last: Option<&str>,
    json: bool,
) -> (String, Outcome) {
    match secrets {
        Ok(s) => (litellm_ls_output(all, Some(&s), last, json), Ok(0)),
        Err(e) => (
            litellm_ls_output(all, None, last, json),
            Err(Fail::sandbox(format!(
                "could not read the stored secrets ({e:#}) — key state unknown"
            ))),
        ),
    }
}

/// Is the connection's key stored — the global row under its placeholder, targeted at its host?
/// `None` when the secrets could not be read.
fn key_stored(secrets: Option<&sbx::Secrets>, conn: &litellm::Connection) -> Option<bool> {
    let host = litellm::host(&conn.url);
    secrets.map(|s| {
        s.litellm_key(&conn.name)
            .is_some_and(|row| row.targets.iter().any(|t| t.trim() == host))
    })
}

/// `litellm ls`'s stdout: one JSON array with `--json`, else one line per connection.
fn litellm_ls_output(
    all: &[litellm::Connection],
    secrets: Option<&sbx::Secrets>,
    last: Option<&str>,
    json: bool,
) -> String {
    if json {
        let rows: Vec<serde_json::Value> = all
            .iter()
            .map(|c| {
                serde_json::json!({
                    "name": c.name,
                    "url": c.url,
                    "models": litellm::harvested_models(&c.name),
                    "key_stored": key_stored(secrets, c),
                    "last_used": last == Some(c.name.as_str()),
                })
            })
            .collect();
        return format!(
            "{}\n",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
    }
    let mut out = String::new();
    for c in all {
        let key = match key_stored(secrets, c) {
            Some(true) => "key stored",
            Some(false) => "key missing",
            None => "key ?",
        };
        let mark = match last == Some(c.name.as_str()) {
            true => "  (last used)",
            false => "",
        };
        out.push_str(&format!(
            "{}  {}  {} model(s)  {key}{mark}\n",
            c.name,
            c.url,
            litellm::harvested_models(&c.name)
        ));
    }
    out
}

/// A connection file: its name and URL. It reads `default_model` and `models`, which older files
/// carry, only to note that they are ignored.
#[derive(serde::Deserialize, Debug)]
struct ConnectionFile {
    name: String,
    url: String,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default)]
    default_model: Option<serde_json::Value>,
    #[serde(default)]
    models: Option<serde_json::Value>,
}

impl ConnectionFile {
    /// Does the file carry keys a connection no longer has?
    fn has_models(&self) -> bool {
        self.default_model.is_some() || self.models.is_some()
    }
}

/// A connection file, parsed and checked before anything is written or sbx is called, and
/// whether it carries the model keys a connection no longer has.
fn parse_connection(text: &str) -> Result<(litellm::Connection, bool), Fail> {
    let file: ConnectionFile = serde_json::from_str(text)
        .map_err(|e| Fail::usage(format!("not a connection file: {e}")))?;
    let models = file.has_models();
    let conn = litellm::Connection {
        name: file.name,
        url: litellm::normalize_url(&file.url),
        engine: file.engine,
    };
    litellm::validate(&conn).map_err(|e| Fail::usage(format!("connection refused: {e:#}")))?;
    Ok((conn, models))
}

/// A new connection never overwrites one of the same name; only `--replace` does.
fn add_refusal(name: &str, exists: bool, replace: bool) -> Result<(), Fail> {
    match exists && !replace {
        true => Err(Fail::usage(format!(
            "connection {name} exists — pass --replace to overwrite it"
        ))),
        false => Ok(()),
    }
}

/// A replaced connection on another host needs its key again: sbx cannot read the stored key back.
fn moved_host_refusal(
    old: Option<&litellm::Connection>,
    new: &litellm::Connection,
    key_given: bool,
) -> Result<(), Fail> {
    match old {
        Some(old) if !key_given && litellm::moves_host(old, new) => Err(Fail::usage(format!(
            "connection {} moves from {} to {} — pass its key again with --key-stdin",
            new.name,
            litellm::host(&old.url),
            litellm::host(&new.url)
        ))),
        _ => Ok(()),
    }
}

/// The key from stdin, without its trailing newline. Never printed.
fn read_key(input: &mut impl std::io::Read) -> Result<String, Fail> {
    let mut key = String::new();
    std::io::Read::read_to_string(input, &mut key)
        .map_err(|e| Fail::usage(format!("reading the key from stdin: {e}")))?;
    let key = key.trim_end_matches(['\n', '\r']).to_string();
    if key.trim().is_empty() {
        return Err(Fail::usage("--key-stdin: no key on stdin"));
    }
    Ok(key)
}

/// [`step`] with `input` written to the child's stdin (then closed) — how a key reaches sbx.
fn step_with_stdin(argv: &[String], input: &str) -> std::io::Result<ExitStatus> {
    let mut child = sbx_command(argv, false)
        .stdin(Stdio::piped())
        .stdout(stderr_stdio())
        .stderr(Stdio::inherit())
        .spawn()?;
    let written = match child.stdin.take() {
        Some(mut pipe) => writeln!(pipe, "{input}"),
        None => Ok(()),
    };
    let status = child.wait();
    written?;
    status
}

fn litellm_add(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["key-stdin", "replace"], &[])?;
    let file = match args.positional.as_slice() {
        [file] => file.clone(),
        [] => return Err(Fail::usage("which connection file? Pass a JSON file")),
        _ => return Err(Fail::usage("one connection file at a time")),
    };
    let text = std::fs::read_to_string(&file).map_err(|e| Fail::usage(format!("{file}: {e}")))?;
    let (conn, models) = parse_connection(&text)?;
    if conn.is_local() {
        return Err(Fail::usage(
            "that is an engine on this computer — add it with `aisbx local add --port PORT`",
        ));
    }
    if models {
        eprintln!(
            "aisbx: note: the file's \"models\" and \"default_model\" are ignored — every \
             sandbox reads the models from the gateway, and the agent picks one"
        );
    }
    let existed = litellm::exists(&conn.name);
    add_refusal(&conn.name, existed, args.has("replace"))?;
    moved_host_refusal(
        litellm::load(&conn.name).as_ref(),
        &conn,
        args.has("key-stdin"),
    )?;
    let key = match args.has("key-stdin") {
        true => Some(read_key(&mut std::io::stdin())?),
        false => None,
    };
    let host = litellm::host(&conn.url);
    if let Some(key) = key {
        let argv = sbx::secret_set_litellm_key_argv(host, &litellm::placeholder(&conn.name));
        eprintln!("aisbx: {} (the key on stdin)", argv.join(" "));
        // set-custom first: a connection is written only once its key is stored.
        match step_with_stdin(&argv, &key) {
            Ok(s) if s.success() => {}
            Ok(s) => {
                return Err(Fail::sandbox(format!(
                    "sbx secret set-custom failed ({s}) — connection {} not written",
                    conn.name
                )))
            }
            Err(e) => return Err(Fail::sandbox(format!("could not run sbx: {e}"))),
        }
    } else {
        eprintln!(
            "aisbx: note: no key stored for connection {} — `aisbx litellm add {file} \
             --key-stdin --replace` stores it",
            conn.name
        );
    }
    litellm::save(&conn).map_err(|e| Fail::failed(format!("{e:#}")))?;
    if !existed {
        let mut registry = state::Registry::load();
        registry.set_last_litellm(&conn.name);
        if let Err(e) = registry.save() {
            eprintln!("aisbx: could not record the last used connection ({e:#}) — harmless");
        }
    }
    eprintln!("aisbx: connection {} saved ({host})", conn.name);
    if args.has("key-stdin") {
        if let Err(e) = fetch_models(&conn) {
            eprintln!(
                "aisbx: {} — `aisbx litellm fetch {}` tries again",
                e.message, conn.name
            );
        }
    }
    Ok(0)
}

fn litellm_fetch(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &[], &[])?;
    let name = args.name()?;
    let conn =
        litellm::load(&name).ok_or_else(|| Fail::usage(format!("no LiteLLM connection {name}")))?;
    match conn.is_local() {
        true => fetch_local(&conn, None)?,
        false => fetch_models(&conn)?,
    }
    Ok(0)
}

// --- local engines ---------------------------------------------------------------------------

fn local_cmd(raw: &[String]) -> Outcome {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage("local needs discover, ls, add, fetch or rm"));
    };
    match sub.as_str() {
        "discover" => local_discover(rest),
        "ls" => local_ls(rest),
        "add" => local_add(rest),
        "fetch" => local_fetch(rest),
        "rm" => litellm_rm(rest),
        other => Err(Fail::usage(format!(
            "unknown local command: {other} (discover, ls, add, fetch or rm)"
        ))),
    }
}

/// The local connection on `port`, among `all`.
fn engine_on(all: &[litellm::Connection], port: u16) -> Option<&litellm::Connection> {
    all.iter().find(|c| litellm::port(&c.url) == Some(port))
}

fn local_discover(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &[])?;
    if !args.positional.is_empty() {
        return Err(Fail::usage("local discover takes no arguments"));
    }
    let found = crate::local::discover();
    let all = litellm::load_all();
    print!("{}", discover_output(&found, &all, args.has("json")));
    if found.iter().any(|f| f.key_source.is_some() || f.needs_key) {
        key_not_sent_warning();
    }
    if found.is_empty() && !args.has("json") {
        eprintln!(
            "aisbx: no engine answers on this computer — start one, or name its port: aisbx \
             local add --port PORT"
        );
    }
    Ok(0)
}

/// `local discover`'s stdout: one line per engine found, or one JSON array. Never a key.
fn discover_output(
    found: &[crate::local::Found],
    all: &[litellm::Connection],
    json: bool,
) -> String {
    if json {
        let rows: Vec<serde_json::Value> = (found.iter())
            .map(|f| {
                serde_json::json!({
                    "engine": f.engine.slug(),
                    "port": f.port,
                    "url": f.url(),
                    "models": f.models.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
                    "context": f.models.iter().filter_map(|m| m.limits.context).min(),
                    "anthropic_api": f.engine.anthropic(),
                    "needs_key": f.needs_key,
                    "key_found": f.key.is_some(),
                    "connection": engine_on(all, f.port).map(|c| c.name.clone()),
                })
            })
            .collect();
        return format!(
            "{}\n",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
    }
    let mut out = String::new();
    for f in found {
        let key = match (&f.key_source, f.needs_key) {
            (Some(source), _) => format!("  key from {source}"),
            (None, true) => "  wants a key".to_string(),
            (None, false) => String::new(),
        };
        let added = match engine_on(all, f.port) {
            Some(c) => format!("  (engine {})", c.name),
            None => String::new(),
        };
        out.push_str(&format!("{}{key}{added}\n", f.summary()));
    }
    out
}

fn local_ls(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &[])?;
    if !args.positional.is_empty() {
        return Err(Fail::usage("local ls takes no arguments"));
    }
    let all: Vec<litellm::Connection> = (litellm::load_all().into_iter())
        .filter(litellm::Connection::is_local)
        .collect();
    let secrets = match all.is_empty() {
        true => Ok(sbx::Secrets::default()),
        false => sbx::secrets(),
    };
    let (secrets, outcome) = match secrets {
        Ok(s) => (Some(s), Ok(0)),
        Err(e) => (
            None,
            Err(Fail::sandbox(format!(
                "could not read the stored secrets ({e:#}) — key state unknown"
            ))),
        ),
    };
    print!(
        "{}",
        local_ls_output(&all, secrets.as_ref(), args.has("json"))
    );
    if all
        .iter()
        .any(|c| key_stored(secrets.as_ref(), c) == Some(true))
    {
        key_not_sent_warning();
    }
    if all.is_empty() && !args.has("json") {
        eprintln!("aisbx: no local engine — add one: aisbx local add");
    }
    outcome
}

/// `local ls`'s stdout: one line per engine, or one JSON array.
fn local_ls_output(
    all: &[litellm::Connection],
    secrets: Option<&sbx::Secrets>,
    json: bool,
) -> String {
    if json {
        let rows: Vec<serde_json::Value> = (all.iter())
            .map(|c| {
                serde_json::json!({
                    "name": c.name,
                    "url": c.url,
                    "engine": c.engine,
                    "models": litellm::harvested_models(&c.name),
                    "key_stored": key_stored(secrets, c),
                })
            })
            .collect();
        return format!(
            "{}\n",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
    }
    let mut out = String::new();
    for c in all {
        let key = match key_stored(secrets, c) {
            Some(true) => "key stored",
            Some(false) => "no key",
            None => "key ?",
        };
        let engine = (c.engine.as_deref())
            .and_then(crate::local::Engine::parse)
            .map_or("engine ?", crate::local::Engine::label);
        out.push_str(&format!(
            "{}  {}  {engine}  {} model(s)  {key}\n",
            c.name,
            c.url,
            litellm::harvested_models(&c.name)
        ));
    }
    out
}

/// Whether sbx holds a key for this local engine. A failed read is no key: the warning it gates
/// only explains.
fn engine_key_stored(conn: &litellm::Connection) -> bool {
    sbx::secrets()
        .ok()
        .is_some_and(|s| key_stored(Some(&s), conn) == Some(true))
}

/// Store a connection's key with sbx, on stdin: the half that must succeed before
/// `connection.json` is written.
fn store_key(conn: &litellm::Connection, key: &str) -> Result<(), Fail> {
    let argv = sbx::secret_set_litellm_key_argv(
        litellm::host(&conn.url),
        &litellm::placeholder(&conn.name),
    );
    eprintln!("aisbx: {} (the key on stdin)", argv.join(" "));
    match step_with_stdin(&argv, key) {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(Fail::sandbox(format!(
            "sbx secret set-custom failed ({s}) — {} not written",
            conn.name
        ))),
        Err(e) => Err(Fail::sandbox(format!("could not run sbx: {e}"))),
    }
}

fn local_add(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["key-stdin", "replace"], &["port"])?;
    let wanted = match args.positional.as_slice() {
        [] => None,
        [name] if litellm::valid_name(name) => Some(name.clone()),
        [_] => return Err(Fail::usage("a name is 1–32 of a–z, 0–9 and “-”")),
        _ => return Err(Fail::usage("one engine at a time")),
    };
    let port = match args.one("port")? {
        Some(p) => Some(
            p.parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| Fail::usage(format!("--port {p:?}: a port of 1–65535")))?,
        ),
        None => None,
    };
    let all = litellm::load_all();
    let found = crate::local::discover();
    let found = pick_found(&found, &all, port, args.has("replace"))?;
    let key = match args.has("key-stdin") {
        true => Some(read_key(&mut std::io::stdin())?),
        false => found.key.clone(),
    };
    if found.needs_key && key.is_none() {
        return Err(Fail::usage(format!(
            "the engine on localhost:{} wants a key that aisbx could not read — pass it with \
             --key-stdin",
            found.port
        )));
    }
    let taken = |n: &str| all.iter().any(|c| c.name == n);
    let name = wanted.unwrap_or_else(|| found.default_name(&taken));
    let existed = litellm::exists(&name);
    add_refusal(&name, existed, args.has("replace"))?;
    if let Some(old) = all
        .iter()
        .find(|c| c.name == name)
        .filter(|c| !c.is_local())
    {
        return Err(Fail::usage(format!(
            "{} is a LiteLLM connection — pick another name",
            old.name
        )));
    }
    let mut conn = litellm::Connection::new(&name, found.url());
    conn.engine = Some(found.engine.slug().to_string());
    litellm::validate(&conn).map_err(|e| Fail::usage(format!("{e:#}")))?;
    if let Some(key) = &key {
        if let Some(source) = found.key_source.as_ref().filter(|_| !args.has("key-stdin")) {
            eprintln!("aisbx: the key comes from {source}");
        }
        store_key(&conn, key)?;
        key_not_sent_warning();
    }
    litellm::save(&conn).map_err(|e| Fail::failed(format!("{e:#}")))?;
    eprintln!(
        "aisbx: engine {name} saved: {} on {}",
        found.engine.label(),
        litellm::place(&conn.url)
    );
    if let Err(e) = fetch_local(&conn, key.as_deref()) {
        eprintln!(
            "aisbx: {} — `aisbx local fetch {name}` tries again",
            e.message
        );
    }
    println!("{name}");
    Ok(0)
}

/// The engine `local add` adds: the one on `port`, else the only one found that no engine is on
/// yet (with `--replace`, also one already added).
fn pick_found(
    found: &[crate::local::Found],
    all: &[litellm::Connection],
    port: Option<u16>,
    replace: bool,
) -> Result<crate::local::Found, Fail> {
    if let Some(port) = port {
        if let Some(f) = found.iter().find(|f| f.port == port) {
            return Ok(f.clone());
        }
        let probed = crate::local::discover_with(&[], &[port], &|_| None);
        return probed.into_iter().next().ok_or_else(|| {
            Fail::usage(format!(
                "no engine answers OpenAI's /v1/models on localhost:{port}"
            ))
        });
    }
    let new: Vec<&crate::local::Found> = (found.iter())
        .filter(|f| replace || engine_on(all, f.port).is_none())
        .collect();
    match new.as_slice() {
        [only] => Ok((*only).clone()),
        [] => Err(Fail::usage(
            "no engine found that is not added yet — name its port: --port PORT",
        )),
        more => Err(Fail::usage(format!(
            "{} engines found: {} — pick one: --port PORT",
            more.len(),
            more.iter()
                .map(|f| format!("{} on {}", f.engine.label(), f.port))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn local_fetch(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["key-stdin"], &[])?;
    let name = args.name()?;
    let conn = (litellm::load(&name).filter(litellm::Connection::is_local))
        .ok_or_else(|| Fail::usage(format!("no local engine {name}")))?;
    let key = match args.has("key-stdin") {
        true => Some(read_key(&mut std::io::stdin())?),
        false => None,
    };
    fetch_local(&conn, key.as_deref())?;
    Ok(0)
}

/// Read a local engine's model list on the host and keep it, as the dashboard's fetch does.
fn fetch_local(conn: &litellm::Connection, key: Option<&str>) -> Result<(), Fail> {
    let root = litellm::dir();
    let now = state::now_epoch();
    let _ = crate::model_fetch::mark_in(&root, &conn.name, now);
    let models = crate::local::fetch(conn, key).map_err(|e| Fail::failed(format!("{e:#}")))?;
    let count = models.len();
    crate::local::store(&root, conn, models, now as i64)
        .map_err(|e| Fail::failed(format!("{e:#}")))?;
    match count {
        1 => eprintln!("aisbx: engine {}: 1 model", conn.name),
        n => eprintln!("aisbx: engine {}: {n} models", conn.name),
    }
    Ok(())
}

/// Fetch a connection's model list through its fetcher sandbox ([`crate::model_fetch`]) and keep
/// it on the host, as the dashboard's fetch does.
fn fetch_models(conn: &litellm::Connection) -> Result<(), Fail> {
    use crate::model_fetch;
    let root = litellm::dir();
    let kit =
        model_fetch::ensure_kit_in(&root, conn).map_err(|e| Fail::failed(format!("{e:#}")))?;
    let fetcher = model_fetch::sandbox_name(&conn.name);
    let exists = find(&fetcher)?.is_some();
    let now = state::now_epoch();
    let _ = model_fetch::mark_in(&root, &conn.name, now);
    for step in fetch_steps(conn, &kit, exists) {
        eprintln!("aisbx: {}", step.label);
        if !crate::job::run_quiet(&step) {
            return Err(Fail::sandbox(format!("{} failed", step.label)));
        }
    }
    let text = sbx::read_models_cache(&fetcher)
        .ok_or_else(|| Fail::sandbox(format!("no model list to read from {fetcher}")))?;
    let harvest = crate::models::parse_sandbox_cache(&text, now as i64).ok_or_else(|| {
        Fail::sandbox(format!(
            "the model list from {fetcher} did not pass validation"
        ))
    })?;
    let path = litellm::harvest_file(&conn.name);
    crate::models::store_harvest(&path, &fetcher, &harvest, now as i64)
        .map_err(|e| Fail::failed(format!("{e:#}")))?;
    eprintln!(
        "aisbx: connection {}: {} models from the gateway",
        conn.name,
        harvest.models.len()
    );
    Ok(())
}

/// The `models-<sandbox>` kit that pins Claude Code's aliases to the picks saved for the
/// connection, where any are saved and still offered. `None` for the other agents.
fn claude_pins_kit(
    root: &Path,
    sandbox: &str,
    conn: &litellm::Connection,
    agent: litellm::Agent,
) -> Result<Option<PathBuf>, Fail> {
    if agent != litellm::Agent::Claude {
        return Ok(None);
    }
    let offer = litellm::Offer::read(root, conn, agent);
    crate::models::ensure_kit(sandbox, &offer.slots, &offer.models)
        .map_err(|e| Fail::sandbox(format!("{e:#}")))
}

/// The pre-run step of `aisbx run` for a sandbox on a connection that still exists: the
/// connection's model list and picks, into the agent's config ([`litellm::push_argv_in`]).
fn push_argv_in(
    root: &Path,
    sandbox: &str,
    conn: &litellm::Connection,
    agent: litellm::Agent,
) -> Option<Vec<String>> {
    litellm::push_argv_in(root, sandbox, conn, agent)
}

/// The connection a sandbox's kit list (`sbx inspect`'s absolute kit dirs) wires it to, and the
/// agent its kit is for.
fn connection_of_kits(kits: &[String]) -> Option<(String, litellm::Agent)> {
    kits.iter().find_map(|k| {
        let dir = Path::new(k).file_name()?.to_str()?;
        litellm::of_kit(dir).map(|(name, agent)| (name.to_string(), agent))
    })
}

/// The sandboxes on a connection, from `(sandbox, kit dirs)` pairs.
fn users_of(name: &str, sandboxes: &[(String, Vec<String>)]) -> Vec<String> {
    sandboxes
        .iter()
        .filter(|(_, kits)| connection_of_kits(kits).is_some_and(|(c, _)| c == name))
        .map(|(sandbox, _)| sandbox.clone())
        .collect()
}

/// `litellm rm` without `--force` while sandboxes use the connection.
fn rm_refusal(name: &str, users: &[String]) -> Fail {
    Fail::usage(format!(
        "connection {name} is used by {} — they stop authenticating once its key is gone; \
         remove or rebuild them first, or pass --force",
        users.join(", ")
    ))
}

/// Whether `litellm rm` has a key to remove. A keyless connection and an orphan key (no
/// `connection.json`) are both removed. A failed `secret ls` is an sbx failure (125).
fn rm_has_key(
    name: &str,
    exists: bool,
    secrets: anyhow::Result<sbx::Secrets>,
) -> Result<bool, Fail> {
    let secrets = secrets.map_err(|e| Fail::sandbox(format!("{e:#}")))?;
    let has_key = secrets.litellm_key(name).is_some();
    if !exists && !has_key {
        return Err(Fail::usage(format!("no LiteLLM connection {name}")));
    }
    Ok(has_key)
}

fn litellm_rm(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["force"], &[])?;
    let name = match args.positional.as_slice() {
        [name] => name.clone(),
        [] => return Err(Fail::usage("which connection? Pass its name")),
        _ => return Err(Fail::usage("one connection at a time")),
    };
    if !litellm::valid_name(&name) {
        return Err(Fail::usage("a connection name is 1–32 of a–z, 0–9 and “-”"));
    }
    // Never the host's keychain under `cargo test`, where no connection exists either.
    let secrets = match cfg!(any(test, feature = "test-support")) {
        true => Ok(sbx::Secrets::default()),
        false => sbx::secrets(),
    };
    let has_key = rm_has_key(&name, litellm::exists(&name), secrets)?;
    let force = args.has("force");
    let list = match sbx::list() {
        Ok(list) => list,
        Err(e) if force => {
            eprintln!("aisbx: warning: could not list the sandboxes ({e:#}) — removing anyway");
            Vec::new()
        }
        Err(e) => return Err(Fail::sandbox(format!("{e:#}"))),
    };
    let mut pairs = Vec::new();
    let mut unread = Vec::new();
    for entry in &list {
        match sbx::inspect(&entry.name) {
            Ok(i) => pairs.push((entry.name.clone(), i.kits)),
            Err(_) => unread.push(entry.name.clone()),
        }
    }
    let users = users_of(&name, &pairs);
    if !force {
        if !users.is_empty() {
            return Err(rm_refusal(&name, &users));
        }
        if !unread.is_empty() {
            return Err(Fail::sandbox(format!(
                "could not read the kits of {} — pass --force to remove {name} anyway",
                unread.join(", ")
            )));
        }
    } else if !users.is_empty() {
        eprintln!(
            "aisbx: warning: {} stop authenticating now, until rebuilt onto another connection",
            users.join(", ")
        );
    }
    if has_key {
        let argv = sbx::secret_rm_litellm_key_argv(&litellm::placeholder(&name));
        match step(&argv, false) {
            Ok(s) if s.success() => {}
            Ok(s) => return Err(Fail::sandbox(format!("removing the key failed ({s})"))),
            Err(e) => return Err(Fail::sandbox(format!("could not run sbx: {e}"))),
        }
    }
    // Its model fetcher goes with it; one that does not exist is no error.
    let fetcher = crate::model_fetch::sandbox_name(&name);
    if find(&fetcher).ok().flatten().is_some() {
        if let Err(e) = step(&sbx::rm_argv(&fetcher), false) {
            eprintln!("aisbx: could not remove {fetcher} ({e}) — `sbx rm {fetcher}` does");
        }
    }
    litellm::remove(&name).map_err(|e| Fail::failed(format!("{e:#}")))?;
    let mut registry = state::Registry::load();
    registry.clear_last_litellm(&name);
    if let Err(e) = registry.save() {
        eprintln!("aisbx: could not update the registry ({e:#}) — harmless");
    }
    eprintln!("aisbx: connection {name} removed");
    Ok(0)
}

/// `up`'s connection: the one named, else the only one. Several without `--litellm` is a usage
/// error naming them — `last` (the dashboard's last used) is only ever *named*, never chosen.
pub(crate) fn pick_connection(
    all: &[litellm::Connection],
    wanted: Option<&str>,
    last: Option<&str>,
    kind: litellm::Kind,
) -> Result<litellm::Connection, Fail> {
    let (what, flag, add) = match kind {
        litellm::Kind::Gateway => (
            "LiteLLM connection",
            "--litellm",
            "aisbx litellm add <file.json> --key-stdin",
        ),
        litellm::Kind::Local => ("local engine", "--local", "aisbx local add"),
    };
    let names: Vec<&str> = all.iter().map(|c| c.name.as_str()).collect();
    if let Some(name) = wanted {
        if !litellm::valid_name(name) {
            return Err(Fail::usage(format!(
                "{flag}: a {} name is 1–32 of a–z, 0–9 and “-”",
                kind.noun()
            )));
        }
        if let Some(c) = all.iter().find(|c| c.name == name) {
            return Ok(c.clone());
        }
        let hint = match names.is_empty() {
            true => format!("add one: {add}"),
            false => format!("one of: {}", names.join(", ")),
        };
        return Err(Fail::usage(format!("no {what} {name} — {hint}")));
    }
    match all {
        [] => Err(Fail::usage(format!(
            "no {what} on this host — add one: {add}"
        ))),
        [only] => Ok(only.clone()),
        _ => {
            let last = last
                .filter(|l| names.contains(l))
                .map(|l| format!(" (last used: {l})"))
                .unwrap_or_default();
            Err(Fail::usage(format!(
                "{} {what}s: {}{last} — pick one: {flag} <name>",
                names.len(),
                names.join(", ")
            )))
        }
    }
}

/// The connection `up` was asked for: `--litellm` on a gateway backend, `--local` on a local
/// one, neither on any other.
fn connection_flag(
    kind: Option<litellm::Kind>,
    litellm_flag: Option<String>,
    local_flag: Option<String>,
    backend: &str,
) -> Result<Option<String>, Fail> {
    use litellm::Kind;
    match (kind, litellm_flag, local_flag) {
        (Some(Kind::Gateway), wanted, None) | (Some(Kind::Local), None, wanted) => Ok(wanted),
        (None, None, None) => Ok(None),
        (Some(Kind::Gateway), _, Some(_)) => Err(Fail::usage(format!(
            "--local is only for the *-local backends, not {backend}"
        ))),
        (Some(Kind::Local), Some(_), _) => Err(Fail::usage(format!(
            "{backend} runs on a local engine: pass --local NAME, not --litellm"
        ))),
        (None, Some(_), _) => Err(Fail::usage(format!(
            "--litellm is only for the LiteLLM backends, not {backend}"
        ))),
        (None, None, Some(_)) => Err(Fail::usage(format!(
            "--local is only for the *-local backends, not {backend}"
        ))),
    }
}

// --- skills --------------------------------------------------------------------------------------

/// `aisbx skills ls | on | off | default | update | auto-update | repo`: which skills of sbx's shared store each
/// sandbox gets ([`store_skills`]). `ls`, and `on` / `off` for one sandbox, read sbx; the rest only
/// read and write `store-skills.json`.
fn skills_cmd(raw: &[String]) -> Outcome {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage(
            "skills needs ls, on, off, default, update, auto-update or repo",
        ));
    };
    let state_dir = state::state_dir();
    let printed = match sub.as_str() {
        "ls" => skills_ls_in(&state_dir, rest, &mut sbx::skills_ls, &mut || {
            model::home_dir()
                .map(|home| store_skills::host_folders(&home))
                .unwrap_or_default()
        })?,
        "on" | "off" => skills_switch_in(
            &state_dir,
            rest,
            sub == "on",
            &mut known_sandbox,
            &mut || sbx::skills_ls().ok().map(|store| store.skills),
        )?,
        "default" => skills_default_in(&state_dir, rest)?,
        "update" => skills_update_in(
            &state_dir,
            rest,
            &mut |repo| repo_skills_now(&state_dir, repo),
            &mut || sbx::skills_ls().ok().map(|store| store.skills),
            &mut |argv| run_sbx_quiet(argv),
        )?,
        "auto-update" => skills_auto_update_in(&state_dir, rest)?,
        "repo" => skills_repo_in(
            &state_dir,
            rest,
            &mut || sbx::skills_ls().ok().map(|store| store.skills),
            &mut |argv| run_sbx_quiet(argv),
        )?,
        other => {
            return Err(Fail::usage(format!(
                "unknown skills command: {other} (ls, on, off, default, update, auto-update or \
                 repo)"
            )))
        }
    };
    let code = printed.exit;
    printed.emit();
    Ok(code)
}

/// Each name once, in the order given, if [`store_skills::valid_name`] takes them all; else the
/// usage error for the first it refuses, after `prefix` (a flag, or nothing).
fn skill_names(names: &[String], prefix: &str) -> Result<Vec<String>, Fail> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if !store_skills::valid_name(name) {
            return Err(Fail::usage(format!(
                "{prefix}{name:?} is not a skill name: letters, digits, '.', '_' and '-', not \
                 starting with '.' or '-', at most 128 characters"
            )));
        }
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    Ok(out)
}

/// The switches file, or exit 1 naming why it cannot be read.
fn load_switches(state_dir: &Path) -> Result<Switches, Fail> {
    store_skills::load(&store_skills::config_path(state_dir))
        .map_err(|e| Fail::failed(format!("{e:#}")))
}

/// The note for the switched `skills` that the store (`held`) does not hold yet, if any.
fn not_in_store_note(skills: &[String], held: &[String]) -> Option<String> {
    let missing: Vec<&str> = skills
        .iter()
        .filter(|s| !held.contains(s))
        .map(String::as_str)
        .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "aisbx: note: the shared store does not hold {} yet; the switch applies once it does \
             (`sbx skills add REPO`)",
            missing.join(", ")
        )
    })
}

/// [`skills_cmd`]'s `ls`, with sbx's store list and the host's skills folders handed in, for the
/// tests.
fn skills_ls_in(
    state_dir: &Path,
    raw: &[String],
    store: &mut dyn FnMut() -> anyhow::Result<sbx::SkillsStore>,
    host: &mut dyn FnMut() -> Vec<store_skills::HostFolder>,
) -> Result<Printed, Fail> {
    let args = Args::parse(raw, &["json"], &[])?;
    if let Some(extra) = args.trailing.first() {
        return Err(Fail::usage(format!(
            "skills ls takes no argument after --: {extra}"
        )));
    }
    let sandbox = match args.positional.as_slice() {
        [] => None,
        [name] => Some(name.as_str()),
        _ => return Err(Fail::usage("skills ls takes at most one sandbox name")),
    };
    let switches = load_switches(state_dir)?;
    let store = store().map_err(|e| Fail::sandbox(one_line(&format!("{e:#}"))))?;
    Ok(skills_ls_output(
        &store,
        &switches,
        &host(),
        sandbox,
        args.has("json"),
    ))
}

/// `skills ls` from what sbx and the files hold: one tab-separated line per store skill in
/// [`store_skills::groups`] order (name, source, on or off for every sandbox; with `sandbox` also
/// on or off for it, then `own` or nothing), or the `--json` document.
fn skills_ls_output(
    store: &sbx::SkillsStore,
    switches: &Switches,
    host: &[store_skills::HostFolder],
    sandbox: Option<&str>,
    json: bool,
) -> Printed {
    use store_skills::Source;
    let groups = store_skills::groups(&store.skills, &switches.origins, host);
    let mut out = Printed::default();
    if json {
        let mut skills: Vec<serde_json::Value> = Vec::new();
        for (source, names) in &groups {
            let source = match source {
                Source::Folder(dir) => serde_json::json!({ "folder": dir }),
                Source::Repo(repo) => serde_json::json!({ "repo": repo }),
                Source::Unknown => serde_json::Value::Null,
            };
            for name in names {
                let mut row = serde_json::json!({
                    "name": name,
                    "source": source,
                    "all": switches.global(name),
                });
                if let Some(sandbox) = sandbox {
                    row["on"] = switches.is_on(sandbox, name).into();
                    row["own"] = switches.own(sandbox, name).is_some().into();
                }
                skills.push(row);
            }
        }
        let doc = serde_json::json!({
            "store": store.store,
            "auto_update": switches.auto_update(),
            "skills": skills,
        });
        out.stdout = format!(
            "{}\n",
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        );
        return out;
    }
    let cell = |text: &str| text.replace(['\t', '\n', '\r'], " ");
    for (source, names) in &groups {
        let source = match source {
            Source::Folder(dir) => cell(dir),
            Source::Repo(repo) => cell(repo),
            Source::Unknown => "-".to_string(),
        };
        for name in names {
            let all = on_off(switches.global(name));
            out.stdout
                .push_str(&format!("{}\t{source}\t{all}", cell(name)));
            if let Some(sandbox) = sandbox {
                let own = match switches.own(sandbox, name) {
                    Some(_) => "own",
                    None => "",
                };
                let on = on_off(switches.is_on(sandbox, name));
                out.stdout.push_str(&format!("\t{on}\t{own}"));
            }
            out.stdout.push('\n');
        }
    }
    if store.skills.is_empty() {
        out.stderr.push(
            "the shared store holds no skills; add some with `sbx skills add REPO` or `sbx \
             skills import`"
                .into(),
        );
    }
    let mut switched: Vec<&str> = switches.on.iter().map(String::as_str).collect();
    if let Some(own) = sandbox.and_then(|s| switches.sandboxes.get(s)) {
        switched.extend(own.on.iter().chain(&own.off).map(String::as_str));
    }
    switched.sort_unstable();
    switched.dedup();
    switched.retain(|s| !store.skills.iter().any(|held| held == s));
    if !switched.is_empty() {
        out.stderr.push(format!(
            "switches for skills not in the store: {}; each applies once its skill is there",
            switched.join(", ")
        ));
    }
    out.stderr
        .push(format!("auto-update: {}", on_off(switches.auto_update())));
    out
}

/// [`skills_cmd`]'s `on` and `off`, with the sandbox check and sbx's store list handed in, for
/// the tests. Every name is checked before anything runs or is written.
fn skills_switch_in(
    state_dir: &Path,
    raw: &[String],
    on: bool,
    known: &mut dyn FnMut(&str) -> Result<(), Fail>,
    held: &mut dyn FnMut() -> Option<Vec<String>>,
) -> Result<Printed, Fail> {
    let word = on_off(on);
    let (sandbox, skills) = switch_args(raw, word)?;
    if let Some(name) = &sandbox {
        known(name)?;
    }
    let scope = match &sandbox {
        Some(name) => Scope::Sandbox(name.as_str()),
        None => Scope::All,
    };
    let saved = store_skills::update(&store_skills::config_path(state_dir), |s| {
        for skill in &skills {
            s.set(scope, skill, on);
        }
        Ok(())
    })
    .map_err(|e| Fail::failed(format!("{e:#}")))?;
    let mut out = Printed::default();
    out.stderr.push(format!(
        "{word} for {}: {} (from the next start by aisbx run or the dashboard)",
        sandbox.as_deref().unwrap_or("every sandbox"),
        skills.join(", ")
    ));
    if sandbox.is_none() {
        for skill in &skills {
            let kept: Vec<&str> = (saved.sandboxes.iter())
                .filter(|(_, own)| own.get(skill) == Some(!on))
                .map(|(name, _)| name.as_str())
                .collect();
            if !kept.is_empty() {
                out.stderr.push(format!(
                    "aisbx: note: an own switch keeps {skill} {} in {}; `aisbx skills default \
                     NAME {skill}` drops it",
                    on_off(!on),
                    kept.join(", ")
                ));
            }
        }
    }
    if let Some(note) = held().and_then(|held| not_in_store_note(&skills, &held)) {
        out.stderr.push(note);
    }
    Ok(out)
}

/// `--global SKILL...` or `SANDBOX SKILL...`: the sandbox (`None` for every sandbox) and at least one
/// store skill, each checked ([`skill_names`]). `--global` takes every positional as a skill,
/// wherever the flag stands.
fn switch_args(raw: &[String], word: &str) -> Result<(Option<String>, Vec<String>), Fail> {
    let args = Args::parse(raw, &["global"], &[])?;
    if let Some(extra) = args.trailing.first() {
        return Err(Fail::usage(format!(
            "skills {word} takes no argument after --: {extra}"
        )));
    }
    if args.has("global") {
        if args.positional.is_empty() {
            return Err(Fail::usage(format!(
                "which skills to switch {word} for every sandbox? Pass SKILL"
            )));
        }
        return Ok((None, skill_names(&args.positional, "")?));
    }
    match args.positional.as_slice() {
        [] => Err(Fail::usage("which sandbox? Pass its name, or --global")),
        [name] => Err(Fail::usage(format!(
            "which skills to switch {word} for {name}? Pass SKILL"
        ))),
        [name, skills @ ..] => Ok((Some(name.clone()), skill_names(skills, "")?)),
    }
}

/// [`skills_cmd`]'s `default`: drop the sandbox's own switches, all of them or those of the named
/// skills, so it follows the switches for every sandbox. The sandbox need not exist: the switches
/// of a removed one can go too.
fn skills_default_in(state_dir: &Path, raw: &[String]) -> Result<Printed, Fail> {
    let args = Args::parse(raw, &[], &[])?;
    if let Some(extra) = args.trailing.first() {
        return Err(Fail::usage(format!(
            "skills default takes no argument after --: {extra}"
        )));
    }
    let Some((name, rest)) = args.positional.split_first() else {
        return Err(Fail::usage("which sandbox? Pass its name"));
    };
    let skills = skill_names(rest, "")?;
    let mut changed = false;
    store_skills::update(&store_skills::config_path(state_dir), |s| {
        changed = s.reset(name, &skills);
        Ok(())
    })
    .map_err(|e| Fail::failed(format!("{e:#}")))?;
    let which = match skills.is_empty() {
        true => String::new(),
        false => format!(" for {}", skills.join(", ")),
    };
    let mut out = Printed::default();
    out.stderr.push(match changed {
        true => format!("{name} follows the switches for every sandbox again{which}"),
        false => format!("{name} has no own switch{which}; nothing changed"),
    });
    Ok(out)
}

/// One repository's skills as its fetched commit holds them, each with its content id: mirrored
/// into [`store_skills::cache_root`], read by git. Never prompts for credentials.
fn repo_skills_now(state_dir: &Path, repo: &str) -> Result<Vec<(String, String)>, String> {
    let entry = skill_repos::Repo {
        source: repo.to_string(),
        git_ref: None,
        via: skill_repos::Method::Auto,
    };
    let root = store_skills::cache_root(state_dir);
    std::fs::create_dir_all(&root).map_err(|e| format!("creating {}: {e}", root.display()))?;
    let fetched = skill_repos::fetch(&entry, &root, &skill_repos::Env::from_host())
        .map_err(|why| why.join("; "))?;
    let dir = root.join(entry.id()?);
    let (found, _) = skill_select::discover(&dir, &fetched.commit).map_err(|e| format!("{e:#}"))?;
    Ok(found.into_iter().map(|f| (f.name, f.content)).collect())
}

/// Run one sbx command without a person to answer; its error output is the reason it failed.
fn run_sbx_quiet(argv: &[String]) -> Result<(), String> {
    let out = sbx_command(argv, false)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run sbx: {e}"))?;
    match out.status.success() {
        true => Ok(()),
        false => {
            let why = String::from_utf8_lossy(&out.stderr);
            let why = why.trim().lines().last().unwrap_or("no reason given");
            Err(format!(
                "{} exited {}: {why}",
                argv[..3].join(" "),
                out.status
            ))
        }
    }
}

/// How `skills update` reads one repository's skills, with their content ids
/// ([`repo_skills_now`]).
type RepoSkills<'a> = dyn FnMut(&str) -> Result<Vec<(String, String)>, String> + 'a;

/// `skills update`: keep the store's skills in step with every repository the dashboard added
/// skills from ([`store_skills::Switches::repos`]): new skills in, changed ones replaced, deleted
/// ones out. One stdout line per repository that changed or failed; exit 1 when one failed. The
/// repositories' skills (`found`), the store list and the sbx runs are handed in, for the tests.
fn skills_update_in(
    state_dir: &Path,
    raw: &[String],
    found: &mut RepoSkills<'_>,
    store: &mut dyn FnMut() -> Option<Vec<String>>,
    run: &mut dyn FnMut(&[String]) -> Result<(), String>,
) -> Result<Printed, Fail> {
    let args = Args::parse(raw, &[], &["track"])?;
    if !args.positional.is_empty() || !args.trailing.is_empty() {
        return Err(Fail::usage("skills update takes only --track REPO"));
    }
    let just_added = args.one("track")?;
    if let Some(repo) = &just_added {
        if !sbx::skills_repo_ok(repo) {
            return Err(Fail::usage(
                "--track takes the repository as `sbx skills add` took it: owner/repo or a Git URL",
            ));
        }
        store_skills::update(&store_skills::config_path(state_dir), |s| {
            s.track(repo);
            Ok(())
        })
        .map_err(|e| Fail::failed(format!("{e:#}")))?;
    }
    let switches = load_switches(state_dir)?;
    let mut out = Printed::default();
    if switches.repos.is_empty() {
        out.stderr.push(
            "no repository to update: add skills from one on Skills (K) with a, or with \
             `sbx skills add REPO`"
                .into(),
        );
        return Ok(out);
    }
    let mut lines: Vec<String> = Vec::new();
    let mut done: Vec<(String, store_skills::RepoPlan)> = Vec::new();
    let mut failed = false;
    let held = match switches.repos.values().all(|t| t.paused) {
        true => Vec::new(),
        false => store().ok_or_else(|| Fail::sandbox("sbx skills ls failed"))?,
    };
    for (repo, tracked) in &switches.repos {
        if tracked.paused {
            lines.push(store_skills::paused_line(repo));
            continue;
        }
        let plan = found(repo).and_then(|found| {
            let fresh = just_added.as_deref() == Some(repo.as_str());
            let plan = store_skills::plan_repo(
                repo,
                tracked,
                &found,
                &held,
                &switches.origins,
                fresh && tracked.known.is_empty(),
            );
            let add = plan.to_add();
            if !add.is_empty() {
                run(&sbx::skills_add_argv(repo, &add))?;
            }
            if !plan.deleted.is_empty() {
                run(&sbx::skills_rm_argv(&plan.deleted))?;
            }
            Ok(plan)
        });
        match plan {
            Ok(plan) => {
                lines.extend(store_skills::report_line(repo, &plan));
                done.push((repo.clone(), plan));
            }
            Err(why) => {
                failed = true;
                lines.push(format!("{repo}: not updated: {why}"));
            }
        }
    }
    let now = state::now_epoch();
    let report = lines.clone();
    store_skills::update(&store_skills::config_path(state_dir), |s| {
        for (repo, plan) in done {
            s.record(
                (plan
                    .to_add()
                    .into_iter()
                    .chain(plan.claimed.iter().cloned()))
                .map(|skill| (skill, store_skills::Origin::Repo(repo.clone()))),
            );
            for skill in &plan.deleted {
                s.forget_skill(skill);
            }
            if let Some(tracked) = s.repos.get_mut(&repo) {
                tracked.known = plan.known;
            }
        }
        s.updated_at = Some(now);
        s.last_report = report;
        Ok(())
    })
    .map_err(|e| Fail::failed(format!("{e:#}")))?;
    out.stdout = lines.iter().map(|l| format!("{l}\n")).collect();
    if lines.is_empty() {
        out.stderr.push("the skills from Git are up to date".into());
    }
    if failed {
        out.exit = 1;
    }
    Ok(out)
}

/// `skills repo ls | rm | pause | resume`: the Git repositories the updates keep in step
/// ([`store_skills::Switches::repos`]). `ls`, `pause` and `resume` only read and write
/// `store-skills.json`; `rm` reads the store, removes the repository's skills from it and then
/// forgets what the store no longer holds. The store list and the sbx run are handed in, for the
/// tests.
fn skills_repo_in(
    state_dir: &Path,
    raw: &[String],
    store: &mut dyn FnMut() -> Option<Vec<String>>,
    run: &mut dyn FnMut(&[String]) -> Result<(), String>,
) -> Result<Printed, Fail> {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage("skills repo needs ls, rm, pause or resume"));
    };
    let flags: &[&str] = match sub.as_str() {
        "ls" => &["json"],
        "rm" | "pause" | "resume" => &[],
        other => {
            return Err(Fail::usage(format!(
                "unknown skills repo command: {other} (ls, rm, pause or resume)"
            )))
        }
    };
    let args = Args::parse(rest, flags, &[])?;
    if let Some(extra) = args.trailing.first() {
        return Err(Fail::usage(format!(
            "skills repo {sub} takes no argument after --: {extra}"
        )));
    }
    let switches = load_switches(state_dir)?;
    if sub == "ls" {
        if !args.positional.is_empty() {
            return Err(Fail::usage("skills repo ls takes no repository"));
        }
        return Ok(skills_repo_ls_output(&switches, args.has("json")));
    }
    let [repo] = args.positional.as_slice() else {
        return Err(Fail::usage(format!(
            "skills repo {sub} takes one repository, as `aisbx skills repo ls` lists it"
        )));
    };
    if !switches.repos.contains_key(repo) {
        return Err(Fail::usage(format!(
            "{repo} is not a repository the updates keep in step; `aisbx skills repo ls` lists them"
        )));
    }
    let path = store_skills::config_path(state_dir);
    let mut out = Printed::default();
    if sub == "pause" || sub == "resume" {
        let paused = sub == "pause";
        let mut changed = false;
        store_skills::update(&path, |s| {
            changed = s.set_paused(repo, paused)?;
            Ok(())
        })
        .map_err(|e| Fail::failed(format!("{e:#}")))?;
        let state = if paused { "paused" } else { "updating" };
        out.stderr.push(match changed {
            true => format!("{repo}: {state}"),
            false => format!("{repo} is {state} already; nothing changed"),
        });
        return Ok(out);
    }
    let held = store().ok_or_else(|| Fail::sandbox("sbx skills ls failed"))?;
    let skills = switches.skills_of(repo, &held);
    let removed = match skills.is_empty() {
        true => Ok(()),
        false => run(&sbx::skills_rm_argv(&skills)),
    };
    let left = match skills.is_empty() {
        true => held,
        false => store().ok_or_else(|| Fail::sandbox("sbx skills ls failed"))?,
    };
    let saved = store_skills::update(&path, |s| {
        s.forget_repo(repo, &left);
        Ok(())
    })
    .map_err(|e| Fail::failed(format!("{e:#}")))?;
    for skill in skills.iter().filter(|s| !left.contains(s)) {
        out.stdout.push_str(&format!("{skill}\n"));
    }
    if let Err(why) = removed {
        out.stderr.push(format!(
            "{repo}: not every skill was removed: {why}; it stays in the list, run this again"
        ));
        out.exit = EXIT_SANDBOX;
        return Ok(out);
    }
    out.stderr.push(match saved.repos.contains_key(repo) {
        true => format!("{repo}: its skills are still in the store; it stays in the list"),
        false => format!("{repo}: removed with {} of its skills", skills.len()),
    });
    Ok(out)
}

/// `skills repo ls`: one tab-separated line per tracked repository (the source as typed,
/// `updating` or `paused`, its recorded skills joined by `,` or `-`), or the `--json` document.
fn skills_repo_ls_output(switches: &Switches, json: bool) -> Printed {
    let recorded = |repo: &str| -> Vec<String> {
        (switches.origins.iter())
            .filter(|(_, o)| **o == store_skills::Origin::Repo(repo.to_string()))
            .map(|(skill, _)| skill.clone())
            .collect()
    };
    let mut out = Printed::default();
    if json {
        let repos: Vec<serde_json::Value> = (switches.repos.iter())
            .map(|(repo, tracked)| {
                serde_json::json!({
                    "repo": repo,
                    "paused": tracked.paused,
                    "skills": recorded(repo),
                })
            })
            .collect();
        let doc = serde_json::json!({
            "auto_update": switches.auto_update(),
            "repos": repos,
        });
        out.stdout = format!(
            "{}\n",
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        );
        return out;
    }
    for (repo, tracked) in &switches.repos {
        let state = if tracked.paused { "paused" } else { "updating" };
        let skills = recorded(repo);
        let skills = match skills.is_empty() {
            true => "-".to_string(),
            false => skills.join(","),
        };
        let repo = repo.replace(['\t', '\n', '\r'], " ");
        out.stdout.push_str(&format!("{repo}\t{state}\t{skills}\n"));
    }
    if switches.repos.is_empty() {
        out.stderr
            .push("no repository is kept in step: add skills from one on Skills (K) with a".into());
    }
    out.stderr
        .push(format!("auto-update: {}", on_off(switches.auto_update())));
    out
}

/// `skills auto-update [on|off]`: print the daily update switch of the store's Git skills, or set
/// it. Absent in the file is on.
fn skills_auto_update_in(state_dir: &Path, raw: &[String]) -> Result<Printed, Fail> {
    let args = Args::parse(raw, &[], &[])?;
    let refused = || Fail::usage("skills auto-update takes on, off or nothing");
    if !args.trailing.is_empty() {
        return Err(refused());
    }
    let mut out = Printed::default();
    match args.positional.as_slice() {
        [] => out.stdout = format!("{}\n", on_off(load_switches(state_dir)?.auto_update())),
        [word] if word == "on" || word == "off" => {
            store_skills::update(&store_skills::config_path(state_dir), |s| {
                s.auto_update = Some(word == "on");
                Ok(())
            })
            .map_err(|e| Fail::failed(format!("{e:#}")))?;
            out.stderr.push(format!("auto-update: {word}"));
        }
        _ => return Err(refused()),
    }
    Ok(out)
}

// --- skill-repo ----------------------------------------------------------------------------------

/// `aisbx skill-repo add | rm | ls | fetch | auto-update`: the skill repositories, their cache
/// ([`skill_repos`]) and the auto-update switch. Nothing here reads or touches a sandbox.
#[deprecated(note = "use aisbx skills; docs/deprecations.md#skill-repos")]
fn skill_repo(raw: &[String]) -> Outcome {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage(
            "skill-repo needs add, rm, ls, fetch or auto-update",
        ));
    };
    match sub.as_str() {
        "add" => skill_repo_add(rest),
        "rm" => skill_repo_rm(rest),
        "ls" => skill_repo_ls(rest),
        "fetch" => skill_repo_fetch(rest),
        "auto-update" => skill_repo_auto_update(rest),
        other => Err(Fail::usage(format!("unknown skill-repo command: {other}"))),
    }
}

/// Everything is checked before the list is opened, so a refusal (exit 2) writes nothing. The
/// messages never quote the source: a refused one may be a pasted token.
fn skill_repo_add(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &[], &["ref", "via"])?;
    let source = match args.positional.as_slice() {
        [source] => source.clone(),
        [] => {
            return Err(Fail::usage(
                "which repository? Pass owner/repo or a Git URL",
            ))
        }
        _ => return Err(Fail::usage("one repository at a time")),
    };
    let parsed = skill_repos::parse_source(&source)
        .map_err(|e| Fail::usage(format!("source refused: {e}")))?;
    let git_ref = args.one("ref")?;
    if git_ref
        .as_deref()
        .is_some_and(|r| !skill_repos::valid_ref(r))
    {
        return Err(Fail::usage(
            "--ref must be a branch or tag name: letters, digits, . _ / -, at most 200, \
             no leading - and no ..",
        ));
    }
    let via = match args.one("via")? {
        None => skill_repos::Method::Auto,
        Some(v) => skill_repos::Method::parse(&v)
            .ok_or_else(|| Fail::usage("--via is auto, gh, ssh, token or git"))?,
    };
    skill_repos::supports(&parsed, via)
        .map_err(|e| Fail::usage(format!("--via {}: {e}", via.as_str())))?;
    let id = skill_repos::add(&state::state_dir(), &source, git_ref.as_deref(), via)
        .map_err(|e| Fail::failed(format!("{e:#}")))?;
    println!("{id}");
    Ok(0)
}

fn skill_repo_rm(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &[], &[])?;
    let handle = match args.positional.as_slice() {
        [handle] => handle.clone(),
        [] => return Err(Fail::usage("which skill repo? Pass its id or source")),
        _ => return Err(Fail::usage("one skill repo at a time")),
    };
    match skill_repos::remove(&state::state_dir(), &handle)
        .map_err(|e| Fail::failed(format!("{e:#}")))?
    {
        Some(id) => {
            eprintln!("removed {id} and its cache");
            Ok(0)
        }
        None => Err(Fail::failed(format!(
            "no configured skill repo is {}",
            shown_handle(&handle)
        ))),
    }
}

/// A handle as it may be quoted back: an id or a source that passed the checks, never anything
/// else (it could be a pasted token).
fn shown_handle(handle: &str) -> String {
    if skill_repos::is_id(handle) || skill_repos::parse_source(handle).is_ok() {
        handle.to_string()
    } else {
        "that (neither an id nor an accepted source)".to_string()
    }
}

/// What a skill-repo command printed: stdout as one text, stderr as lines — so the tests can
/// hold the stdout contract without capturing the process's own streams.
#[derive(Debug, Default)]
struct Printed {
    stdout: String,
    stderr: Vec<String>,
    /// The exit code; 0 unless a part failed.
    exit: u8,
}

impl Printed {
    fn emit(self) {
        for line in &self.stderr {
            eprintln!("{line}");
        }
        print!("{}", self.stdout);
        let _ = std::io::stdout().flush();
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// The global auto-update switch, as `skill-repos.json` holds it (absent: on).
fn auto_update_of(state_dir: &Path) -> Result<bool, Fail> {
    skill_repos::load(&skill_repos::config_path(state_dir))
        .map(|c| c.auto_update())
        .map_err(|e| Fail::failed(format!("{e:#}")))
}

fn skill_repo_ls(raw: &[String]) -> Outcome {
    skill_repo_ls_in(&state::state_dir(), raw)?.emit();
    Ok(0)
}

fn skill_repo_ls_in(state_dir: &Path, raw: &[String]) -> Result<Printed, Fail> {
    let args = Args::parse(raw, &["json"], &[])?;
    if !args.positional.is_empty() {
        return Err(Fail::usage("skill-repo ls takes no arguments"));
    }
    let listed = skill_repos::list(state_dir).map_err(|e| Fail::failed(format!("{e:#}")))?;
    let auto_update = auto_update_of(state_dir)?;
    let mut out = Printed::default();
    if args.has("json") {
        let doc = skill_repos::list_json(&listed, auto_update);
        out.stdout = format!(
            "{}\n",
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        );
        return Ok(out);
    }
    for l in &listed {
        let cache = match &l.cache {
            Some((_, commit, at)) => format!(
                "{} from {}",
                skill_repos::short(commit),
                state::format_local(*at)
            ),
            None => "not cached".to_string(),
        };
        out.stdout.push_str(&format!(
            "{}  {}  {}  via {}  {cache}\n",
            l.id,
            l.repo.source,
            l.repo.git_ref.as_deref().unwrap_or("default branch"),
            l.repo.via.as_str()
        ));
    }
    if listed.is_empty() {
        out.stderr.push(
            "no skill repos configured; add one with `aisbx skill-repo add owner/repo`".into(),
        );
    }
    out.stderr
        .push(format!("auto-update: {}", on_off(auto_update)));
    Ok(out)
}

/// `skill-repo auto-update [on|off]`: print the switch, or set it.
fn skill_repo_auto_update(raw: &[String]) -> Outcome {
    skill_repo_auto_update_in(&state::state_dir(), raw)?.emit();
    Ok(0)
}

fn skill_repo_auto_update_in(state_dir: &Path, raw: &[String]) -> Result<Printed, Fail> {
    let args = Args::parse(raw, &[], &[])?;
    if !args.trailing.is_empty() {
        return Err(Fail::usage(
            "skill-repo auto-update takes on, off or nothing",
        ));
    }
    let mut out = Printed::default();
    match args.positional.as_slice() {
        [] => out.stdout = format!("{}\n", on_off(auto_update_of(state_dir)?)),
        [word] if word == "on" || word == "off" => {
            skill_repos::set_auto_update(state_dir, word == "on")
                .map_err(|e| Fail::failed(format!("{e:#}")))?;
            out.stderr.push(format!("auto-update: {word}"));
        }
        _ => {
            return Err(Fail::usage(
                "skill-repo auto-update takes on, off or nothing",
            ))
        }
    }
    Ok(out)
}

/// Fetch the named entries (all without arguments, then drop orphaned cache folders); one line
/// per entry on stderr plus its skill report, exit 1 when any failed.
fn skill_repo_fetch(raw: &[String]) -> Outcome {
    let env = skill_repos::Env::from_host();
    let mut fetch = |repo: &skill_repos::Repo, root: &Path| skill_repos::fetch(repo, root, &env);
    let mut say = |line: String| eprintln!("{line}");
    let (code, stdout) = skill_repo_fetch_in(&state::state_dir(), raw, &mut fetch, &mut say)?;
    print!("{stdout}");
    let _ = std::io::stdout().flush();
    Ok(code)
}

type FetchResult = Result<skill_repos::Fetched, Vec<String>>;

/// [`skill_repo_fetch`] with the fetch and stderr handed in, for the tests. Each human line goes
/// to `say` at once; returns the exit code and stdout (the `--json` document, or nothing).
fn skill_repo_fetch_in(
    state_dir: &Path,
    raw: &[String],
    fetch: &mut dyn FnMut(&skill_repos::Repo, &Path) -> FetchResult,
    say: &mut dyn FnMut(String),
) -> Result<(u8, String), Fail> {
    let args = Args::parse(raw, &["json"], &[])?;
    let json = args.has("json");
    let config_path = skill_repos::config_path(state_dir);
    let config = skill_repos::load(&config_path).map_err(|e| Fail::failed(format!("{e:#}")))?;
    let auto_update = config.auto_update();
    let root = skill_repos::cache_root(state_dir);
    let mut reports: Vec<skill_select::FetchReport> = Vec::new();
    let mut failed = false;
    let mut chosen: Vec<usize> = Vec::new();
    if args.positional.is_empty() {
        chosen.extend(0..config.repos.len());
    }
    for handle in &args.positional {
        let found = skill_repos::matching(&config, handle);
        if found.is_empty() {
            say(format!(
                "aisbx: no configured skill repo is {}",
                shown_handle(handle)
            ));
            failed = true;
        }
        for i in found {
            if !chosen.contains(&i) {
                chosen.push(i);
            }
        }
    }
    for i in chosen {
        let repo = &config.repos[i];
        let id = repo.id().unwrap_or_default();
        let before = skill_select::read_cache(state_dir, &id).ok();
        let fetched = match fetch(repo, &root) {
            Ok(fetched) => {
                for attempt in &fetched.failures {
                    say(format!("{id}: {attempt}"));
                }
                say(format!(
                    "{id}: {} ({})",
                    skill_repos::short(&fetched.commit),
                    fetched.method.as_str()
                ));
                true
            }
            Err(attempts) => {
                for attempt in &attempts {
                    say(format!("{id}: {attempt}"));
                }
                say(format!("{id}: failed"));
                failed = true;
                false
            }
        };
        let (report, warnings) =
            skill_select::fetch_report(state_dir, &id, before.as_ref(), fetched, auto_update);
        for warning in warnings {
            say(format!("aisbx: warning: {warning}"));
        }
        for line in report.lines() {
            say(line);
        }
        reports.push(report);
    }
    if args.positional.is_empty() {
        // Read the list again: an entry added while the fetches ran is not an orphan.
        if let Ok(now) = skill_repos::load(&config_path) {
            let keep: Vec<String> = now.repos.iter().filter_map(|r| r.id().ok()).collect();
            for orphan in skill_repos::prune_orphans(&root, &keep) {
                say(format!("removed {orphan}, a cache no configured repo owns"));
            }
        }
    }
    let stdout = if json {
        let doc = skill_select::fetch_json(auto_update, &reports);
        format!(
            "{}\n",
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        )
    } else {
        String::new()
    };
    Ok((if failed { 1 } else { 0 }, stdout))
}

// --- skill ---------------------------------------------------------------------------------------

/// `aisbx skill add | rm | ls | sync`: which skills of the cached skill repos each sandbox gets
/// ([`skill_select`]). `rm` and `ls` only read and write the selection file.
#[deprecated(note = "use aisbx skills; docs/deprecations.md#skill-repos")]
fn skill(raw: &[String]) -> Outcome {
    let Some((sub, rest)) = raw.split_first() else {
        return Err(Fail::usage("skill needs add, rm, ls or sync"));
    };
    match sub.as_str() {
        "add" => skill_add(rest),
        "rm" => skill_rm(rest),
        "ls" => skill_ls(rest),
        "sync" => skill_sync(rest),
        other => Err(Fail::usage(format!("unknown skill command: {other}"))),
    }
}

/// Check every spec's spelling (exit 2), before anything else runs.
fn parse_specs(specs: &[String]) -> Result<(), Fail> {
    for spec in specs {
        skill_select::parse_spec(spec).map_err(|e| Fail::usage(format!("--skill: {e}")))?;
    }
    Ok(())
}

fn select_fail(e: skill_select::Error) -> Fail {
    match e {
        skill_select::Error::Refused(why) => Fail::usage(why),
        skill_select::Error::Failed(why) => Fail::failed(why),
    }
}

fn warn_all(notes: &[String]) {
    for note in notes {
        eprintln!("aisbx: warning: {note}");
    }
}

/// `NAME SPEC…` or `--global SPEC…`: the sandbox (`None` for the global list) and at least one
/// spec, each spelled right.
fn sandbox_and_specs(raw: &[String], what: &str) -> Result<(Option<String>, Vec<String>), Fail> {
    let args = Args::parse(raw, &["global"], &[])?;
    if args.has("global") {
        if args.positional.is_empty() {
            return Err(Fail::usage(format!(
                "which skills to {what} for every sandbox? Pass REPO or REPO#SKILL"
            )));
        }
        parse_specs(&args.positional)?;
        return Ok((None, args.positional.clone()));
    }
    match args.positional.as_slice() {
        [] => Err(Fail::usage("which sandbox? Pass its name, or --global")),
        [_] => Err(Fail::usage(format!(
            "which skills to {what}? Pass REPO or REPO#SKILL"
        ))),
        [name, specs @ ..] => {
            parse_specs(specs)?;
            Ok((Some(name.clone()), specs.to_vec()))
        }
    }
}

/// The sandbox, as `sbx ls` reports it (exit 125 when it does not).
fn known_sandbox(name: &str) -> Result<(), Fail> {
    match find(name)? {
        Some(_) => Ok(()),
        None => Err(Fail::sandbox(format!("no sandbox named {name}"))),
    }
}

fn skill_add(raw: &[String]) -> Outcome {
    let (name, specs) = sandbox_and_specs(raw, "add")?;
    let state_dir = state::state_dir();
    let Some(name) = name else {
        let notes = skill_select::add_global(&state_dir, &specs).map_err(select_fail)?;
        warn_all(&notes);
        eprintln!(
            "selected for every sandbox; each gets them at its next start (or `aisbx skill sync \
             NAME`)"
        );
        return Ok(0);
    };
    known_sandbox(&name)?;
    let notes = skill_select::add(&state_dir, &name, &specs).map_err(select_fail)?;
    warn_all(&notes);
    eprintln!("selected for {name}; `aisbx skill sync {name}` or its next start installs them");
    if matches!(auto_update_of(&state_dir), Ok(false)) {
        eprintln!(
            "auto-update is off: new selections still install at the next start; skills already \
             installed stay as they are until `aisbx skill sync {name}`"
        );
    }
    Ok(0)
}

fn skill_rm(raw: &[String]) -> Outcome {
    let (name, specs) = sandbox_and_specs(raw, "remove")?;
    let Some(name) = name else {
        skill_select::remove_global(&state::state_dir(), &specs).map_err(select_fail)?;
        eprintln!(
            "dropped from the global selection; each sandbox loses them at its next start, \
             unless its own selection keeps them"
        );
        return Ok(0);
    };
    skill_select::remove(&state::state_dir(), &name, &specs).map_err(select_fail)?;
    eprintln!("dropped from {name}'s selection; `aisbx skill sync {name}` removes them from it");
    Ok(0)
}

fn skill_ls(raw: &[String]) -> Outcome {
    let args = Args::parse(raw, &["json"], &[])?;
    let only = match args.positional.as_slice() {
        [] => None,
        [name] => Some(name.as_str()),
        _ => return Err(Fail::usage("skill ls takes at most one sandbox name")),
    };
    let doc = skill_select::list_json(&state::state_dir(), only)
        .map_err(|e| Fail::failed(format!("{e:#}")))?;
    if args.has("json") {
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(0);
    }
    print!("{}", skill_ls_text(&doc));
    let globals = doc["global"].as_array().is_some_and(|g| !g.is_empty());
    let sandboxes = doc["sandboxes"].as_object().is_some_and(|s| !s.is_empty());
    if !globals && !sandboxes {
        eprintln!("no skills selected; add some with `aisbx skill add NAME|--global REPO[#SKILL]`");
    }
    Ok(0)
}

/// `skill ls` without `--json`: one line per entry, `global` for the global list's, and a
/// sandbox's entries tagged `(global)` or `(global + own)` where a global pick reaches them.
fn skill_ls_text(doc: &serde_json::Value) -> String {
    let line = |who: &str, e: &serde_json::Value| -> String {
        let commit = e["commit"]
            .as_str()
            .map_or("-", skill_repos::short)
            .to_string();
        let wanted = match &e["skills"] {
            serde_json::Value::String(all) => all.clone(),
            names => names
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(","),
        };
        let resolves: Vec<&str> = e["resolves_to"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str())
            .collect();
        let mut line = format!(
            "{who}  {}  {commit}  {wanted}  → {}",
            e["repo"].as_str().unwrap_or_default(),
            if resolves.is_empty() {
                "nothing".to_string()
            } else {
                resolves.join(", ")
            }
        );
        match e["origin"].as_str() {
            Some("global") => line.push_str("  (global)"),
            Some("both") => line.push_str("  (global + own)"),
            _ => {}
        }
        if let Some(problem) = e["problem"].as_str() {
            line.push_str(&format!("  ({problem})"));
        }
        line.push('\n');
        line
    };
    let mut out = String::new();
    for e in doc["global"].as_array().into_iter().flatten() {
        out.push_str(&line("global", e));
    }
    for (sandbox, entries) in doc["sandboxes"].as_object().into_iter().flatten() {
        for e in entries.as_array().into_iter().flatten() {
            out.push_str(&line(sandbox.as_str(), e));
        }
    }
    out
}

/// `skill sync [--start] NAME`: without `--start` the owner's full sync, whatever the switch;
/// with it the pre-start sync, which holds installed skills while auto-update is off.
fn skill_sync(raw: &[String]) -> Outcome {
    let (name, start) = sync_args(raw)?;
    known_sandbox(&name)?;
    let state_dir = state::state_dir();
    let mode = if start {
        skill_select::SyncMode::Start {
            auto_update: auto_update_of(&state_dir)?,
        }
    } else {
        skill_select::SyncMode::Full
    };
    match skill_select::sync(&state_dir, &name, mode, &mut std::io::stdout()) {
        Ok(true) => Ok(0),
        Ok(false) => Ok(1),
        Err(e) => Err(Fail::failed(format!("{e:#}"))),
    }
}

fn sync_args(raw: &[String]) -> Result<(String, bool), Fail> {
    let args = Args::parse(raw, &["start"], &[])?;
    Ok((args.name()?, args.has("start")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn a_create_step_sees_the_refusal_for_an_older_sbx_storage_on_stderr() {
        let sh = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            create_step(cmd).unwrap()
        };
        let (status, refused) = sh(&format!(
            "echo building; echo 'error: sandbox \"b\" has Kit storage at \"/v\" {} whose \
             ownership cannot be verified' >&2; exit 1",
            sbx::LEGACY_STORAGE
        ));
        assert!(!status.success() && refused);
        let (status, refused) = sh("echo 'error: something else' >&2; exit 1");
        assert!(!status.success() && !refused);
        let (status, refused) = sh(&format!("echo '{}'", sbx::LEGACY_STORAGE));
        assert!(status.success() && !refused, "stdout is not read");
    }

    #[test]
    #[cfg(unix)]
    fn up_creates_again_from_the_relocated_kits_only_when_sbx_refuses_an_older_storage() {
        use std::os::unix::process::ExitStatusExt;
        let kits = Catalog::load().unwrap().kits_dir;
        let dirs = vec![kits.join("claude-anthropic"), kits.join("rtk")];
        let argv = |dirs: &[PathBuf]| -> Vec<String> {
            dirs.iter().map(|d| d.display().to_string()).collect()
        };
        let exit = |code: i32| ExitStatus::from_raw(code << 8);
        let mut runs: Vec<Vec<String>> = Vec::new();
        let status = create_trying_relocated(&dirs, argv, |a| {
            runs.push(a.to_vec());
            Ok((exit(runs.len() as i32 % 2), true))
        })
        .unwrap();
        assert!(status.success(), "the second try's result");
        let moved = crate::relocate::kits_dir().join("claude-anthropic");
        assert_eq!(
            runs,
            [argv(&dirs), argv(&[moved.clone(), kits.join("rtk")])]
        );
        assert!(crate::kits::descriptor_path(&moved).is_file());

        for (code, refused, dirs) in [
            (0, true, dirs.clone()),
            (1, false, dirs.clone()),
            (1, true, vec![kits.join("rtk")]),
        ] {
            let mut runs = 0;
            let status = create_trying_relocated(&dirs, argv, |_| {
                runs += 1;
                Ok((exit(code), refused))
            })
            .unwrap();
            assert_eq!((runs, status.code()), (1, Some(code)), "{refused} {dirs:?}");
        }
    }

    #[test]
    fn up_read_only_host_is_repeatable_checked_and_listed() {
        let parse = |raw: &[&str]| {
            let args = Args::parse(&strings(raw), &[], &["read-only-host"]).unwrap();
            read_only_hosts(&args)
        };
        assert_eq!(
            parse(&[
                "--read-only-host",
                "registry.npmjs.org",
                "--read-only-host=Download.Docker.com",
                "--read-only-host",
                "registry.npmjs.org",
            ])
            .unwrap(),
            strings(&["registry.npmjs.org", "download.docker.com"])
        );
        assert!(parse(&[]).unwrap().is_empty());
        for bad in [
            "*.npmjs.org",
            "registry.npmjs.org:443",
            "a.org/x",
            "https://a.org",
        ] {
            let fail = parse(&["--read-only-host", bad]).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{bad}");
            assert!(
                fail.message.contains("--read-only-host"),
                "{}",
                fail.message
            );
        }
        assert!(HELP
            .contains("\n        --read-only-host HOST  allow HOST, deny POST/PUT/PATCH/DELETE"));
    }

    #[test]
    fn up_read_only_adds_the_allow_and_deny_and_stops_with_125_on_a_failure() {
        let hosts = strings(&["registry.npmjs.org"]);
        let argvs = sbx::read_only_argvs(&[], "s", &hosts);
        let run = |fail_at: Option<usize>| {
            let mut ran: Vec<Vec<String>> = Vec::new();
            let result = add_read_only_rules(&argvs, |argv| {
                ran.push(argv.to_vec());
                match Some(ran.len() - 1) == fail_at {
                    true => Err("exit status: 1".into()),
                    false => Ok(()),
                }
            });
            (ran, result)
        };
        let (ran, result) = run(None);
        assert!(result.is_ok());
        assert_eq!(
            ran,
            vec![
                sbx::host_allow_argv("s", "registry.npmjs.org"),
                sbx::write_deny_argv("s", "registry.npmjs.org"),
            ]
        );
        let (ran, result) = run(Some(1));
        assert_eq!(ran.len(), 2);
        let fail = result.unwrap_err();
        assert_eq!(fail.code, EXIT_SANDBOX);
        assert!(
            fail.message
                .starts_with("read-only host registry.npmjs.org: "),
            "{}",
            fail.message
        );
        assert!(fail
            .message
            .contains("--method POST,PUT,PATCH,DELETE --path /**"));
        assert!(!fail.message.contains("  "), "{}", fail.message);
        let fail = run(Some(0)).1.unwrap_err();
        assert!(
            fail.message
                .starts_with("read-only host registry.npmjs.org: "),
            "the allow's failure names the host without its port: {}",
            fail.message
        );
    }

    #[test]
    fn up_refuses_a_read_only_host_that_a_create_time_deny_closes() {
        let ro = strings(&["chatgpt.com", "api.example.org"]);
        let accounts = deny_sets::merge(
            &[],
            &deny_sets::resolve(&[], &[], "claude-anthropic", &[]).unwrap(),
        );
        let why = read_only_denied(&ro, &accounts).unwrap();
        assert!(
            why.starts_with("--read-only-host chatgpt.com: the sandbox denies it (chatgpt.com"),
            "{why}"
        );
        assert!(!why.contains("  "), "{why}");
        let why = read_only_denied(&ro, &strings(&["**.example.org"])).unwrap();
        assert!(why.contains("api.example.org"), "{why}");
        assert_eq!(read_only_denied(&ro, &strings(&["example.com"])), None);
        assert_eq!(read_only_denied(&[], &accounts), None);
        for catch_all in ["**", "*", "*:443", "**:443", "**.org"] {
            let why = read_only_denied(&ro, &strings(&[catch_all]));
            assert!(why.is_some(), "{catch_all}");
        }
        for elsewhere in ["**:80", "10.0.0.0/8"] {
            assert_eq!(
                read_only_denied(&ro, &strings(&[elsewhere])),
                None,
                "{elsewhere}"
            );
        }
    }

    #[test]
    fn up_folder_switch_flags_are_checked_before_anything_is_created() {
        let home = Path::new("/home/me");
        let parse = |raw: &[&str]| {
            let args = Args::parse(&strings(raw), UP_SWITCHES, UP_VALUES).unwrap();
            folder_switch_flags(&args, Some(home))
        };
        assert_eq!(
            parse(&[
                "--folder-on",
                "~/kb",
                "--folder-off=/srv/docs",
                "--folder-on",
                "/home/me/kb",
            ])
            .unwrap(),
            [
                (PathBuf::from("/home/me/kb"), true),
                (PathBuf::from("/srv/docs"), false)
            ]
        );
        assert_eq!(parse(&[]).unwrap(), []);
        for bad in [
            &["--folder-on", "/srv/kb", "--folder-off", "/srv/kb"][..],
            &["--folder-on", "/srv/kb", "--no-host-folders"],
            &["--folder-off", "relative"],
        ] {
            let fail = parse(bad).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{bad:?}");
            assert!(!fail.message.contains("  "), "{}", fail.message);
        }
        assert!(HELP.contains("\n        --folder-on DIR        mount a folder of `aisbx folders`"));
        assert!(HELP.contains("\n        --folder-off DIR       leave a folder of `aisbx folders`"));
    }

    #[test]
    fn up_folder_switches_mount_listed_folders_for_the_new_sandbox_only() {
        let state = scratch_state("up-folder-switches");
        let (on, off) = (state.join("on"), state.join("off"));
        for (dir, enabled) in [(&on, true), (&off, false)] {
            std::fs::create_dir_all(dir).unwrap();
            let entry = folders::Entry {
                path: dir.clone(),
                access: folders::Access::Read,
                purpose: String::new(),
                enabled,
                source: folders::Source::Local,
            };
            folders::put(&state, entry).unwrap();
        }
        let real = |p: &PathBuf| std::fs::canonicalize(p).map(sbx::plain_path).unwrap();
        let switches = [(off.clone(), true), (on.clone(), false)];
        let (plan, own) = host_folders(&state, Path::new(""), &switches, &[]).unwrap();
        let planned: Vec<PathBuf> = plan.folders.into_iter().map(|f| f.path).collect();
        assert_eq!(planned, [real(&off)]);
        assert_eq!(own.on, [off.clone()].into());
        assert_eq!(own.off, [on.clone()].into());
        let config = folders::load(&folders::config_path(&state)).unwrap();
        assert!(
            config.sandboxes.is_empty(),
            "nothing is written before the create"
        );
        let (plan, own) = host_folders(&state, Path::new(""), &[(on.clone(), true)], &[]).unwrap();
        assert_eq!(plan.folders.len(), 1);
        assert_eq!(
            own.on,
            [on.clone()].into(),
            "a flag equal to the switch for all is kept for the rebuilds"
        );
        let config = folders::Config {
            folders: vec![folders::Entry {
                path: on.clone(),
                access: folders::Access::Read,
                purpose: String::new(),
                enabled: false,
                source: folders::Source::Local,
            }],
            ..Default::default()
        };
        assert_eq!(
            config.mounted(&own).len(),
            1,
            "it still mounts after `aisbx folders off`"
        );
        let fail =
            host_folders(&state, Path::new(""), &[(state.join("none"), true)], &[]).unwrap_err();
        assert_eq!(fail.code, EXIT_USAGE);
        assert!(
            fail.message.contains("aisbx folders add"),
            "{}",
            fail.message
        );
        assert!(fail.message.contains("--mount"), "{}", fail.message);
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn up_records_the_rebuild_facts_also_when_a_rule_after_the_create_fails() {
        let mut recorded = false;
        let fail = after_create(
            || Err(Fail::sandbox("could not add the rule")),
            || recorded = true,
        )
        .unwrap_err();
        assert_eq!(fail.code, EXIT_SANDBOX);
        assert!(recorded, "a failed rule skipped the record");

        let mut recorded = false;
        assert!(after_create(|| Ok(()), || recorded = true).is_ok());
        assert!(recorded);
    }

    #[test]
    fn up_adds_the_chatgpt_denies_after_a_codex_create_and_nothing_for_other_backends() {
        let run = |backend: &str, fail_at: Option<usize>| {
            let mut ran: Vec<Vec<String>> = Vec::new();
            let result = add_backend_denies(
                &sbx::backend_deny_argvs(backend, &format!("{backend}-proj")),
                |argv| {
                    ran.push(argv.to_vec());
                    match Some(ran.len() - 1) == fail_at {
                        true => Err("exit status: 1".into()),
                        false => Ok(()),
                    }
                },
            );
            (ran, result)
        };
        let (ran, result) = run("codex-openai", None);
        assert!(result.is_ok());
        assert_eq!(
            ran,
            sbx::backend_deny_argvs("codex-openai", "codex-openai-proj")
        );
        assert_eq!(ran.len(), 5);
        assert!(ran.iter().all(|a| a[..6]
            == [
                "sbx",
                "policy",
                "deny",
                "network",
                "--sandbox",
                "codex-openai-proj"
            ]
            && a[6] == "chatgpt.com"));

        let (ran, result) = run("claude-anthropic", None);
        assert!(ran.is_empty() && result.is_ok());

        let (ran, result) = run("codex-openai", Some(1));
        assert_eq!(ran.len(), 2, "stops at the failed rule");
        let fail = result.unwrap_err();
        assert_eq!(fail.code, EXIT_SANDBOX);
        assert!(
            fail.message.contains(
                "sbx policy deny network --sandbox codex-openai-proj chatgpt.com \
                 --method POST --path /backend-api/conversation"
            ),
            "{}",
            fail.message
        );
    }

    fn ls_entry(name: &str, workspaces: &[&str]) -> sbx::LsEntry {
        sbx::LsEntry {
            name: name.into(),
            agent: "claude".into(),
            status: "running".into(),
            workspaces: workspaces.iter().map(|w| (*w).to_string()).collect(),
            ..Default::default()
        }
    }

    fn ls_registry() -> state::Registry {
        let mut registry = state::Registry::empty();
        registry.set_display_name("a", Some("nightly".into()));
        registry.set_display_name("c", Some("two\tparts\nand\rmore".into()));
        registry
    }

    #[test]
    fn ls_prints_one_tab_separated_line_per_sandbox() {
        let entries = [
            ls_entry("a", &["/w/a", "/w/extra:ro"]),
            ls_entry("b", &[]),
            ls_entry("c", &["/w/c"]),
        ];
        let out = render_ls(&entries, &ls_registry(), false);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "a\trunning\tclaude\t/w/a\tnightly");
        assert_eq!(lines[1], "b\trunning\tclaude\t\t");
        assert_eq!(lines[2], "c\trunning\tclaude\t/w/c\ttwo parts and more");
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn ls_json_is_an_array_of_the_five_fields() {
        let entries = [ls_entry("a", &["/w/a", "/w/x:ro"]), ls_entry("b", &[])];
        let out = render_ls(&entries, &ls_registry(), true);
        let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
        let rows = doc.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            let object = row.as_object().unwrap();
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort();
            assert_eq!(keys, ["agent", "label", "name", "status", "workspaces"]);
        }
        assert_eq!(rows[0]["label"], "nightly");
        assert_eq!(
            rows[0]["workspaces"],
            serde_json::json!(["/w/a", "/w/x:ro"])
        );
        assert!(rows[1]["label"].is_null());
        assert_eq!(rows[1]["workspaces"], serde_json::json!([]));
    }

    #[test]
    fn kits_lists_every_kit_with_its_source_and_the_skipped_user_kits() {
        assert!(is_subcommand("kits"));
        assert!(!runs_sandboxes("kits"));
        assert!(HELP.contains("aisbx kits [--json]"));
        assert_eq!(kits_cmd(&strings(&["x"])).unwrap_err().code, EXIT_USAGE);
        let mut catalog = Catalog::load().unwrap();
        catalog.user_dirs = vec![PathBuf::from("/nowhere/kits")];
        catalog.user_problems = vec!["/nowhere/kits/x: no descriptor x.yaml".into()];

        let text = render_kits(&catalog, false);
        let rust = catalog.kits_dir.join("rust");
        assert!(
            text.contains(&format!("rust\taddon\taisbx\t{}", rust.display())),
            "{text}"
        );
        assert!(text.contains("\tbackend\taisbx\t"), "{text}");
        assert!(
            text.contains("# user kits: /nowhere/kits (missing)"),
            "{text}"
        );
        assert!(
            text.contains("# skipped: /nowhere/kits/x: no descriptor x.yaml"),
            "{text}"
        );

        let doc: serde_json::Value = serde_json::from_str(&render_kits(&catalog, true)).unwrap();
        let rows = doc["kits"].as_array().unwrap();
        let rust_row = rows.iter().find(|r| r["name"] == "rust").unwrap();
        assert_eq!(rust_row["source"], "aisbx");
        assert_eq!(rust_row["kind"], "addon");
        assert_eq!(doc["user_dirs"], serde_json::json!(["/nowhere/kits"]));
        assert_eq!(doc["skipped"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn ls_of_nothing_prints_nothing_or_an_empty_array() {
        let registry = state::Registry::empty();
        assert_eq!(render_ls(&[], &registry, false), "");
        let json = render_ls(&[], &registry, true);
        let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(doc, serde_json::json!([]));
    }

    #[test]
    fn ls_takes_only_json() {
        assert!(is_subcommand("ls"));
        assert!(runs_sandboxes("ls"));
        assert!(HELP.contains("aisbx ls [--json]"));
        for raw in [
            &["x"][..],
            &["--bogus"],
            &["--json=1"],
            &["--", "NAME"],
            &["--json", "--", "NAME"],
        ] {
            assert_eq!(ls(&strings(raw)).unwrap_err().code, EXIT_USAGE, "{raw:?}");
        }
    }

    #[test]
    fn ls_accepts_the_json_switch() {
        let args = Args::parse(&strings(&["--json"]), &["json"], &[]).unwrap();
        assert!(args.has("json"));
        assert!(args.positional.is_empty() && args.trailing.is_empty());
        let args = Args::parse(&[], &["json"], &[]).unwrap();
        assert!(!args.has("json"));
    }

    #[test]
    fn ls_errors_fit_on_one_line() {
        assert_eq!(
            one_line("sbx ls failed: boom\r\n  second line\n\nthird"),
            "sbx ls failed: boom second line third"
        );
        assert_eq!(one_line("plain"), "plain");
    }

    #[test]
    fn telemetry_is_turned_off_before_the_commands_that_drive_sandboxes() {
        for cmd in ["up", "run", "ls", "status", "stop", "rm"] {
            assert!(runs_sandboxes(cmd), "{cmd}");
        }
        for cmd in [
            "litellm",
            "folders",
            "skills",
            "skill-repo",
            "skill",
            "nope",
        ] {
            assert!(!runs_sandboxes(cmd), "{cmd}");
        }
    }

    #[test]
    fn every_headless_sbx_call_never_asks_and_leaves_the_ssh_agent_out() {
        let agent = vec!["claude".to_string(), "--no-input".to_string()];
        let launch = sbx::headless_exec_argv("box", None, "/tmp/r", &agent);
        let cmd = sbx_command(&launch, false);
        let args: Vec<String> = (cmd.get_args())
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(cmd.get_program(), std::ffi::OsStr::new("sbx"));
        assert_eq!(args[0], sbx::NO_INPUT);
        assert_eq!(args[1..], launch[1..], "the agent's own argv is untouched");
        let sock = std::ffi::OsStr::new("SSH_AUTH_SOCK");
        assert!(cmd.get_envs().any(|(k, v)| k == sock && v.is_none()));
        let shared = sbx_command(&launch, true);
        assert!(!shared.get_envs().any(|(k, _)| k == sock));
        assert_eq!(
            shared.get_args().next(),
            Some(std::ffi::OsStr::new("--no-input"))
        );
    }

    #[test]
    fn adding_a_kit_to_a_reused_sandbox_never_asks() {
        let catalog = Catalog::load().unwrap();
        let jdk = catalog.addon("jdk25").unwrap();
        let cmd = sbx_command(&sbx::kit_add_argv("box", &jdk.kit.dir), false);
        let args: Vec<String> = (cmd.get_args())
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(cmd.get_program(), std::ffi::OsStr::new("sbx"));
        let dir = catalog.kits_dir.join("jdk25").display().to_string();
        assert_eq!(args, ["--no-input", "kit", "add", "box", dir.as_str()]);
        let sock = std::ffi::OsStr::new("SSH_AUTH_SOCK");
        assert!(cmd.get_envs().any(|(k, v)| k == sock && v.is_none()));
    }

    #[test]
    fn a_headless_model_fetch_never_asks() {
        let conn = crate::testkit::acme();
        let steps = fetch_steps(&conn, Path::new("/kits/aisbx-models"), false);
        assert_eq!(steps.len(), 2, "create, then fetch");
        for step in &steps {
            assert_eq!(&step.argv[..2], ["sbx", "--no-input"], "{:?}", step.argv);
        }
        assert!(
            steps[1].stdin.is_some(),
            "the script still goes in on stdin"
        );
    }

    #[test]
    fn folders_add_ls_and_rm_edit_the_host_list() {
        let state =
            std::env::temp_dir().join(format!("aisbx-tests-folders-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let run = |args: &[&str]| {
            let mut out = Vec::new();
            let code = folders_cmd(&state, &strings(args), &mut out).map_err(|f| f.code);
            (code, String::from_utf8(out).unwrap())
        };
        assert_eq!(
            run(&[
                "add",
                "/srv/kb",
                "--write",
                "--purpose",
                "the knowledge base"
            ])
            .0,
            Ok(0)
        );
        assert_eq!(run(&["add", "/srv/docs"]).0, Ok(0));
        let (code, text) = run(&["ls"]);
        assert_eq!(code, Ok(0));
        assert_eq!(
            text,
            "write\t/srv/kb\toff  the knowledge base\nread\t/srv/docs\toff\n"
        );
        let (_, json) = run(&["ls", "--json"]);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["access"], "write");
        assert_eq!(parsed[0]["enabled"], false);
        assert_eq!(run(&["on", "/srv/kb"]).0, Ok(0));
        let (_, json) = run(&["ls", "--json"]);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["enabled"], true);
        assert_eq!(parsed[1]["enabled"], false);
        assert_eq!(run(&["add", "/srv/kb", "--purpose", "kept on"]).0, Ok(0));
        assert!(run(&["ls"]).1.starts_with("read\t/srv/kb\ton  kept on\n"));
        assert_eq!(run(&["off", "/srv/kb"]).0, Ok(0));
        assert!(run(&["ls"]).1.starts_with("read\t/srv/kb\toff  kept on\n"));
        assert_eq!(run(&["on", "relative"]).0, Err(EXIT_USAGE));
        assert_eq!(run(&["off"]).0, Err(EXIT_USAGE));
        assert_eq!(run(&["on", "/srv/none"]).0, Err(1));
        assert_eq!(run(&["add", "relative"]).0, Err(EXIT_USAGE));
        assert_eq!(run(&["add"]).0, Err(EXIT_USAGE));
        assert_eq!(run(&["rm", "/srv/kb"]).0, Ok(0));
        assert_eq!(run(&["rm", "/srv/kb"]).0, Err(1));
        assert_eq!(run(&["ls"]).1, "read\t/srv/docs\toff\n");
        assert_eq!(run(&["nope"]).0, Err(EXIT_USAGE));
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn folders_add_again_keeps_a_git_entrys_source() {
        let state = std::env::temp_dir().join(format!(
            "aisbx-tests-folders-git-cmd-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&state);
        let source = folders::Source::git("https://example.com/lib.git", Some("docs".into()));
        let entry = folders::Entry {
            path: "/srv/lib".into(),
            access: folders::Access::Read,
            purpose: String::new(),
            enabled: true,
            source: source.clone(),
        };
        folders::put(&state, entry).unwrap();
        let mut out = Vec::new();
        let args = strings(&["add", "/srv/lib", "--write", "--purpose", "the lib"]);
        assert_eq!(
            folders_cmd(&state, &args, &mut out).map_err(|f| f.code),
            Ok(0)
        );
        let config = folders::load(&folders::config_path(&state)).unwrap();
        assert_eq!(config.folders[0].source, source);
        assert_eq!(config.folders[0].access, folders::Access::Write);
        std::fs::remove_dir_all(&state).unwrap();
    }

    fn companion_project(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = crate::testkit::scratch(name);
        for d in ["proj-dev", "proj", "kb", "state"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let root = sbx::plain_path(std::fs::canonicalize(&root).unwrap());
        let ws = root.join("proj-dev");
        std::fs::write(
            ws.join(folders::COMPANION_FILE),
            r#"{"public": "../proj", "related": [{"path": "../kb"}]}"#,
        )
        .unwrap();
        (root.clone(), ws, root.join("state"))
    }

    fn up_picks(raw: &[&str]) -> Result<CompanionPicks, Fail> {
        companion_flags(&Args::parse(&strings(raw), UP_SWITCHES, UP_VALUES)?)
    }

    #[test]
    fn up_refuses_an_undecided_companion_folder_and_names_the_command() {
        let (root, ws, state) = companion_project("headless-companion-gate");
        let none = CompanionPicks::default();
        let fail = up_folders(&state, &ws, &[], &none, &[]).unwrap_err();
        assert_eq!(fail.code, EXIT_USAGE);
        let lines: Vec<&str> = fail.message.lines().collect();
        assert_eq!(lines.len(), 3, "{}", fail.message);
        for (line, dir) in lines.iter().zip(["proj", "kb"]) {
            let line = line.strip_prefix("aisbx: ").unwrap_or(line);
            let at = root.join(dir).display().to_string();
            assert!(
                line.starts_with(&format!("error: {at}: not decided; run: ")),
                "{line}"
            );
            assert!(
                line.ends_with(&format!(
                    "aisbx folders companion approve|decline --workspace {} {at}",
                    ws.display()
                )),
                "{line}"
            );
        }
        assert!(lines[2].starts_with("aisbx: error: or decide them in this call"));
        assert!(
            !crate::companion_approvals::path(&state).exists(),
            "nothing recorded"
        );

        let picks = up_picks(&["--companion-approve-all"]).unwrap();
        let (plan, _) = up_folders(&state, &ws, &[], &picks, &[]).unwrap();
        assert_eq!(plan.folders.len(), 2);
        let (again, _) = up_folders(&state, &ws, &[], &none, &[]).unwrap();
        assert_eq!(again.folders.len(), 2, "remembered");
        let kb = root.join("kb").display().to_string();
        let picks = up_picks(&["--companion-decline", &kb]).unwrap();
        let (plan, _) = up_folders(&state, &ws, &[], &picks, &[]).unwrap();
        assert_eq!(plan.sbx_specs(), [root.join("proj").display().to_string()]);
        let other = root.join("state").display().to_string();
        let picks = up_picks(&["--companion-approve", &other]).unwrap();
        let fail = up_folders(&state, &ws, &[], &picks, &[]).unwrap_err();
        assert!(fail.message.contains("not a folder of"), "{}", fail.message);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn up_companion_flags_are_checked_and_no_host_folders_needs_no_decision() {
        assert!(up_picks(&["--companion-approve-all", "--companion-decline-all"]).is_err());
        let fail = up_picks(&["--no-host-folders", "--companion-approve", "/x"]).unwrap_err();
        assert_eq!(fail.code, EXIT_USAGE);
        assert_eq!(
            up_picks(&["--no-host-folders"]).unwrap(),
            CompanionPicks::default()
        );
        let picks = up_picks(&["--companion-decline-all", "--companion-approve", "/a"]).unwrap();
        assert_eq!(picks.all, Some(Decision::Declined));
        assert_eq!(picks.named, [("/a".to_string(), Decision::Approved)]);
        let (root, ws, state) = companion_project("headless-companion-broken");
        std::fs::write(ws.join(folders::COMPANION_FILE), "{").unwrap();
        let (plan, _) = up_folders(&state, &ws, &[], &CompanionPicks::default(), &[]).unwrap();
        assert!(plan.folders.is_empty() && plan.notes[0].contains("does not parse"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn up_counts_a_folder_an_old_sandbox_mounts_as_approved() {
        let (root, ws, state) = companion_project("headless-companion-old");
        let old = sbx::LsEntry {
            name: "claude-anthropic-proj-dev".into(),
            workspaces: vec![
                ws.display().to_string(),
                root.join("proj").display().to_string(),
                format!("{}:ro", root.join("kb").display()),
            ],
            ..Default::default()
        };
        let mounted = workspace_mounts(&[old], &ws);
        let none = CompanionPicks::default();
        let (plan, _) = up_folders(&state, &ws, &[], &none, &mounted).unwrap();
        assert_eq!(plan.folders.len(), 2);
        assert!(up_folders(&state, &ws, &[], &none, &[]).is_ok(), "recorded");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folders_companion_lists_approves_and_declines() {
        let (root, ws, state) = companion_project("headless-companion-cmd");
        let ws_arg = ws.display().to_string();
        let run = |args: &[&str]| {
            let mut out = Vec::new();
            let mut raw = vec!["companion"];
            raw.extend_from_slice(args);
            raw.extend_from_slice(&["--workspace", &ws_arg]);
            let code = folders_cmd(&state, &strings(&raw), &mut out);
            (code.map_err(|f| f.code), String::from_utf8(out).unwrap())
        };
        let (proj, kb) = (root.join("proj"), root.join("kb"));
        let (code, text) = run(&["ls"]);
        assert_eq!(code, Ok(0));
        assert_eq!(
            text,
            format!(
                "undecided\twrite\t{}\nundecided\tread\t{}\n",
                proj.display(),
                kb.display()
            )
        );
        assert_eq!(run(&["approve", "--all"]), (Ok(0), String::new()));
        assert_eq!(run(&["decline", &kb.display().to_string()]).0, Ok(0));
        let (_, json) = run(&["ls", "--json"]);
        let rows: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(rows[0]["decision"], "approved");
        assert_eq!(rows[0]["public"], true);
        assert_eq!(rows[1]["decision"], "declined");
        assert_eq!(rows[1]["access"], "read");
        assert_eq!(rows[1]["entry"], "../kb");
        assert_eq!(run(&["approve"]).0, Err(EXIT_USAGE));
        assert_eq!(run(&["ls", "--all"]).0, Err(EXIT_USAGE));
        assert_eq!(run(&["approve", "/nowhere"]).0, Err(EXIT_USAGE));
        assert_eq!(run(&["maybe"]).0, Err(EXIT_USAGE));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folders_add_takes_a_sync_interval_only_with_git_and_in_range() {
        let repo = crate::testkit::git_repo("headless-folders-sync-every-repo");
        let url = format!("file://{}", repo.display());
        let state = scratch_state("folders-sync-every");
        let lib = state.join("lib");
        let lib_arg = lib.display().to_string();
        let run = |args: &[&str]| {
            let mut out = Vec::new();
            folders_cmd(&state, &strings(args), &mut out).map_err(|f| f.code)
        };
        for every in ["0", "1441", "x", ""] {
            let args = ["add", &lib_arg, "--git", &url, "--sync-every", every];
            assert_eq!(run(&args), Err(EXIT_USAGE), "{every:?}");
        }
        assert_eq!(
            run(&["add", &lib_arg, "--sync-every", "30"]),
            Err(EXIT_USAGE),
            "--sync-every needs --git"
        );
        assert!(!lib.exists(), "nothing is cloned");
        assert!(!folders::config_path(&state).exists(), "nothing is written");
        let args = ["add", &lib_arg, "--git", &url, "--sync-every", "30"];
        assert_eq!(run(&args), Ok(0));
        let config = folders::load(&folders::config_path(&state)).unwrap();
        assert_eq!(config.folders[0].source.sync_minutes(), Some(30));
        let mut out = Vec::new();
        folders_cmd(&state, &strings(&["ls", "--json"]), &mut out).unwrap();
        let listed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(listed[0]["source"]["sync_minutes"], 30);
        assert!(HELP.contains("--git REPO") && HELP.contains("--subpath SUB"));
        assert!(HELP.contains("--sync-every"));
    }

    #[test]
    fn folders_add_clones_a_git_repo() {
        let repo = crate::testkit::git_repo("headless-folders-git-repo");
        let url = format!("file://{}", repo.display());
        let state = scratch_state("folders-git-on");
        let lib = state.join("lib");
        let whole = state.join("whole");
        let run = |args: &[&str]| {
            let mut out = Vec::new();
            folders_cmd(&state, &strings(args), &mut out).map_err(|f| f.code)
        };
        let lib_arg = lib.display().to_string();
        let whole_arg = whole.display().to_string();
        assert_eq!(
            run(&[
                "add",
                &lib_arg,
                "--git",
                &url,
                "--subpath",
                "docs",
                "--write"
            ]),
            Ok(0)
        );
        assert_eq!(run(&["add", &whole_arg, "--git", &url]), Ok(0));
        assert!(lib.join("docs/readme.md").is_file());
        let text = std::fs::read_to_string(folders::config_path(&state)).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        let first = &parsed["folders"][0];
        assert_eq!(first["source"]["kind"], "git");
        assert_eq!(first["source"]["repo"], url.as_str());
        assert_eq!(first["source"]["subpath"], "docs");
        assert_eq!(first["access"], "write");
        assert_eq!(first["enabled"], false);
        assert_eq!(parsed["folders"][1]["source"]["kind"], "git");
        assert!(parsed["folders"][1]["source"].get("subpath").is_none());
        assert_eq!(parsed["version"], 1);
        assert_eq!(run(&["add", "/srv/plain"]), Ok(0));
        let text = std::fs::read_to_string(folders::config_path(&state)).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(parsed["folders"][2].get("source").is_none());
        assert_eq!(
            run(&["add", "/srv/x", "--subpath", "docs"]),
            Err(EXIT_USAGE)
        );
    }

    #[test]
    fn a_failed_git_folder_add_leaves_the_list_and_the_folders_as_they_were() {
        let repo = crate::testkit::git_repo("headless-folders-git-fail-repo");
        let url = format!("file://{}", repo.display());
        let state = scratch_state("folders-git-fail");
        let mut out = Vec::new();
        let mut run =
            |args: &[&str]| folders_cmd(&state, &strings(args), &mut out).map_err(|f| f.code);
        assert_eq!(run(&["add", "/srv/kb"]), Ok(0));
        let config = folders::config_path(&state);
        let before = std::fs::read(&config).unwrap();
        let gone = state.join("gone");
        let gone_arg = gone.display().to_string();
        let missing = format!("file://{}", state.join("no-repo").display());
        assert_eq!(run(&["add", &gone_arg, "--git", &missing]), Err(1));
        assert_eq!(
            run(&["add", &gone_arg, "--git", &url, "--subpath", "nope"]),
            Err(1)
        );
        assert!(!gone.exists());
        let full = state.join("full");
        std::fs::create_dir(&full).unwrap();
        std::fs::write(full.join("mine.txt"), "mine").unwrap();
        let full_arg = full.display().to_string();
        assert_eq!(run(&["add", &full_arg, "--git", &url]), Err(1));
        assert_eq!(std::fs::read_dir(&full).unwrap().count(), 1);
        assert_eq!(
            run(&["add", &gone_arg, "--git", "git://example.com/a/b"]),
            Err(EXIT_USAGE)
        );
        let user = ["user", "secret"].join(":");
        let with_user = format!("https://{user}@example.com/a/b.git");
        assert_eq!(
            run(&["add", &gone_arg, "--git", &with_user]),
            Err(EXIT_USAGE)
        );
        assert_eq!(
            run(&["add", &gone_arg, "--git", &url, "--subpath", "../up"]),
            Err(EXIT_USAGE)
        );
        assert_eq!(std::fs::read(&config).unwrap(), before);
        let names: Vec<String> = std::fs::read_dir(&state)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.contains("aisbx-tmp")), "{names:?}");
    }

    #[test]
    fn up_mounts_the_folders_on_for_all_and_not_those_an_earlier_sandbox_kept() {
        let state = scratch_state("up-host-folders");
        let (on, off) = (state.join("on"), state.join("off"));
        for (dir, enabled) in [(&on, true), (&off, false)] {
            std::fs::create_dir_all(dir).unwrap();
            let entry = folders::Entry {
                path: dir.clone(),
                access: folders::Access::Read,
                purpose: String::new(),
                enabled,
                source: folders::Source::Local,
            };
            folders::put(&state, entry).unwrap();
        }
        let planned = || -> Vec<PathBuf> {
            let (plan, own) = host_folders(&state, Path::new(""), &[], &[]).unwrap();
            assert!(own.is_empty(), "no flag records no own switch");
            plan.folders.into_iter().map(|f| f.path).collect()
        };
        let real = |p: &PathBuf| std::fs::canonicalize(p).map(sbx::plain_path).unwrap();
        assert_eq!(planned(), [real(&on)]);
        let mut own = folders::Own::default();
        own.set(&on, false, true);
        own.set(&off, true, false);
        folders::set_own(&state, "box", own).unwrap();
        assert_eq!(
            planned(),
            [real(&on)],
            "a leftover of an earlier box is not taken"
        );
        std::fs::remove_dir_all(&state).unwrap();
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn scratch_state(tag: &str) -> PathBuf {
        crate::testkit::scratch(&format!("headless-{tag}"))
    }

    #[test]
    #[allow(deprecated)]
    fn skill_repo_auto_update_prints_and_sets_the_switch() {
        let state = scratch_state("auto-update");
        let read = || skill_repo_auto_update_in(&state, &[]).unwrap();
        let shown = read();
        assert_eq!(shown.stdout, "on\n", "absent means on");
        assert!(shown.stderr.is_empty());

        let set = skill_repo_auto_update_in(&state, &strings(&["off"])).unwrap();
        assert_eq!(set.stdout, "");
        assert_eq!(set.stderr, strings(&["auto-update: off"]));
        assert_eq!(read().stdout, "off\n");
        let set = skill_repo_auto_update_in(&state, &strings(&["on"])).unwrap();
        assert_eq!(set.stderr, strings(&["auto-update: on"]));
        assert_eq!(read().stdout, "on\n");

        let before = std::fs::read_to_string(skill_repos::config_path(&state)).unwrap();
        for raw in [
            strings(&["yes"]),
            strings(&["on", "off"]),
            strings(&["--frob"]),
            strings(&["-x"]),
            strings(&["on", "--", "off"]),
        ] {
            let fail = skill_repo_auto_update_in(&state, &raw).expect_err("refused");
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
            let fail = skill_repo(&[vec!["auto-update".to_string()], raw.clone()].concat())
                .expect_err("refused");
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
        }
        assert_eq!(
            std::fs::read_to_string(skill_repos::config_path(&state)).unwrap(),
            before,
            "a refusal writes nothing"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skill_repo_ls_ends_with_the_switch_on_stderr() {
        let state = scratch_state("ls");
        let empty = skill_repo_ls_in(&state, &[]).unwrap();
        assert_eq!(empty.stdout, "");
        assert_eq!(
            empty.stderr.last().map(String::as_str),
            Some("auto-update: on")
        );

        let id = skill_repos::add(&state, "o/r", None, skill_repos::Method::Auto).unwrap();
        let on = skill_repo_ls_in(&state, &[]).unwrap();
        assert_eq!(
            on.stdout,
            format!("{id}  https://github.com/o/r  default branch  via auto  not cached\n")
        );
        assert_eq!(on.stderr, strings(&["auto-update: on"]));

        skill_repos::set_auto_update(&state, false).unwrap();
        let off = skill_repo_ls_in(&state, &[]).unwrap();
        assert_eq!(off.stdout, on.stdout, "stdout unchanged");
        assert_eq!(off.stderr, strings(&["auto-update: off"]));

        let json = skill_repo_ls_in(&state, &strings(&["--json"])).unwrap();
        assert!(json.stderr.is_empty());
        let doc: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
        assert_eq!(doc["auto_update"], false);
        assert_eq!(doc["repos"][0]["id"], id.as_str());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skill_sync_takes_start() {
        assert_eq!(
            sync_args(&strings(&["--start", "box"])).unwrap(),
            ("box".to_string(), true)
        );
        assert_eq!(
            sync_args(&strings(&["box", "--start"])).unwrap(),
            ("box".to_string(), true)
        );
        assert_eq!(
            sync_args(&strings(&["box"])).unwrap(),
            ("box".to_string(), false)
        );
        for raw in [
            strings(&["--start"]),
            strings(&["--start=yes", "box"]),
            strings(&["--hold", "box"]),
        ] {
            assert_eq!(
                sync_args(&raw).expect_err("refused").code,
                EXIT_USAGE,
                "{raw:?}"
            );
        }
        // What the dashboard and `aisbx run` run before a start.
        let step = skill_source::SkillSource::RepoCache.install_argv("box");
        let (name, start) = sync_args(&step[3..]).unwrap();
        assert_eq!((name.as_str(), start), ("box", true));
    }

    /// Plain git for the fixture, away from the host's own configuration.
    fn fixture_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn fixture_skill(work: &Path, name: &str, body: &str) {
        let dir = work.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), format!("name: {name}\n{body}\n")).unwrap();
    }

    /// Commit everything and push it to the bare repo; hands back the commit.
    fn push_all(work: &Path, message: &str) -> String {
        fixture_git(work, &["add", "-A"]);
        fixture_git(work, &["commit", "-qm", message]);
        fixture_git(work, &["push", "-q", "origin", "HEAD:main"]);
        fixture_git(work, &["rev-parse", "HEAD"])
    }

    /// One `skill-repo fetch` through the test seam: `url` is the remote, `None` a fetch that
    /// fails. Hands back the exit code, stdout and the stderr lines.
    fn fetch_run(state: &Path, raw: &[&str], url: Option<&str>) -> (u8, String, Vec<String>) {
        let mut lines = Vec::new();
        let mut fetch = |repo: &skill_repos::Repo, root: &Path| match url {
            Some(url) => skill_repos::fetch_routes(
                &repo.id().unwrap(),
                &repo.source,
                repo.git_ref.as_deref(),
                vec![(
                    skill_repos::Method::Git,
                    Ok(skill_repos::Route {
                        method: skill_repos::Method::Git,
                        url: url.to_string(),
                    }),
                )],
                root,
                &skill_repos::Env::default(),
            ),
            None => Err(vec!["git: the remote is unreachable".to_string()]),
        };
        let mut say = |line: String| lines.push(line);
        let (code, stdout) =
            skill_repo_fetch_in(state, &strings(raw), &mut fetch, &mut say).unwrap();
        (code, stdout, lines)
    }

    fn names_of(v: &serde_json::Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    #[cfg(unix)]
    fn skill_repo_fetch_reports_the_skill_changes_and_the_sandboxes_they_reach() {
        let git_ok = Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !git_ok {
            eprintln!("skipped: no git on PATH");
            return;
        }
        let base = scratch_state("fetch-report");
        fixture_git(&base, &["init", "-q", "--bare", "up.git"]);
        fixture_git(&base, &["init", "-q", "work"]);
        let work = base.join("work");
        let url = format!("file://{}", base.join("up.git").display());
        let up_path = base.join("up.git").to_string_lossy().into_owned();
        fixture_git(&work, &["remote", "add", "origin", up_path.as_str()]);
        for name in ["keep", "edit", "gone", "linky"] {
            fixture_skill(&work, name, "v1");
        }
        let c1 = push_all(&work, "one");

        let state = base.join("state");
        let id = skill_repos::add(
            &state,
            "https://example.com/team/skills",
            None,
            skill_repos::Method::Git,
        )
        .unwrap();
        let pick = |skills: skill_select::Skills| {
            vec![skill_select::Pick {
                repo: id.clone(),
                skills,
            }]
        };
        let named = |names: &[&str]| skill_select::Skills::Named(strings(names));
        skill_select::replace(&state, "box-all", pick(skill_select::Skills::All)).unwrap();
        skill_select::replace(&state, "box-edit", pick(named(&["edit"]))).unwrap();
        skill_select::replace(&state, "box-keep", pick(named(&["keep"]))).unwrap();

        // Cloned: no cache before, every skill added; without --json, stdout stays empty.
        let (code, stdout, _) = fetch_run(&state, &[], Some(&url));
        assert_eq!((code, stdout.as_str()), (0, ""));
        std::fs::remove_dir_all(skill_repos::cache_root(&state)).unwrap();
        let (code, stdout, lines) = fetch_run(&state, &["--json"], Some(&url));
        assert_eq!(code, 0);
        let doc: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is one document");
        assert_eq!(doc["auto_update"], true);
        let repo = &doc["repos"][0];
        assert_eq!(doc["repos"].as_array().unwrap().len(), 1);
        assert_eq!(repo["id"], id.as_str());
        assert_eq!(repo["status"], "cloned");
        assert_eq!(repo["old_commit"], serde_json::Value::Null);
        assert_eq!(repo["commit"], c1.as_str());
        assert_eq!(
            names_of(&repo["added"]),
            strings(&["edit", "gone", "keep", "linky"])
        );
        assert_eq!(repo["removed"], serde_json::json!([]));
        assert_eq!(repo["changed"], serde_json::json!([]));
        assert_eq!(repo["sandboxes"][0]["name"], "box-all");
        assert_eq!(
            names_of(&repo["sandboxes"][0]["installs"]),
            strings(&["edit", "gone", "keep", "linky"])
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with(&format!("{id}: new cache at "))),
            "{lines:?}"
        );

        // Updated: add, delete, edit, and a skill that is now skipped.
        fixture_skill(&work, "edit", "v2");
        std::fs::remove_dir_all(work.join("skills/gone")).unwrap();
        std::os::unix::fs::symlink("../keep", work.join("skills/linky/up")).unwrap();
        fixture_skill(&work, "fresh", "v1");
        let c2 = push_all(&work, "two");
        let (code, stdout, lines) = fetch_run(&state, &["--json"], Some(&url));
        assert_eq!(code, 0);
        let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        let repo = &doc["repos"][0];
        assert_eq!(repo["status"], "updated");
        assert_eq!(repo["old_commit"], c1.as_str());
        assert_eq!(repo["commit"], c2.as_str());
        assert_eq!(names_of(&repo["added"]), strings(&["fresh"]));
        assert_eq!(
            repo["removed"],
            serde_json::json!([
                {"name": "gone", "skipped": null},
                {"name": "linky", "skipped": "symlink"}
            ])
        );
        assert_eq!(names_of(&repo["changed"]), strings(&["edit"]));
        assert_eq!(
            repo["sandboxes"],
            serde_json::json!([
                {"name": "box-all", "installs": ["fresh"], "updates": ["edit"],
                 "removes": ["gone", "linky"], "held": []},
                {"name": "box-edit", "installs": [], "updates": ["edit"], "removes": [],
                 "held": []}
            ]),
            "box-keep's one skill is untouched, so it is not named"
        );
        let summary = format!(
            "{id}: {} → {}: +fresh  -gone,linky (skipped: symlink)  ~edit",
            skill_repos::short(&c1),
            skill_repos::short(&c2)
        );
        assert!(lines.contains(&summary), "{lines:?}");
        assert!(
            lines.contains(&format!(
                "{id}:   box-all: next start installs fresh; updates edit; removes gone,linky"
            )),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains("box-keep")), "{lines:?}");

        // Unchanged: the same commit, empty arrays.
        let (code, stdout, lines) = fetch_run(&state, &["--json", id.as_str()], Some(&url));
        assert_eq!(code, 0);
        let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        let repo = &doc["repos"][0];
        assert_eq!(repo["status"], "unchanged");
        assert_eq!(repo["commit"], repo["old_commit"]);
        for key in ["added", "removed", "changed", "sandboxes"] {
            assert_eq!(repo[key], serde_json::json!([]), "{key}");
        }
        assert!(lines.contains(&format!("{id}: unchanged")), "{lines:?}");

        // Failed, plus a handle that matches nothing: one element, exit 1, the cache kept.
        let (code, stdout, lines) = fetch_run(&state, &["--json", id.as_str(), "o/nope"], None);
        assert_eq!(code, 1);
        let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["repos"].as_array().unwrap().len(), 1);
        let repo = &doc["repos"][0];
        assert_eq!(repo["status"], "failed");
        assert_eq!(repo["commit"], serde_json::Value::Null);
        assert_eq!(repo["old_commit"], c2.as_str());
        for key in ["added", "removed", "changed", "sandboxes"] {
            assert_eq!(repo[key], serde_json::json!([]), "{key}");
        }
        assert!(
            lines
                .iter()
                .any(|l| l.contains("no configured skill repo is o/nope")),
            "{lines:?}"
        );
        assert!(lines.contains(&format!("{id}: failed")), "{lines:?}");
        let cached = skill_repos::cached_commit(&skill_repos::cache_root(&state).join(&id));
        assert_eq!(
            cached.map(|c| c.0),
            Some(c2.clone()),
            "the previous cache stays"
        );

        // Auto-update off: new skills still arrive, the touched installed ones are held.
        skill_repos::set_auto_update(&state, false).unwrap();
        fixture_skill(&work, "edit", "v3");
        fixture_skill(&work, "newer", "v1");
        push_all(&work, "three");
        let (code, stdout, lines) = fetch_run(&state, &["--json"], Some(&url));
        assert_eq!(code, 0);
        let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["auto_update"], false);
        assert_eq!(
            doc["repos"][0]["sandboxes"],
            serde_json::json!([
                {"name": "box-all", "installs": ["newer"], "updates": [], "removes": [],
                 "held": ["edit"]},
                {"name": "box-edit", "installs": [], "updates": [], "removes": [],
                 "held": ["edit"]}
            ])
        );
        assert!(
            lines.contains(&format!(
                "{id}:   box-all: next start installs newer; held edit \
                 (run `aisbx skill sync box-all` to update)"
            )),
            "{lines:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[allow(deprecated)]
    fn skill_repo_refusals_exit_2_without_quoting_the_source() {
        assert!(is_subcommand("skill-repo"));
        assert!(is_subcommand("folders"));
        let secretish = format!("https://user:{}@github.com/o/r", "pw-123");
        for raw in [
            vec![],
            vec!["frob".to_string()],
            strings(&["add"]),
            vec!["add".to_string(), secretish.clone()],
            strings(&["add", "o/r", "--ref", "a..b"]),
            strings(&["add", "o/r", "--via", "carrier-pigeon"]),
            strings(&["add", "https://example.com/o/r", "--via", "gh"]),
            strings(&["add", "o/r", "o/s"]),
            strings(&["ls", "extra"]),
        ] {
            let fail = skill_repo(&raw).expect_err("refused");
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
            assert!(!fail.message.contains("pw-123"), "{}", fail.message);
        }
        assert_eq!(
            shown_handle(&secretish),
            "that (neither an id nor an accepted source)"
        );
        assert_eq!(shown_handle("o/r"), "o/r");
    }

    #[test]
    #[allow(deprecated)]
    fn skill_refusals_exit_2_before_anything_runs() {
        assert!(is_subcommand("skill"));
        let secretish = format!("https://user:{}@github.com/o/r", "pw-123");
        for raw in [
            vec![],
            strings(&["frob"]),
            strings(&["add"]),
            strings(&["add", "box"]),
            strings(&["add", "box", "o/r#Bad_Name"]),
            strings(&["add", "box", "#x"]),
            vec!["add".to_string(), "box".to_string(), secretish.clone()],
            strings(&["rm", "box"]),
            strings(&["rm", "box", "o/r#"]),
            strings(&["ls", "a", "b"]),
            strings(&["ls", "--bogus"]),
            strings(&["sync"]),
            strings(&["sync", "a", "b"]),
            strings(&["add", "--global"]),
            strings(&["add", "--global", "o/r#Bad_Name"]),
            strings(&["rm", "--global"]),
            strings(&["rm", "--global", "o/r#"]),
            strings(&["add", "--global=yes", "o/r"]),
        ] {
            let fail = skill(&raw).expect_err("refused");
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
            assert!(!fail.message.contains("pw-123"), "{}", fail.message);
        }
        let (name, specs) = sandbox_and_specs(&strings(&["box", "o/r", "o/s#one"]), "add").unwrap();
        assert_eq!(name.as_deref(), Some("box"));
        assert_eq!(specs, strings(&["o/r", "o/s#one"]));
        // `--global` takes every positional as a spec, wherever the flag stands.
        for raw in [
            strings(&["--global", "o/r", "o/s#one"]),
            strings(&["o/r", "--global", "o/s#one"]),
        ] {
            let (name, specs) = sandbox_and_specs(&raw, "remove").unwrap();
            assert_eq!(name, None, "{raw:?}");
            assert_eq!(specs, strings(&["o/r", "o/s#one"]), "{raw:?}");
        }
    }

    #[test]
    fn skill_ls_text_shows_the_global_entries() {
        let entry = |repo: &str, origin: Option<&str>| {
            let mut e = serde_json::json!({
                "repo": repo,
                "skills": ["a"],
                "commit": "0123456789abcdef",
                "resolves_to": ["a"],
                "problem": null,
            });
            if let Some(origin) = origin {
                e["origin"] = origin.into();
            }
            e
        };
        let doc = serde_json::json!({
            "global": [entry("g", None)],
            "sandboxes": {
                "box": [entry("g", Some("both")), entry("o", Some("sandbox"))],
                "new": [entry("g", Some("global"))],
            },
        });
        let text = skill_ls_text(&doc);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].starts_with("global  g  "), "{text}");
        assert!(lines[1].starts_with("box  g  ") && lines[1].ends_with("(global + own)"));
        assert!(
            lines[2].starts_with("box  o  ") && lines[2].ends_with("→ a"),
            "{text}"
        );
        assert!(lines[3].starts_with("new  g  ") && lines[3].ends_with("(global)"));
    }

    #[test]
    fn up_checks_its_skill_specs_first() {
        let args = Args::parse(
            &strings(&["--skill", "o/r", "--skill=o/s#one"]),
            &[],
            &["skill"],
        )
        .unwrap();
        assert_eq!(args.all("skill"), strings(&["o/r", "o/s#one"]));
        for raw in [
            strings(&["--skill", "o/r#Bad"]),
            strings(&["--skill", "o/r", "--skill", "/local"]),
            strings(&["--skill"]),
        ] {
            assert_eq!(up(&raw).expect_err("refused").code, EXIT_USAGE, "{raw:?}");
        }
    }

    #[test]
    fn the_skill_repo_commands_warn_once_and_aisbxs_own_sync_does_not() {
        let warning = |cmd: &str| Some(compat::skill_repos_warning(cmd));
        assert_eq!(
            skill_repos_note("skill-repo", &strings(&["ls"])),
            warning("skill-repo")
        );
        assert_eq!(skill_repos_note("skill-repo", &[]), warning("skill-repo"));
        assert_eq!(
            skill_repos_note("skill", &strings(&["add", "box", "o/r"])),
            warning("skill")
        );
        assert_eq!(
            skill_repos_note("skill", &strings(&["sync", "box"])),
            warning("skill"),
            "the owner's own sync warns"
        );
        let step = skill_source::SkillSource::RepoCache.install_argv("box");
        assert_eq!(skill_repos_note(&step[1], &step[2..]), None, "{step:?}");
        for cmd in ["skills", "up", "run", "folders"] {
            assert_eq!(
                skill_repos_note(cmd, &strings(&["add", "--global", "o/r"])),
                None,
                "{cmd}"
            );
        }
        assert_eq!(
            up_skill_note(&strings(&["o/r", "o/s#one"])),
            Some(compat::skill_repos_up_warning()),
            "once for every --skill"
        );
        assert_eq!(up_skill_note(&[]), None);
        assert!(HELP.contains("Deprecated (docs/deprecations.md#skill-repos)"));
        assert!(HELP.contains("--skill REPO[#SKILL]   deprecated, use --skill-on"));
    }

    fn held_store(skills: &[&str]) -> sbx::SkillsStore {
        sbx::SkillsStore {
            store: "/state/sandboxes/agent-skills".into(),
            skills: strings(skills),
        }
    }

    fn host_folder(dir: &str, skills: &[&str]) -> store_skills::HostFolder {
        store_skills::HostFolder {
            dir: dir.into(),
            skills: skills.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// The store and switches `skills ls` reads in the tests: `web` from two host folders, `slides`
    /// from one, `pdf` added from a repository, `lost` from nowhere aisbx knows. `box` turns
    /// `web` off and `slides` on.
    fn ls_fixture() -> (sbx::SkillsStore, Switches, Vec<store_skills::HostFolder>) {
        let host = vec![
            host_folder("~/.agents/skills", &["web"]),
            host_folder("~/.claude/skills", &["slides", "web"]),
        ];
        let mut switches = Switches::default();
        switches.set(Scope::All, "pdf", true);
        switches.set(Scope::All, "web", true);
        switches.set(Scope::Sandbox("box"), "web", false);
        switches.set(Scope::Sandbox("box"), "slides", true);
        switches.record([(
            "pdf".to_string(),
            store_skills::Origin::Repo("anthropics/skills".into()),
        )]);
        (
            held_store(&["pdf", "slides", "web", "lost"]),
            switches,
            host,
        )
    }

    #[test]
    fn skills_ls_lists_each_store_skill_under_its_source() {
        let (held, mut switches, host) = ls_fixture();
        let all = skills_ls_output(&held, &switches, &host, None, false);
        assert_eq!(
            all.stdout,
            "web\t~/.agents/skills\ton\n\
             slides\t~/.claude/skills\toff\n\
             pdf\tanthropics/skills\ton\n\
             lost\t-\toff\n"
        );
        assert_eq!(all.stderr, strings(&["auto-update: on"]));

        let one = skills_ls_output(&held, &switches, &host, Some("box"), false);
        assert_eq!(
            one.stdout,
            "web\t~/.agents/skills\ton\toff\town\n\
             slides\t~/.claude/skills\toff\ton\town\n\
             pdf\tanthropics/skills\ton\ton\t\n\
             lost\t-\toff\toff\t\n"
        );
        let other = skills_ls_output(&held, &switches, &host, Some("other"), false);
        assert!(
            other
                .stdout
                .starts_with("web\t~/.agents/skills\ton\ton\t\n"),
            "{}",
            other.stdout
        );

        switches.auto_update = Some(false);
        switches.set(Scope::All, "gone", true);
        switches.set(Scope::Sandbox("box"), "away", true);
        let off = skills_ls_output(&held, &switches, &host, None, false);
        assert_eq!(off.stdout, all.stdout, "stdout is the store's skills only");
        assert_eq!(
            off.stderr,
            strings(&[
                "switches for skills not in the store: gone; each applies once its skill is there",
                "auto-update: off",
            ])
        );
        let own = skills_ls_output(&held, &switches, &host, Some("box"), false);
        assert_eq!(
            own.stderr[0],
            "switches for skills not in the store: away, gone; each applies once its skill is \
             there"
        );

        let empty = skills_ls_output(&held_store(&[]), &Switches::default(), &host, None, false);
        assert_eq!(empty.stdout, "");
        assert_eq!(
            empty.stderr,
            strings(&[
                "the shared store holds no skills; add some with `sbx skills add REPO` or `sbx \
                 skills import`",
                "auto-update: on",
            ])
        );

        let mut odd = Switches::default();
        odd.record([(
            "x".to_string(),
            store_skills::Origin::Repo("a\tb\nc".into()),
        )]);
        let line = skills_ls_output(&held_store(&["x"]), &odd, &[], None, false).stdout;
        assert_eq!(line, "x\ta b c\toff\n", "one line of three fields");
    }

    #[test]
    fn skills_ls_json_is_one_document_on_stdout() {
        let (held, switches, host) = ls_fixture();
        let all = skills_ls_output(&held, &switches, &host, None, true);
        assert!(all.stderr.is_empty());
        let doc: serde_json::Value = serde_json::from_str(&all.stdout).unwrap();
        assert_eq!(doc["store"], "/state/sandboxes/agent-skills");
        assert_eq!(doc["auto_update"], true);
        assert_eq!(
            doc["skills"],
            serde_json::json!([
                {"name": "web", "source": {"folder": "~/.agents/skills"}, "all": true},
                {"name": "slides", "source": {"folder": "~/.claude/skills"}, "all": false},
                {"name": "pdf", "source": {"repo": "anthropics/skills"}, "all": true},
                {"name": "lost", "source": null, "all": false},
            ])
        );

        let one = skills_ls_output(&held, &switches, &host, Some("box"), true);
        let doc: serde_json::Value = serde_json::from_str(&one.stdout).unwrap();
        let rows = doc["skills"].as_array().unwrap();
        assert_eq!(
            rows[0],
            serde_json::json!({"name": "web", "source": {"folder": "~/.agents/skills"}, "all": true, "on": false, "own": true})
        );
        assert_eq!(rows[2]["on"], true, "on for every sandbox");
        assert_eq!(rows[2]["own"], false);
        assert_eq!(rows[3]["on"], false);
        assert_eq!(rows[3]["own"], false);

        let empty = skills_ls_output(&held_store(&[]), &Switches::default(), &[], None, true);
        let doc: serde_json::Value = serde_json::from_str(&empty.stdout).unwrap();
        assert_eq!(doc["skills"], serde_json::json!([]));
        assert!(empty.stderr.is_empty());
    }

    #[test]
    fn skills_ls_exits_125_without_the_store_list_and_1_on_a_bad_file() {
        let state = scratch_state("skills-ls");
        let failed = skills_ls_in(
            &state,
            &[],
            &mut || Err(anyhow::anyhow!("sbx skills ls failed:\nboom")),
            &mut Vec::new,
        )
        .unwrap_err();
        assert_eq!(failed.code, EXIT_SANDBOX);
        assert_eq!(failed.message, "sbx skills ls failed: boom");

        let shown = skills_ls_in(
            &state,
            &strings(&["box", "--json"]),
            &mut || Ok(held_store(&["pdf"])),
            &mut || vec![host_folder("~/.claude/skills", &["pdf"])],
        )
        .unwrap();
        let doc: serde_json::Value = serde_json::from_str(&shown.stdout).unwrap();
        assert_eq!(
            doc["skills"],
            serde_json::json!([{"name": "pdf", "source": {"folder": "~/.claude/skills"}, "all": false, "on": false, "own": false}])
        );

        std::fs::write(store_skills::config_path(&state), "{").unwrap();
        let broken =
            skills_ls_in(&state, &[], &mut || Ok(held_store(&[])), &mut Vec::new).unwrap_err();
        assert_eq!(broken.code, 1);
        assert!(
            broken.message.contains("does not parse"),
            "{}",
            broken.message
        );

        for raw in [
            strings(&["a", "b"]),
            strings(&["--bogus"]),
            strings(&["--json=1"]),
            strings(&["--", "x"]),
        ] {
            let fail = skills_ls_in(&state, &raw, &mut || panic!("no sbx call"), &mut || {
                panic!("no host read")
            })
            .unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
        }
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skills_refusals_exit_2_before_anything_runs_or_is_written() {
        assert!(is_subcommand("skills"));
        assert!(!is_job_command(&["skills", "ls"]));
        let state = scratch_state("skills-refusals");
        let long = "x".repeat(129);
        for raw in [
            vec![],
            strings(&["--global"]),
            strings(&["box"]),
            strings(&["box", "a b"]),
            strings(&["box", ".hidden"]),
            strings(&["box", "pdf", ""]),
            strings(&["--global", "pdf", "../x"]),
            strings(&["box", "pdf", "--", "docx"]),
            strings(&["--global=yes", "pdf"]),
            strings(&["box", "pdf", "--bogus"]),
            strings(&["box", long.as_str()]),
        ] {
            for on in [true, false] {
                let fail = skills_switch_in(
                    &state,
                    &raw,
                    on,
                    &mut |name| panic!("no sbx call before a refusal: {name}"),
                    &mut || panic!("no store read before a refusal"),
                )
                .unwrap_err();
                assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
            }
        }
        let fail = skills_switch_in(
            &state,
            &strings(&["box", "a/b"]),
            true,
            &mut |_| Ok(()),
            &mut || None,
        )
        .unwrap_err();
        assert!(
            fail.message.starts_with("\"a/b\" is not a skill name"),
            "{}",
            fail.message
        );
        for raw in [
            vec![],
            strings(&["box", "-x"]),
            strings(&["box", "a/b"]),
            strings(&["box", "--", "x"]),
            strings(&["--global", "box"]),
        ] {
            let fail = skills_default_in(&state, &raw).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
        }
        for raw in [
            strings(&["yes"]),
            strings(&["on", "off"]),
            strings(&["--frob"]),
            strings(&["on", "--", "off"]),
        ] {
            let fail = skills_auto_update_in(&state, &raw).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
        }
        assert!(
            !store_skills::config_path(&state).exists(),
            "a refusal writes nothing"
        );
        for raw in [vec![], strings(&["frob"]), strings(&["on"])] {
            assert_eq!(skills_cmd(&raw).unwrap_err().code, EXIT_USAGE, "{raw:?}");
        }
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skills_on_and_off_switch_for_every_sandbox_or_one() {
        let state = scratch_state("skills-switch");
        let path = store_skills::config_path(&state);
        let mut known = |name: &str| match name {
            "box" => Ok(()),
            other => Err(Fail::sandbox(format!("no sandbox named {other}"))),
        };
        let mut held = || Some(strings(&["pdf", "docx"]));
        let later = "(from the next start by aisbx run or the dashboard)";

        let on = skills_switch_in(
            &state,
            &strings(&["--global", "pdf", "docx", "pdf"]),
            true,
            &mut known,
            &mut held,
        )
        .unwrap();
        assert_eq!(on.stdout, "");
        assert_eq!(
            on.stderr,
            [format!("on for every sandbox: pdf, docx {later}")]
        );
        let saved = store_skills::load(&path).unwrap();
        assert!(saved.global("pdf") && saved.global("docx"));

        let off = skills_switch_in(
            &state,
            &strings(&["box", "pdf"]),
            false,
            &mut known,
            &mut held,
        )
        .unwrap();
        assert_eq!(off.stderr, [format!("off for box: pdf {later}")]);
        let saved = store_skills::load(&path).unwrap();
        assert_eq!(saved.own("box", "pdf"), Some(false));
        assert_eq!(saved.linked("box"), ["docx"]);
        assert_eq!(saved.linked("other"), ["docx", "pdf"]);

        let again = skills_switch_in(
            &state,
            &strings(&["pdf", "--global"]),
            true,
            &mut known,
            &mut held,
        )
        .unwrap();
        assert_eq!(
            again.stderr[1..],
            [
                "aisbx: note: an own switch keeps pdf off in box; `aisbx skills default NAME pdf` \
              drops it"
            ]
        );

        let mut only_docx = || Some(strings(&["docx"]));
        let noted = skills_switch_in(
            &state,
            &strings(&["box", "pdf", "new-skill"]),
            true,
            &mut known,
            &mut only_docx,
        )
        .unwrap();
        assert_eq!(
            noted.stderr.last().map(String::as_str),
            Some(
                "aisbx: note: the shared store does not hold pdf, new-skill yet; the switch \
                 applies once it does (`sbx skills add REPO`)"
            )
        );
        let saved = store_skills::load(&path).unwrap();
        assert!(saved.is_on("box", "new-skill"), "written anyway");
        assert_eq!(saved.own("box", "pdf"), None, "back on the switch for all");
        let unread = skills_switch_in(
            &state,
            &strings(&["box", "zzz"]),
            true,
            &mut known,
            &mut || None,
        )
        .unwrap();
        assert_eq!(unread.stderr.len(), 1, "no note without the store list");

        let before = std::fs::read_to_string(&path).unwrap();
        let fail = skills_switch_in(
            &state,
            &strings(&["ghost", "pdf"]),
            true,
            &mut known,
            &mut held,
        )
        .unwrap_err();
        assert_eq!(fail.code, EXIT_SANDBOX);
        assert_eq!(fail.message, "no sandbox named ghost");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        std::fs::write(&path, "{").unwrap();
        let broken = skills_switch_in(
            &state,
            &strings(&["--global", "pdf"]),
            true,
            &mut known,
            &mut held,
        )
        .unwrap_err();
        assert_eq!(broken.code, 1);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{",
            "left as it was"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skills_update_track_claims_what_the_add_just_replaced() {
        use store_skills::Origin;
        let state = scratch_state("skills-track");
        let path = store_skills::config_path(&state);
        store_skills::update(&path, |s| {
            s.record([("web".to_string(), Origin::Folder("~/.claude/skills".into()))]);
            Ok(())
        })
        .unwrap();
        let found = |_: &str| -> Result<Vec<(String, String)>, String> {
            Ok(vec![
                ("web".into(), "t1".into()),
                ("pdf".into(), "t2".into()),
            ])
        };
        let out = skills_update_in(
            &state,
            &strings(&["--track", "o/a"]),
            &mut |r| found(r),
            &mut || Some(strings(&["web", "pdf", "notes"])),
            &mut |argv| panic!("the first update runs no sbx: {argv:?}"),
        )
        .unwrap();
        assert_eq!(out.stdout, "", "the first update reports no change");
        let saved = store_skills::load(&path).unwrap();
        assert!(saved.repos.contains_key("o/a"));
        assert_eq!(
            saved.origins["web"],
            Origin::Repo("o/a".into()),
            "the add replaced it"
        );
        assert_eq!(saved.origins["pdf"], Origin::Repo("o/a".into()));
        assert!(!saved.origins.contains_key("notes"));
        assert_eq!(saved.repos["o/a"].known.len(), 2);

        let refused = skills_update_in(
            &state,
            &strings(&["--track", "not a repo"]),
            &mut |r| found(r),
            &mut || None,
            &mut |_| Ok(()),
        );
        assert_eq!(refused.unwrap_err().code, EXIT_USAGE);
    }

    #[test]
    fn skills_update_keeps_the_store_in_step_with_each_repository() {
        use store_skills::Origin;
        let state = scratch_state("skills-update");
        let path = store_skills::config_path(&state);
        let none = skills_update_in(
            &state,
            &[],
            &mut |_| panic!("no repository, no fetch"),
            &mut || panic!("no store read"),
            &mut |_| panic!("no sbx"),
        )
        .unwrap();
        assert_eq!(none.stdout, "");
        assert!(none.stderr[0].starts_with("no repository to update"));

        store_skills::update(&path, |s| {
            s.track("o/a");
            s.track("o/b");
            s.record(["pdf", "docx", "old"].map(|n| (n.to_string(), Origin::Repo("o/a".into()))));
            Ok(())
        })
        .unwrap();
        let pairs = |items: &[(&str, &str)]| -> Vec<(String, String)> {
            items
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        let store = strings(&["pdf", "docx", "old"]);
        let mut ran: Vec<Vec<String>> = Vec::new();
        let first = skills_update_in(
            &state,
            &[],
            &mut |repo| match repo {
                "o/a" => Ok(pairs(&[("pdf", "t1"), ("docx", "t2"), ("old", "t3")])),
                _ => Err("no route reached it".into()),
            },
            &mut || Some(store.clone()),
            &mut |argv| {
                ran.push(argv.to_vec());
                Ok(())
            },
        )
        .unwrap();
        assert!(ran.is_empty(), "the first update only learns: {ran:?}");
        assert_eq!(first.stdout, "o/b: not updated: no route reached it\n");
        assert_eq!(first.exit, 1);

        let second = skills_update_in(
            &state,
            &[],
            &mut |repo| match repo {
                "o/a" => Ok(pairs(&[("pdf", "t1"), ("docx", "t9"), ("xlsx", "t4")])),
                _ => Ok(Vec::new()),
            },
            &mut || Some(store.clone()),
            &mut |argv| {
                ran.push(argv.to_vec());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            ran,
            [
                sbx::skills_add_argv("o/a", &strings(&["xlsx", "docx"])),
                sbx::skills_rm_argv(&strings(&["old"])),
            ]
        );
        assert_eq!(
            second.stdout,
            "o/a: new xlsx (off until you switch it on); changed docx; deleted old\n"
        );
        assert_eq!(second.exit, 0);
        let saved = store_skills::load(&path).unwrap();
        assert_eq!(saved.origins.get("xlsx"), Some(&Origin::Repo("o/a".into())));
        assert!(!saved.origins.contains_key("old"));
        assert!(!saved.global("xlsx"), "a new skill starts off");
        assert_eq!(saved.last_report.len(), 1);
        assert!(saved.updated_at.is_some());

        // An sbx failure keeps what the update knew, so the next one tries again.
        let failed = skills_update_in(
            &state,
            &[],
            &mut |repo| match repo {
                "o/a" => Ok(pairs(&[("pdf", "t5"), ("docx", "t9"), ("xlsx", "t4")])),
                _ => Ok(Vec::new()),
            },
            &mut || Some(strings(&["pdf", "docx", "xlsx"])),
            &mut |_| Err("sbx skills add exited 1: offline".into()),
        )
        .unwrap();
        assert_eq!(
            failed.stdout,
            "o/a: not updated: sbx skills add exited 1: offline\n"
        );
        assert_eq!(failed.exit, 1);
        assert_eq!(
            store_skills::load(&path).unwrap().repos["o/a"].known["pdf"],
            "t1"
        );

        let usage = skills_update_in(
            &state,
            &strings(&["x"]),
            &mut |_| Ok(Vec::new()),
            &mut || None,
            &mut |_| Ok(()),
        );
        assert_eq!(usage.unwrap_err().code, EXIT_USAGE);
    }

    #[test]
    fn skills_update_skips_a_paused_repository() {
        use store_skills::Origin;
        let state = scratch_state("skills-paused");
        let path = store_skills::config_path(&state);
        store_skills::update(&path, |s| {
            s.track("o/a");
            s.track("o/b");
            s.record(["pdf", "old"].map(|n| (n.to_string(), Origin::Repo("o/a".into()))));
            s.record(["web"].map(|n| (n.to_string(), Origin::Repo("o/b".into()))));
            for (repo, known) in [("o/a", ["pdf", "old"]), ("o/b", ["web", "css"])] {
                s.repos.get_mut(repo).unwrap().known =
                    known.iter().map(|k| (k.to_string(), "t1".into())).collect();
            }
            s.set_paused("o/a", true)?;
            Ok(())
        })
        .unwrap();
        let before = store_skills::load(&path).unwrap().repos["o/a"].clone();
        let mut ran: Vec<Vec<String>> = Vec::new();
        let mut asked: Vec<String> = Vec::new();
        let out = skills_update_in(
            &state,
            &[],
            &mut |repo| {
                asked.push(repo.to_string());
                Ok(vec![
                    ("web".into(), "t2".into()),
                    ("new".into(), "t3".into()),
                ])
            },
            &mut || Some(strings(&["pdf", "old", "web"])),
            &mut |argv| {
                ran.push(argv.to_vec());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(asked, ["o/b"], "a paused repository is not fetched");
        assert_eq!(
            ran,
            [sbx::skills_add_argv("o/b", &strings(&["new", "web"]))],
            "nothing of o/a is added, replaced or deleted"
        );
        assert_eq!(
            out.stdout,
            "o/a: paused, not updated\no/b: new new (off until you switch it on); changed web\n"
        );
        assert_eq!(out.exit, 0);
        let saved = store_skills::load(&path).unwrap();
        assert_eq!(saved.repos["o/a"], before, "its known stays as it was");
        assert_eq!(saved.origins["old"], Origin::Repo("o/a".into()));
        assert_eq!(saved.repos["o/b"].known["web"], "t2");

        // Every repository paused: no fetch, no store read, no sbx.
        store_skills::update(&path, |s| {
            s.set_paused("o/b", true)?;
            Ok(())
        })
        .unwrap();
        let all = skills_update_in(
            &state,
            &[],
            &mut |_| panic!("no fetch"),
            &mut || panic!("no store read"),
            &mut |_| panic!("no sbx"),
        )
        .unwrap();
        assert_eq!(
            all.stdout,
            "o/a: paused, not updated\no/b: paused, not updated\n"
        );

        // Resumed, it is in the next update again.
        store_skills::update(&path, |s| {
            s.set_paused("o/a", false)?;
            Ok(())
        })
        .unwrap();
        let mut ran: Vec<Vec<String>> = Vec::new();
        let resumed = skills_update_in(
            &state,
            &[],
            &mut |_| Ok(vec![("pdf".into(), "t1".into())]),
            &mut || Some(strings(&["pdf", "old", "web"])),
            &mut |argv| {
                ran.push(argv.to_vec());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(ran, [sbx::skills_rm_argv(&strings(&["old"]))]);
        assert!(resumed.stdout.starts_with("o/a: deleted old\n"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skills_repo_lists_pauses_resumes_and_removes_a_repository() {
        use store_skills::Origin;
        let state = scratch_state("skills-repo");
        let path = store_skills::config_path(&state);
        let empty = skills_repo_in(
            &state,
            &strings(&["ls"]),
            &mut || panic!("ls reads no store"),
            &mut |_| panic!("no sbx"),
        )
        .unwrap();
        assert_eq!(empty.stdout, "");
        assert!(empty.stderr[0].starts_with("no repository is kept in step"));

        store_skills::update(&path, |s| {
            s.track("o/a");
            s.track("o/b");
            s.record(["pdf", "docx"].map(|n| (n.to_string(), Origin::Repo("o/a".into()))));
            s.record([("web".to_string(), Origin::Repo("o/b".into()))]);
            s.record([(
                "notes".to_string(),
                Origin::Folder("~/.claude/skills".into()),
            )]);
            s.set(store_skills::Scope::All, "pdf", true);
            Ok(())
        })
        .unwrap();
        let no_store = &mut || -> Option<Vec<String>> { panic!("no store read") };
        let no_sbx = &mut |_: &[String]| -> Result<(), String> { panic!("no sbx") };

        let paused = skills_repo_in(&state, &strings(&["pause", "o/a"]), no_store, no_sbx).unwrap();
        assert_eq!(paused.stdout, "");
        assert_eq!(paused.stderr, ["o/a: paused"]);
        assert!(store_skills::load(&path).unwrap().repos["o/a"].paused);
        let again = skills_repo_in(&state, &strings(&["pause", "o/a"]), no_store, no_sbx).unwrap();
        assert_eq!(again.stderr, ["o/a is paused already; nothing changed"]);

        let ls = skills_repo_in(&state, &strings(&["ls"]), no_store, no_sbx).unwrap();
        assert_eq!(ls.stdout, "o/a\tpaused\tdocx,pdf\no/b\tupdating\tweb\n");
        assert_eq!(ls.stderr, ["auto-update: on"]);
        let json = skills_repo_in(&state, &strings(&["ls", "--json"]), no_store, no_sbx).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
        assert_eq!(
            doc,
            serde_json::json!({
                "auto_update": true,
                "repos": [
                    {"repo": "o/a", "paused": true, "skills": ["docx", "pdf"]},
                    {"repo": "o/b", "paused": false, "skills": ["web"]},
                ],
            })
        );
        assert!(json.stderr.is_empty(), "--json is one document on stdout");

        let resumed =
            skills_repo_in(&state, &strings(&["resume", "o/a"]), no_store, no_sbx).unwrap();
        assert_eq!(resumed.stderr, ["o/a: updating"]);
        assert!(!store_skills::load(&path).unwrap().repos["o/a"].paused);

        // A failing rm keeps the repository and what the store still holds.
        let mut store = strings(&["pdf", "docx", "web", "notes"]);
        let mut ran: Vec<Vec<String>> = Vec::new();
        let failed = skills_repo_in(
            &state,
            &strings(&["rm", "o/a"]),
            &mut || Some(store.clone()),
            &mut |argv| {
                ran.push(argv.to_vec());
                Err("sbx skills rm exited 1: busy".into())
            },
        )
        .unwrap();
        assert_eq!(ran, [sbx::skills_rm_argv(&strings(&["docx", "pdf"]))]);
        assert_eq!(failed.exit, EXIT_SANDBOX);
        assert_eq!(failed.stdout, "");
        let saved = store_skills::load(&path).unwrap();
        assert!(saved.repos.contains_key("o/a"));
        assert!(saved.global("pdf"));

        // sbx removed only pdf before it failed: pdf is forgotten, docx keeps o/a tracked.
        let mut reads = 0;
        let partial = skills_repo_in(
            &state,
            &strings(&["rm", "o/a"]),
            &mut || {
                reads += 1;
                Some(match reads {
                    1 => store.clone(),
                    _ => strings(&["docx", "web", "notes"]),
                })
            },
            &mut |_| Err("sbx skills rm exited 1: busy".into()),
        )
        .unwrap();
        assert_eq!(partial.stdout, "pdf\n");
        let saved = store_skills::load(&path).unwrap();
        assert!(!saved.global("pdf") && !saved.origins.contains_key("pdf"));
        assert!(saved.repos.contains_key("o/a"), "docx still comes from it");
        store = strings(&["docx", "web", "notes"]);

        let mut ran: Vec<Vec<String>> = Vec::new();
        let mut reads = 0;
        let removed = skills_repo_in(
            &state,
            &strings(&["rm", "o/a"]),
            &mut || {
                reads += 1;
                Some(match reads {
                    1 => store.clone(),
                    _ => strings(&["web", "notes"]),
                })
            },
            &mut |argv| {
                ran.push(argv.to_vec());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(ran, [sbx::skills_rm_argv(&strings(&["docx"]))]);
        assert_eq!(removed.stdout, "docx\n");
        assert_eq!(removed.exit, 0);
        assert_eq!(removed.stderr, ["o/a: removed with 1 of its skills"]);
        let saved = store_skills::load(&path).unwrap();
        assert!(!saved.repos.contains_key("o/a"));
        assert!(saved.repos.contains_key("o/b"), "another repository stays");
        assert_eq!(saved.origins["web"], Origin::Repo("o/b".into()));
        assert_eq!(
            saved.origins["notes"],
            Origin::Folder("~/.claude/skills".into())
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skills_repo_refusals_exit_2_and_leave_the_file_as_it_was() {
        let state = scratch_state("skills-repo-refusals");
        let path = store_skills::config_path(&state);
        store_skills::update(&path, |s| {
            s.track("o/a");
            Ok(())
        })
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        for raw in [
            vec![],
            strings(&["frob"]),
            strings(&["rm"]),
            strings(&["rm", "o/x"]),
            strings(&["rm", "o/a", "o/b"]),
            strings(&["pause", "o/x"]),
            strings(&["resume", "o/x"]),
            strings(&["pause", "o/a", "--json"]),
            strings(&["pause", "--", "o/a"]),
            strings(&["ls", "o/a"]),
            strings(&["ls", "--bogus"]),
        ] {
            let fail = skills_repo_in(
                &state,
                &raw,
                &mut || panic!("no store read before a refusal"),
                &mut |_| panic!("no sbx before a refusal"),
            )
            .unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
        }
        assert_eq!(std::fs::read(&path).unwrap(), before, "byte-identical");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skills_default_drops_the_sandboxs_own_switches() {
        let state = scratch_state("skills-default");
        let path = store_skills::config_path(&state);
        store_skills::update(&path, |s| {
            for skill in ["pdf", "docx", "web"] {
                s.set(Scope::Sandbox("box"), skill, true);
            }
            s.set(Scope::Sandbox("other"), "web", true);
            Ok(())
        })
        .unwrap();
        let one = skills_default_in(&state, &strings(&["box", "pdf"])).unwrap();
        assert_eq!(one.stdout, "");
        assert_eq!(
            one.stderr,
            strings(&["box follows the switches for every sandbox again for pdf"])
        );
        assert_eq!(
            store_skills::load(&path).unwrap().linked("box"),
            ["docx", "web"]
        );
        let all = skills_default_in(&state, &strings(&["box"])).unwrap();
        assert_eq!(
            all.stderr,
            strings(&["box follows the switches for every sandbox again"])
        );
        let saved = store_skills::load(&path).unwrap();
        assert!(!saved.sandboxes.contains_key("box"));
        assert_eq!(
            saved.linked("other"),
            ["web"],
            "another sandbox keeps its own"
        );
        let none = skills_default_in(&state, &strings(&["box", "web"])).unwrap();
        assert_eq!(
            none.stderr,
            strings(&["box has no own switch for web; nothing changed"])
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn skills_auto_update_prints_and_sets_the_switch() {
        let state = scratch_state("skills-auto-update");
        let read = || skills_auto_update_in(&state, &[]).unwrap();
        let shown = read();
        assert_eq!(shown.stdout, "on\n", "absent means on");
        assert!(shown.stderr.is_empty());
        let set = skills_auto_update_in(&state, &strings(&["off"])).unwrap();
        assert_eq!(set.stdout, "");
        assert_eq!(set.stderr, strings(&["auto-update: off"]));
        assert_eq!(read().stdout, "off\n");
        let saved = store_skills::load(&store_skills::config_path(&state)).unwrap();
        assert!(!saved.auto_update());
        let set = skills_auto_update_in(&state, &strings(&["on"])).unwrap();
        assert_eq!(set.stderr, strings(&["auto-update: on"]));
        assert_eq!(read().stdout, "on\n");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn up_takes_store_skill_switches_and_checks_them_first() {
        let args = Args::parse(
            &strings(&[
                "--skill-on",
                "pdf",
                "--skill-off=web",
                "--skill-on",
                "docx",
                "--skill-on",
                "pdf",
            ]),
            &[],
            &["skill-on", "skill-off"],
        )
        .unwrap();
        assert_eq!(
            store_switch_flags(&args).unwrap(),
            [
                ("pdf".to_string(), true),
                ("docx".to_string(), true),
                ("web".to_string(), false)
            ]
        );
        for raw in [
            strings(&["--skill-on", "a b"]),
            strings(&["--skill-off", "../x"]),
            strings(&["--skill-on", "pdf", "--skill-off", "pdf"]),
            strings(&["--skill-on"]),
        ] {
            assert_eq!(up(&raw).expect_err("refused").code, EXIT_USAGE, "{raw:?}");
        }
        let both = up(&strings(&["--skill-off", "pdf", "--skill-on=pdf"])).unwrap_err();
        assert_eq!(both.message, "--skill-on and --skill-off both name pdf");
        let bad = up(&strings(&["--skill-off", ".x"])).unwrap_err();
        assert!(
            bad.message
                .starts_with("--skill-off \".x\" is not a skill name"),
            "{}",
            bad.message
        );
        assert!(HELP.contains("\n        --skill-on SKILL "));
        assert!(HELP.contains("\n        --skill-off SKILL "));
    }

    #[test]
    fn up_records_the_switches_of_a_new_or_a_reused_sandbox() {
        let state = scratch_state("up-switches");
        let path = store_skills::config_path(&state);
        store_skills::update(&path, |s| {
            s.set(Scope::All, "pdf", true);
            s.set(Scope::Sandbox("box"), "old", true);
            s.set(Scope::Sandbox("other"), "web", true);
            Ok(())
        })
        .unwrap();
        let flags = vec![
            ("pdf".to_string(), true),
            ("docx".to_string(), true),
            ("web".to_string(), false),
        ];
        let made = set_store_switches(&state, "box", &flags, true).unwrap();
        assert_eq!(made.own("box", "docx"), Some(true));
        assert_eq!(
            made.own("box", "old"),
            None,
            "an earlier sandbox's switch goes"
        );
        assert_eq!(made.own("box", "pdf"), None, "on for every sandbox already");
        assert_eq!(
            made.own("box", "web"),
            None,
            "off for every sandbox already"
        );
        assert_eq!(made.linked("box"), ["docx", "pdf"]);
        assert_eq!(made.own("other", "web"), Some(true));
        assert_eq!(store_skills::load(&path).unwrap(), made);

        let bare = set_store_switches(&state, "box", &[], true).unwrap();
        assert!(
            !bare.sandboxes.contains_key("box"),
            "no flag, no own switch"
        );

        let reused =
            set_store_switches(&state, "other", &[("docx".to_string(), true)], false).unwrap();
        assert_eq!(
            reused.linked("other"),
            ["docx", "pdf", "web"],
            "the others stay"
        );

        let gone = forget_store_switches(&state, "other").unwrap();
        assert!(gone.sandboxes.is_empty(), "aisbx rm drops them");

        std::fs::write(&path, "{").unwrap();
        assert!(set_store_switches(&state, "box", &flags, true).is_err());
        assert!(forget_store_switches(&state, "box").is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{",
            "left as it was"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn run_links_the_switched_store_skills_into_the_folders_its_kits_name() {
        let catalog = Catalog::load().unwrap();
        let dir = |kit: &str| catalog.kits_dir.join(kit).display().to_string();
        let mut switches = Switches::default();
        switches.set(Scope::All, "pdf", true);
        switches.set(Scope::Sandbox("box"), "docx", true);
        let claude = strings(&["/home/agent/.claude/skills"]);

        let kits = vec![dir("claude-litellm"), dir("rtk")];
        let argv = store_link_step("box", &kits, || Ok(switches.clone()));
        assert_eq!(
            argv,
            Ok(Some(store_skills::link_argv(
                "box",
                &claude,
                &strings(&["docx", "pdf"])
            )))
        );
        let other = store_link_step("other", &kits, || Ok(switches.clone()));
        assert_eq!(
            other,
            Ok(Some(store_skills::link_argv(
                "other",
                &claude,
                &strings(&["pdf"])
            )))
        );
        let off = store_link_step("box", &kits, || Ok(Switches::default()))
            .unwrap()
            .unwrap();
        assert_eq!(
            off[6..],
            [
                "skills-store.sh",
                "--only",
                "--",
                "/home/agent/.claude/skills"
            ],
            "nothing switched on: the step still runs and links nothing"
        );

        let twice = store_link_step(
            "box",
            &[dir("claude-anthropic"), dir("claude-token")],
            || Ok(Switches::default()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(twice.iter().filter(|a| **a == claude[0]).count(), 1);
        let agy = store_link_step("box", &[dir("agy")], || Ok(Switches::default()))
            .unwrap()
            .unwrap();
        assert_eq!(
            agy[agy.len() - 2..],
            [
                "/home/agent/.gemini/antigravity/skills",
                "/home/agent/.gemini/antigravity-cli/skills"
            ]
        );

        for kits in [vec![], vec![dir("rtk")], strings(&["/no/such/kit"])] {
            let skipped = store_link_step("box", &kits, || panic!("not read without a folder"));
            assert_eq!(skipped, Ok(None), "{kits:?}");
        }
        let unread = store_link_step("box", &kits, || {
            Err(anyhow::anyhow!("store-skills.json does not parse"))
        });
        assert_eq!(unread, Err("store-skills.json does not parse".to_string()));
    }

    #[test]
    fn parses_flags_values_and_the_agent_tail() {
        let raw = strings(&[
            "box",
            "--prompt=hi",
            "--model",
            "fable",
            "--no-update",
            "--",
            "--x",
            "y",
        ]);
        let args = Args::parse(&raw, &["no-update"], &["prompt", "model"]).unwrap();
        assert_eq!(args.name().unwrap(), "box");
        assert_eq!(args.one("prompt").unwrap().as_deref(), Some("hi"));
        assert_eq!(args.one("model").unwrap().as_deref(), Some("fable"));
        assert!(args.has("no-update"));
        assert_eq!(args.trailing, strings(&["--x", "y"]));
    }

    #[test]
    fn held_requests_are_this_sandboxs_and_a_failed_read_says_so() {
        let held = |sandbox: &str| crate::testkit::held(sandbox, "example.org:443");
        let mine = held_by("box", Ok(vec![held("box"), held("other")])).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].sandbox, "box");
        let warning = held_by("box", Err(anyhow::anyhow!("unknown flag: --json"))).unwrap_err();
        assert!(warning.starts_with("aisbx: warning: "), "{warning}");
        assert!(
            warning.contains("box") && warning.contains("unknown flag: --json"),
            "{warning}"
        );
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        assert!(Args::parse(&strings(&["--bogus"]), &[], &[]).is_err());
        assert!(Args::parse(&strings(&["-x"]), &[], &[]).is_err());
        assert!(
            Args::parse(&strings(&["--model"]), &[], &["model"]).is_err(),
            "needs a value"
        );
        assert!(
            Args::parse(&strings(&["--json=1"]), &["json"], &[]).is_err(),
            "a switch"
        );
        let twice =
            Args::parse(&strings(&["--model", "a", "--model", "b"]), &[], &["model"]).unwrap();
        assert!(twice.one("model").is_err());
    }

    #[test]
    fn reads_go_style_durations() {
        assert_eq!(parse_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("45m"), Some(Duration::from_secs(2700)));
        assert_eq!(parse_duration("4h"), Some(Duration::from_secs(14400)));
        assert_eq!(parse_duration("1h30m"), Some(Duration::from_secs(5400)));
        for bad in ["", "0s", "10", "5x", "h", "1.5h"] {
            assert_eq!(parse_duration(bad), None, "{bad:?}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn mounts_are_absolute_existing_folders_away_from_home_and_credentials() {
        let base = std::env::temp_dir().join(format!("aisbx-mount-test-{}", std::process::id()));
        let home = base.join("home");
        let cache = base.join("cache");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join("work")).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let real = cache.canonicalize().unwrap();
        let ro = format!("{}:ro", cache.display());
        assert_eq!(
            mount_arg(&ro, Some(&home)).unwrap(),
            format!("{}:ro", real.display())
        );
        assert_eq!(
            mount_arg(cache.to_str().unwrap(), Some(&home)).unwrap(),
            real.display().to_string()
        );
        assert!(
            mount_arg(home.join("work").to_str().unwrap(), Some(&home)).is_ok(),
            "a folder below home"
        );
        for bad in ["relative/dir", "/definitely/not/here/aisbx"] {
            assert!(mount_arg(bad, Some(&home)).is_err(), "{bad}");
        }
        assert!(
            mount_arg(home.to_str().unwrap(), Some(&home)).is_err(),
            "the home folder"
        );
        assert!(
            mount_arg(base.to_str().unwrap(), Some(&home)).is_err(),
            "a folder holding it"
        );
        assert!(
            mount_arg(home.join(".ssh").to_str().unwrap(), Some(&home)).is_err(),
            "credentials"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[cfg(unix)]
    fn mount_refusals_keep_their_wording() {
        let base = std::env::temp_dir().join(format!("aisbx-mount-words-{}", std::process::id()));
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let real_home = home.canonicalize().unwrap();
        let raw = home.to_str().unwrap();
        assert_eq!(
            mount_arg(raw, Some(&home)).unwrap_err().message,
            format!("--mount {raw:?}: that would mount your home folder")
        );
        let ssh = home.join(".ssh");
        let raw = format!("{}:ro", ssh.display());
        assert_eq!(
            mount_arg(&raw, Some(&home)).unwrap_err().message,
            format!(
                "--mount {raw:?}: credentials live there ({})",
                real_home.join(".ssh").display()
            )
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_page_size_is_one_sbx_knows_and_the_help_names_it() {
        assert_eq!(page_size_arg(None).unwrap(), None);
        for size in sbx::PAGE_SIZES {
            assert_eq!(page_size_arg(Some(size.into())).unwrap(), Some(size));
        }
        for bad in ["8k", "4K", "4096", ""] {
            let fail = page_size_arg(Some(bad.into())).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{bad:?}");
            assert!(fail.message.contains("4k, 16k, 64k"), "{}", fail.message);
        }
        assert!(HELP.contains("--page-size SIZE"), "{HELP}");
    }

    /// The `sbx create` argv `up` builds with the denies `deny_network`.
    fn deny_argv(deny_network: &[String]) -> Vec<String> {
        sbx::create_argv(sbx::Create {
            name: "n",
            agent: "claude",
            agent_kit: None,
            kit_dirs: &[],
            workspace: Path::new("/w"),
            mounts: &[],
            clone: false,
            ports: &[],
            skills: None,
            deny_network,
            static_mcp: &[],
            cpus: None,
            memory: None,
            page_size: None,
            template: None,
        })
    }

    fn up_denies_for(backend: &str, flags: &[&str]) -> Result<Vec<String>, Fail> {
        let raw: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
        let args = Args::parse(&raw, UP_SWITCHES, UP_VALUES)?;
        let catalog = Catalog::load().unwrap();
        let needed = deny_sets::needed_hosts(catalog.backend(backend).expect(backend), &[]);
        up_denies(&args, backend, &needed)
    }

    fn denied(argv: &[String]) -> Vec<&str> {
        argv.windows(2)
            .filter(|w| w[0] == "--deny-network")
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn up_denies_the_accounts_hosts_by_default_but_not_what_claude_anthropic_needs() {
        let argv = deny_argv(&up_denies_for("claude-anthropic", &[]).unwrap());
        let denied = denied(&argv);
        let accounts = deny_sets::find(deny_sets::ACCOUNTS).unwrap();
        for host in accounts.hosts {
            assert_eq!(denied.iter().filter(|d| *d == host).count(), 1, "{argv:?}");
        }
        for needed in ["api.anthropic.com", "platform.claude.com"] {
            assert!(!denied.contains(&needed), "{argv:?}");
        }
    }

    #[test]
    fn up_without_accounts_keeps_the_old_argv() {
        let flags = [
            "--deny-network",
            "example.com",
            "--deny-network",
            "example.com",
            "--no-deny-set",
            "accounts",
        ];
        let today = vec!["example.com".to_string(), "example.com".to_string()];
        for backend in ["claude-anthropic", "codex-openai", "opencode-litellm"] {
            let denies = up_denies_for(backend, &flags).unwrap();
            assert_eq!(deny_argv(&denies), deny_argv(&today), "{backend}");
        }
        let none = up_denies_for("claude-anthropic", &["--no-deny-set", "accounts"]).unwrap();
        assert_eq!(deny_argv(&none), deny_argv(&[]));
        assert!(!deny_argv(&none).contains(&"--deny-network".to_string()));
    }

    #[test]
    fn up_deny_set_github_adds_each_pattern_once() {
        let github = deny_sets::find("github").unwrap().hosts;
        for off in [&[][..], &["--no-deny-set", "accounts"][..]] {
            let mut flags = vec![
                "--deny-set",
                "github",
                "--deny-set",
                "github",
                "--deny-network",
                "github.com",
                "--deny-network",
                "claude.ai",
            ];
            flags.extend(off);
            let argv = deny_argv(&up_denies_for("claude-anthropic", &flags).unwrap());
            let denied = denied(&argv);
            for host in github.iter().chain(&["claude.ai"]) {
                assert_eq!(denied.iter().filter(|d| *d == host).count(), 1, "{argv:?}");
            }
            assert_eq!(denied[..2], ["github.com", "claude.ai"], "{argv:?}");
        }
    }

    #[test]
    fn up_refuses_an_unknown_or_conflicting_deny_set() {
        for flag in ["--deny-set", "--no-deny-set"] {
            let fail = up_denies_for("claude-anthropic", &[flag, "nope"]).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE);
            assert!(
                fail.message.contains("accounts, github"),
                "{}",
                fail.message
            );
        }
        let ok = up_denies_for("opencode-litellm", &["--deny-set", "github"]).unwrap();
        assert!(ok.contains(&"**.githubusercontent.com".to_string()));
        assert!(HELP.contains("--deny-set NAME") && HELP.contains("--no-deny-set NAME"));
    }

    #[test]
    fn limits_default_to_aisbx_and_auto_is_sbx_own() {
        let argv = |cpus: Option<&str>, memory: Option<&str>| {
            let (cpus, memory) =
                limit_args(cpus.map(String::from), memory.map(String::from)).unwrap();
            sbx::create_argv(sbx::Create {
                name: "n",
                agent: "claude",
                agent_kit: None,
                kit_dirs: &[],
                workspace: Path::new("/w"),
                mounts: &[],
                clone: false,
                ports: &[],
                skills: None,
                deny_network: &[],
                static_mcp: &[],
                cpus,
                memory: memory.as_deref(),
                page_size: None,
                template: None,
            })
            .join(" ")
        };
        assert!(
            argv(None, None).contains("--cpus 4 -m 4g"),
            "{}",
            argv(None, None)
        );
        assert!(argv(Some("2"), Some("6g")).contains("--cpus 2 -m 6g"));
        let auto = argv(Some("auto"), Some("auto"));
        assert!(!auto.contains("--cpus") && !auto.contains(" -m "), "{auto}");
        assert!(!argv(Some("0"), Some("auto")).contains("--cpus"));
        assert!(
            argv(Some("auto"), None).contains("-m 4g"),
            "each falls back alone"
        );
        let fail = limit_args(Some("two".into()), None).unwrap_err();
        assert_eq!(fail.code, EXIT_USAGE);
    }

    #[test]
    fn an_existing_sandbox_of_another_agent_is_refused_with_the_reason() {
        assert_eq!(
            reuse_refusal(
                "box",
                "claude-anthropic",
                "claude-anthropic",
                "claude-anthropic"
            ),
            None
        );
        let other = reuse_refusal(
            "box",
            "codex-openai",
            "claude-anthropic",
            "claude-anthropic",
        )
        .unwrap();
        assert!(
            other.contains("its agent is codex-openai — not claude-anthropic's"),
            "{other}"
        );
    }

    #[test]
    fn up_never_asks_sbx_for_a_name_another_case_of_holds() {
        let ws = PathBuf::from("/w/Proj");
        let names = strings(&["claude-anthropic-proj", "ci-7", "Ci-8", "ci-8"]);
        let name = |wanted: Option<&str>| {
            up_name(wanted.map(str::to_string), "claude-anthropic", &ws, &names)
        };
        assert_eq!(name(None).unwrap(), "claude-anthropic-Proj-2");
        assert_eq!(name(Some("ci-7")).unwrap(), "ci-7", "reused as before");
        assert_eq!(name(Some("ci-9")).unwrap(), "ci-9", "created as before");
        assert_eq!(
            name(Some("Ci-8")).unwrap(),
            "Ci-8",
            "an exact name is reused, even next to its twin"
        );
        let refused = name(Some("CI-7")).unwrap_err();
        assert_eq!(refused.code, EXIT_USAGE);
        assert!(
            refused.message.contains("a sandbox named ci-7 exists")
                && refused.message.contains("`aisbx rm ci-7`"),
            "{}",
            refused.message
        );
    }

    #[test]
    fn a_template_is_refused_under_a_v3_workload() {
        let reference = "my-template-claude-anthropic:20261020t030000z";
        assert_eq!(
            template_arg(None, "claude-token").unwrap(),
            None,
            "no flag, no check"
        );
        let refused = template_arg(Some(reference.to_string()), "claude-anthropic").unwrap_err();
        assert_eq!(refused.code, EXIT_USAGE);
        assert!(
            refused
                .message
                .contains("saved image carries no kit descriptor"),
            "{}",
            refused.message
        );
        assert!(!refused.message.contains("0.50"), "{}", refused.message);
    }

    #[test]
    fn a_template_never_reuses_a_sandbox_that_exists() {
        assert_eq!(
            template_reuse("box", Some("t:v1")).unwrap_err().code,
            EXIT_USAGE
        );
        assert!(
            template_reuse("box", None).is_ok(),
            "without --template: reused as before"
        );
        let raw = strings(&["--backend", "claude-anthropic", "--template", "t:v1", "/w"]);
        let args = Args::parse(&raw, &["clone", "ssh-agent"], &["backend", "template"]).unwrap();
        assert_eq!(args.one("template").unwrap().as_deref(), Some("t:v1"));
    }

    #[test]
    fn checks_sandbox_names_like_sbx_does() {
        assert!(valid_sandbox_name("claude-anthropic-knowledge-base"));
        assert!(valid_sandbox_name("kiz-claude.2"));
        for bad in [
            "",
            "a",
            "default",
            "-x",
            "x-",
            "x.",
            "my_box",
            "a b",
            &"x".repeat(64),
        ] {
            assert!(!valid_sandbox_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn builds_the_headless_launch_for_each_agent() {
        let run = HeadlessRun {
            model: Some("m"),
            effort: Some("low"),
            format: OutputFormat::Json,
            print_timeout: "4h",
            extra: &[],
            system_prompt: None,
            tools: Tools::Default,
            strict_mcp: false,
            no_slash_commands: false,
            no_session: false,
        };
        let claude = kits::headless_argv("claude", &run).unwrap();
        assert_eq!(&claude[..4], ["claude", "-p", "--output-format", "json"]);
        assert!(claude.contains(&"--dangerously-skip-permissions".to_string()));
        assert_eq!(&claude[claude.len() - 2..], ["--", sbx::PROMPT_SLOT]);

        let codex = kits::headless_argv("codex", &run).unwrap();
        assert_eq!(&codex[..3], ["codex", "exec", "--json"]);
        assert!(codex.contains(&"model_reasoning_effort=\"low\"".to_string()));
        assert!(codex.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert_eq!(&codex[codex.len() - 2..], ["--", sbx::PROMPT_SLOT]);

        let agy = kits::headless_argv("agy", &run).unwrap();
        assert_eq!(&agy[..3], ["agy", "--print", sbx::PROMPT_SLOT]);
        let at = agy.iter().position(|a| a == "--print-timeout").unwrap();
        assert_eq!(agy[at + 1], "4h");

        let pi = kits::headless_argv("pi-litellm", &run).unwrap();
        assert_eq!(
            pi,
            [
                "pi",
                "-p",
                "--mode",
                "json",
                "--model",
                "m",
                "--thinking",
                "low",
                "--",
                sbx::PROMPT_SLOT
            ]
        );

        let stream = HeadlessRun {
            format: OutputFormat::StreamJson,
            ..run.clone()
        };
        assert!(kits::headless_argv("claude-token", &stream)
            .unwrap()
            .contains(&"--verbose".to_string()));
        let no_effort = HeadlessRun {
            effort: None,
            ..run.clone()
        };
        assert_eq!(
            kits::headless_argv("opencode-litellm", &no_effort).unwrap(),
            [
                "opencode",
                "run",
                "--format",
                "json",
                "--model",
                "m",
                "--",
                sbx::PROMPT_SLOT
            ]
        );
        assert!(kits::headless_argv("unknown", &run).is_none());

        let launch = sbx::headless_exec_argv("box", Some(Path::new("/w")), "/tmp/r", &claude);
        assert_eq!(&launch[..5], ["sbx", "exec", "-w", "/w", "box"]);
        assert_eq!(launch[launch.len() - claude.len() - 1], "/tmp/r");
    }

    #[test]
    #[cfg(unix)]
    fn pi_gets_one_stream_for_both_json_formats_and_its_prompt_after_the_dashes() {
        let extra = strings(&["--no-session"]);
        let run = |format| HeadlessRun {
            model: None,
            effort: None,
            format,
            print_timeout: "0",
            extra: &extra,
            system_prompt: None,
            tools: Tools::Default,
            strict_mcp: false,
            no_slash_commands: false,
            no_session: false,
        };
        let text = kits::headless_argv("pi-litellm", &run(OutputFormat::Text)).unwrap();
        assert_eq!(text, ["pi", "-p", "--no-session", "--", sbx::PROMPT_SLOT]);
        let json = kits::headless_argv("pi-litellm", &run(OutputFormat::Json)).unwrap();
        let stream = kits::headless_argv("pi-litellm", &run(OutputFormat::StreamJson)).unwrap();
        assert_eq!(json, stream, "Pi has no single-document form");
        assert_eq!(
            json,
            [
                "pi",
                "-p",
                "--mode",
                "json",
                "--no-session",
                "--",
                sbx::PROMPT_SLOT
            ]
        );

        // Through the real wrapper: a prompt starting with `-` is the argument after `--`.
        let dir = std::env::temp_dir().join(format!("aisbx-pi-wrapper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("prompt"), "- list the files\n").unwrap();
        let mut argv = strings(&["printf", "[%s]\\n"]);
        argv.extend(text[1..].iter().cloned());
        let launch = sbx::headless_exec_argv("box", None, dir.to_str().unwrap(), &argv);
        let inner = &launch[3..];
        let out = Command::new(&inner[0]).args(&inner[1..]).output().unwrap();
        let printed = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            printed, "[-p]\n[--no-session]\n[--]\n[- list the files]\n",
            "{printed}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opencode_gets_one_stream_for_both_json_formats_and_its_prompt_after_the_dashes() {
        let extra = strings(&["--title", "t"]);
        let run = |format| HeadlessRun {
            model: Some("litellm-gw/m"),
            effort: None,
            format,
            print_timeout: "0",
            extra: &extra,
            system_prompt: None,
            tools: Tools::Default,
            strict_mcp: false,
            no_slash_commands: false,
            no_session: false,
        };
        let text = kits::headless_argv("opencode-litellm", &run(OutputFormat::Text)).unwrap();
        assert_eq!(
            text,
            [
                "opencode",
                "run",
                "--model",
                "litellm-gw/m",
                "--title",
                "t",
                "--",
                sbx::PROMPT_SLOT
            ]
        );
        let json = kits::headless_argv("opencode-litellm", &run(OutputFormat::Json)).unwrap();
        let stream =
            kits::headless_argv("opencode-litellm", &run(OutputFormat::StreamJson)).unwrap();
        assert_eq!(json, stream, "OpenCode has no single-document form");
        assert_eq!(
            json,
            [
                "opencode",
                "run",
                "--format",
                "json",
                "--model",
                "litellm-gw/m",
                "--title",
                "t",
                "--",
                sbx::PROMPT_SLOT
            ]
        );
        for agent in ["opencode-local", "opencode"] {
            assert_eq!(
                kits::headless_argv(agent, &run(OutputFormat::Json)).unwrap(),
                json,
                "{agent}"
            );
        }
    }

    #[test]
    fn run_refuses_an_effort_on_opencode_and_names_every_headless_agent() {
        let run = HeadlessRun {
            model: None,
            effort: Some("high"),
            format: OutputFormat::Json,
            print_timeout: "0",
            extra: &[],
            system_prompt: None,
            tools: Tools::Default,
            strict_mcp: false,
            no_slash_commands: false,
            no_session: false,
        };
        for agent in ["opencode-litellm", "opencode-local", "opencode"] {
            assert!(!kits::accepts_effort(agent), "{agent}");
            let fail = agent_argv("box", agent, &run).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE);
            assert!(fail.message.contains("OpenCode"), "{}", fail.message);
            assert!(fail.message.contains("--effort"), "{}", fail.message);
        }
        for agent in ["claude-litellm", "codex-openai", "agy", "pi-litellm"] {
            assert!(kits::accepts_effort(agent), "{agent}");
            assert!(agent_argv("box", agent, &run).is_ok(), "{agent}");
        }
        let without = HeadlessRun {
            effort: None,
            ..run.clone()
        };
        assert!(agent_argv("box", "opencode-litellm", &without).is_ok());

        let fail = agent_argv("box", "unknown", &without).unwrap_err();
        assert_eq!(fail.code, EXIT_USAGE);
        for name in ["Claude Code", "Codex", "agy", "Pi", "OpenCode"] {
            assert!(fail.message.contains(name), "{name}: {}", fail.message);
        }
        assert!(HELP.contains("Pi and OpenCode"));
    }

    fn lean(raw: &[&str]) -> Result<LeanRun, Fail> {
        let args = Args::parse(
            &strings(raw),
            &["no-tools", "strict-mcp", "no-slash-commands", "no-session"],
            &["system-prompt", "system-prompt-file", "tools"],
        )?;
        LeanRun::parse(&args)
    }

    #[test]
    fn run_reads_the_lean_options_and_refuses_bad_ones() {
        assert_eq!(lean(&[]).unwrap(), LeanRun::default());
        assert_eq!(lean(&[]).unwrap().tools(), Tools::Default);
        let all = lean(&[
            "--system-prompt",
            "be brief",
            "--no-tools",
            "--strict-mcp",
            "--no-slash-commands",
            "--no-session",
        ])
        .unwrap();
        assert_eq!(all.system_prompt.as_deref(), Some("be brief"));
        assert_eq!(all.tools(), Tools::None);
        assert!(all.strict_mcp && all.no_slash_commands && all.no_session);
        assert_eq!(
            lean(&["--tools", "Read,Grep"]).unwrap().tools(),
            Tools::Only("Read,Grep")
        );

        let dir = std::env::temp_dir().join(format!("aisbx-lean-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("system.md");
        std::fs::write(&file, "from a file\n").unwrap();
        let path = file.to_str().unwrap();
        assert_eq!(
            lean(&["--system-prompt-file", path])
                .unwrap()
                .system_prompt
                .as_deref(),
            Some("from a file\n")
        );
        let blank = dir.join("blank.md");
        std::fs::write(&blank, " \n\t\n").unwrap();
        let max = system_prompt_max(cfg!(windows));
        let big = dir.join("big.md");
        std::fs::write(&big, "x".repeat(max + 1)).unwrap();
        std::fs::write(dir.join("max.md"), "x".repeat(max)).unwrap();
        assert!(lean(&["--system-prompt-file", dir.join("max.md").to_str().unwrap()]).is_ok());
        let missing = dir.join("missing.md");
        let nul = dir.join("nul.md");
        std::fs::write(&nul, "be brief\0and lean\n").unwrap();

        let too_long = "x".repeat(max + 1);
        for (raw, says) in [
            (
                vec!["--system-prompt", "a", "--system-prompt-file", path],
                "not both",
            ),
            (vec!["--tools", "Read", "--no-tools"], "not both"),
            (vec!["--system-prompt", "  \n "], "empty"),
            (
                vec!["--system-prompt-file", blank.to_str().unwrap()],
                "empty",
            ),
            (vec!["--system-prompt", too_long.as_str()], "bytes"),
            (vec!["--system-prompt-file", big.to_str().unwrap()], "bytes"),
            (
                vec!["--system-prompt-file", missing.to_str().unwrap()],
                "reading the system prompt",
            ),
            (vec!["--system-prompt-file", "-"], "not -"),
            (vec!["--tools", ""], "--no-tools"),
            (
                vec!["--system-prompt-file", nul.to_str().unwrap()],
                "NUL byte",
            ),
            (vec!["--system-prompt", "@@AISBX_PROMPT@@"], "placeholder"),
            (vec!["--tools", "@@AISBX_PROMPT@@"], "placeholder"),
        ] {
            let fail = lean(&raw).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}");
            assert!(fail.message.contains(says), "{raw:?}: {}", fail.message);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_system_prompt_fits_a_windows_command_line_with_room_to_spare() {
        assert_eq!(system_prompt_max(false), 64 * 1024);
        assert_eq!(system_prompt_max(true), 24 * 1024);
        assert!(
            32_767 - system_prompt_max(true) >= 8_000,
            "room for the rest of the line"
        );
    }

    #[test]
    fn run_refuses_a_lean_option_the_agent_has_no_flag_for() {
        let run = HeadlessRun {
            model: None,
            effort: None,
            format: OutputFormat::Json,
            print_timeout: "0",
            extra: &[],
            system_prompt: None,
            tools: Tools::Default,
            strict_mcp: true,
            no_slash_commands: false,
            no_session: false,
        };
        for agent in ["pi-litellm", "codex-openai", "agy", "opencode-litellm"] {
            let fail = agent_argv("box", agent, &run).unwrap_err();
            assert_eq!(fail.code, EXIT_USAGE, "{agent}");
            assert!(fail.message.contains(agent), "{}", fail.message);
            assert!(
                fail.message.contains("drop --strict-mcp"),
                "{}",
                fail.message
            );
        }
        assert!(agent_argv("box", "claude-anthropic", &run).is_ok());
        for option in [
            "--system-prompt TEXT",
            "--system-prompt-file FILE",
            "--tools LIST",
            "--no-tools",
            "--strict-mcp",
            "--no-slash-commands",
            "--no-session",
        ] {
            assert!(HELP.contains(option), "{option}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn the_wrapper_puts_the_prompt_where_the_slot_was() {
        let dir = std::env::temp_dir().join(format!("aisbx-wrapper-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("prompt"),
            "- a \"quoted\" $HOME prompt\nsecond line\n",
        )
        .unwrap();
        let launch = sbx::headless_exec_argv(
            "box",
            None,
            dir.to_str().unwrap(),
            &strings(&["printf", "[%s]\\n", "first arg", sbx::PROMPT_SLOT, "--"]),
        );
        // Everything after `sbx exec box` is what runs inside the sandbox.
        let inner = &launch[3..];
        let out = Command::new(&inner[0]).args(&inner[1..]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            text, "[first arg]\n[- a \"quoted\" $HOME prompt\nsecond line]\n[--]\n",
            "{text}"
        );
        assert!(std::fs::read_to_string(dir.join("pid"))
            .unwrap()
            .trim()
            .parse::<u32>()
            .is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn the_kill_script_takes_the_grandchildren_too() {
        let dir = std::env::temp_dir().join(format!("aisbx-kill-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // agent (sh) → tool (sh) → `sleep`, the shape of an agent's shell tool.
        let mut agent = Command::new("sh")
            .args(["-c", "sh -c 'sleep 300; true' & wait"])
            .spawn()
            .unwrap();
        std::fs::write(dir.join("pid"), agent.id().to_string()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let tree = |pid: u32| -> Vec<String> {
            let out = Command::new("pgrep")
                .args(["-P", &pid.to_string()])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .map(str::to_string)
                .collect()
        };
        let tool = tree(agent.id());
        assert_eq!(tool.len(), 1, "the tool shell is running");
        let sleeper = tree(tool[0].parse().unwrap());
        assert_eq!(sleeper.len(), 1, "and its sleep under it");

        let status = Command::new("sh")
            .args(["-c", sbx::HEADLESS_KILL, "sh", dir.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(status.success());
        let _ = agent.wait();
        let alive = Command::new("kill")
            .args(["-0", &sleeper[0]])
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the grandchild was stopped too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_interrupt_within_the_grace_counts_and_none_after_it() {
        assert!(interrupt_follows(|| true));
        let calls = std::cell::Cell::new(0);
        assert!(interrupt_follows(|| {
            calls.set(calls.get() + 1);
            calls.get() > 1
        }));
        let start = Instant::now();
        assert!(!interrupt_follows(|| false));
        assert!(start.elapsed() >= INTERRUPT_GRACE);
    }

    #[test]
    #[cfg(unix)]
    fn watch_stops_the_agent_on_ctrl_c_also_when_the_client_ended_first() {
        for late in [false, true] {
            let mut client = Command::new("sh").args(["-c", "exit 1"]).spawn().unwrap();
            let _ = client.wait();
            let calls = std::cell::Cell::new(0);
            let interrupted = || {
                calls.set(calls.get() + 1);
                !late || calls.get() > 1
            };
            let mut report = Report::default();
            let mut stopped = false;
            let status = watch(&mut client, None, interrupted, &mut report, |c| {
                stopped = true;
                c.try_wait().ok().flatten()
            });
            assert!(
                stopped,
                "late {late}: the agent in the sandbox was left running"
            );
            assert!(report.interrupted && !report.timed_out, "late {late}");
            assert_eq!(status.and_then(|s| s.code()), Some(1), "late {late}");
        }
    }

    #[test]
    fn run_reports_a_hook_the_agent_added_and_nothing_for_a_mountless_sandbox() {
        let root = crate::testkit::scratch("run-host-run-lines");
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        let before = host_run::snapshot(&root);
        assert!(host_run_lines("s", Some(&root), Some(&before)).is_empty());
        std::fs::write(root.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
        let lines = host_run_lines("s", Some(&root), Some(&before));
        assert!(lines.iter().any(|l| l.contains("pre-commit")), "{lines:?}");
        assert!(host_run_lines("s", None, Some(&before)).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_host_run_check_reads_the_primary_host_folder_and_skips_a_mountless_sandbox() {
        assert_eq!(host_workspace(&[]), None);
        assert_eq!(
            host_workspace(&["/w/app".into(), "/w/lib:ro".into()]),
            Some(PathBuf::from("/w/app"))
        );
        assert_eq!(
            host_workspace(&["/w/app:ro".into()]),
            Some(PathBuf::from("/w/app"))
        );
    }

    #[test]
    #[cfg(unix)]
    fn watch_takes_an_ended_client_as_it_is_without_ctrl_c_also_past_the_deadline() {
        let mut client = Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap();
        let _ = client.wait();
        let mut report = Report::default();
        let mut stopped = false;
        let status = watch(
            &mut client,
            Some(Instant::now()),
            || false,
            &mut report,
            |_| {
                stopped = true;
                None
            },
        );
        assert!(!stopped && !report.interrupted && !report.timed_out);
        assert_eq!(status.and_then(|s| s.code()), Some(3));
    }

    #[test]
    #[cfg(unix)]
    fn watch_stops_a_running_agent_at_the_deadline_and_ctrl_c_wins_over_it() {
        for interrupt in [false, true] {
            let mut client = Command::new("sleep").arg("30").spawn().unwrap();
            let mut report = Report::default();
            let status = watch(
                &mut client,
                Some(Instant::now()),
                || interrupt,
                &mut report,
                |c| {
                    let _ = c.kill();
                    c.wait().ok()
                },
            );
            assert!(status.is_some(), "interrupt {interrupt}");
            assert_eq!(report.interrupted, interrupt);
            assert_eq!(report.timed_out, !interrupt);
        }
    }

    fn connection(name: &str, url: &str) -> litellm::Connection {
        litellm::Connection {
            name: name.into(),
            url: url.into(),
            engine: None,
        }
    }

    #[test]
    fn the_litellm_commands_refuse_bad_arguments() {
        for raw in [
            strings(&[]),
            strings(&["nope"]),
            strings(&["ls", "extra"]),
            strings(&["ls", "--force"]),
            strings(&["add"]),
            strings(&["add", "a.json", "b.json"]),
            strings(&["add", "a.json", "--key", "x"]),
            strings(&["add", "/nonexistent/aisbx-connection.json"]),
            strings(&["rm"]),
            strings(&["rm", "Bad_Name"]),
            // No connection exists under `cargo test` (`litellm::exists` reads nothing there).
            strings(&["rm", "acme"]),
            strings(&["rm", "acme", "--force"]),
        ] {
            let fail = litellm_cmd(&raw).expect_err("refused");
            assert_eq!(fail.code, EXIT_USAGE, "{raw:?}: {}", fail.message);
        }
        assert!(is_subcommand("litellm"));
        let args = Args::parse(
            &strings(&["c.json", "--key-stdin", "--replace"]),
            &["key-stdin", "replace"],
            &[],
        )
        .unwrap();
        assert!(args.has("key-stdin") && args.has("replace"));
        assert_eq!(args.positional, strings(&["c.json"]));
    }

    #[test]
    fn a_connection_file_is_checked_before_anything_runs() {
        let good = r#"{"name": "acme", "url": "https://litellm.example.com"}"#;
        let (conn, models) = parse_connection(good).expect("a good file parses");
        assert_eq!(
            conn,
            litellm::Connection::new("acme", "https://litellm.example.com")
        );
        assert!(!models);
        let old = r#"{"name": "acme", "url": "https://h", "default_model": "m-1",
            "models": [{"id": "m-1", "context": 200000}]}"#;
        let (conn, models) = parse_connection(old).expect("an older file still parses");
        assert!(models, "its models are noted as ignored");
        assert_eq!(conn.url, "https://h");
        assert!(
            parse_connection(r#"{"name": "acme", "url": "https://h", "default_model": "x"}"#)
                .unwrap()
                .1
        );
        for bad in [
            "not json",
            r#"{"name": "acme"}"#,
            &good.replace("https://litellm.example.com", "http://x"),
            &good.replace("https://litellm.example.com", "https://h:4000"),
            &good.replace("\"acme\"", "\"Name_1\""),
        ] {
            let fail = parse_connection(bad).expect_err("refused");
            assert_eq!(fail.code, EXIT_USAGE, "{bad}");
        }
    }

    #[test]
    fn a_run_writes_the_connections_model_list_first() {
        let root = crate::testkit::litellm_root();
        let conn = connection("acme", "https://litellm.example.com/");
        let argv = push_argv_in(&root, "opencode-proj", &conn, litellm::Agent::Opencode)
            .expect("OpenCode gets its config");
        assert_eq!(&argv[..3], ["sbx", "exec", "opencode-proj"]);
        assert!(
            argv.contains(&litellm::opencode_config_path("acme")),
            "{argv:?}"
        );
        let pi = push_argv_in(&root, "pi-proj", &conn, litellm::Agent::Pi).expect("Pi too");
        assert!(pi.iter().any(|a| a == litellm::PI_MODELS_PATH));
        assert!(pi.iter().any(|a| a == litellm::PI_SETTINGS_PATH));
        let claude = push_argv_in(&root, "claude-proj", &conn, litellm::Agent::Claude)
            .expect("Claude Code gets its model picker");
        assert!(claude.iter().any(|a| a == litellm::CLAUDE_SETTINGS_PATH));
    }

    #[test]
    fn adding_an_existing_connection_needs_replace() {
        let fail = add_refusal("acme", true, false).expect_err("refused");
        assert_eq!(fail.code, EXIT_USAGE);
        assert!(
            fail.message.contains("connection acme exists"),
            "{}",
            fail.message
        );
        assert!(add_refusal("acme", true, true).is_ok());
        assert!(add_refusal("acme", false, false).is_ok());
    }

    #[test]
    fn moving_a_connection_to_another_host_needs_its_key() {
        let old = crate::testkit::acme();
        let mut moved = old.clone();
        moved.url = "https://gw.example.org".into();
        let fail = moved_host_refusal(Some(&old), &moved, false).expect_err("refused");
        assert_eq!(fail.code, EXIT_USAGE);
        assert!(fail.message.contains("--key-stdin"), "{}", fail.message);
        assert!(moved_host_refusal(Some(&old), &moved, true).is_ok());
        // The same host, another path: the stored key still targets it.
        let mut same = old.clone();
        same.url = "https://litellm.example.com/v2".into();
        assert!(moved_host_refusal(Some(&old), &same, false).is_ok());
        assert!(moved_host_refusal(None, &moved, false).is_ok());
    }

    #[test]
    fn the_key_is_read_from_stdin_without_its_newline() {
        assert_eq!(
            read_key(&mut "value-from-stdin\r\n".as_bytes()).unwrap(),
            "value-from-stdin"
        );
        let empty = read_key(&mut "\n".as_bytes()).unwrap_err();
        assert_eq!(empty.code, EXIT_USAGE);
        assert_eq!(read_key(&mut "".as_bytes()).unwrap_err().code, EXIT_USAGE);
    }

    #[test]
    fn up_picks_the_named_or_the_only_connection_never_the_last_used() {
        let acme = connection("acme", "https://litellm.example.com");
        let beta = connection("beta", "https://gw.example.org");
        use litellm::Kind::Gateway as Gw;
        let none = pick_connection(&[], None, Some("acme"), Gw).expect_err("none");
        assert_eq!(none.code, EXIT_USAGE);
        assert!(
            none.message.contains("aisbx litellm add"),
            "{}",
            none.message
        );

        let one = pick_connection(std::slice::from_ref(&beta), None, Some("acme"), Gw).unwrap();
        assert_eq!(one.name, "beta");

        let two = [acme, beta.clone()];
        let several = pick_connection(&two, None, Some("beta"), Gw).expect_err("several");
        assert_eq!(several.code, EXIT_USAGE);
        for want in [
            "acme",
            "beta",
            "last used: beta",
            "pick one: --litellm <name>",
        ] {
            assert!(
                several.message.contains(want),
                "{want}: {}",
                several.message
            );
        }
        // A remembered name that is gone is not named.
        let stale = pick_connection(&two, None, Some("gone"), Gw).expect_err("several");
        assert!(!stale.message.contains("gone"), "{}", stale.message);

        assert_eq!(pick_connection(&two, Some("beta"), None, Gw).unwrap(), beta);
        let unknown = pick_connection(&two, Some("gamma"), Some("acme"), Gw).expect_err("unknown");
        assert_eq!(unknown.code, EXIT_USAGE);
        assert!(unknown.message.contains("gamma"), "{}", unknown.message);
        assert_eq!(
            pick_connection(&two, Some("Bad_Name"), None, Gw)
                .unwrap_err()
                .code,
            EXIT_USAGE
        );
    }

    #[test]
    fn a_job_command_is_a_subcommand_named_by_its_first_words() {
        for args in [
            &["skill"][..],
            &["skill", "sync", "box"],
            &["local", "fetch", "llama-server"],
            &["local", "fetch", "llama-server", "--key-stdin"],
            &["prune-images"],
        ] {
            assert!(is_job_command(args), "{args:?}");
            assert!(is_subcommand(args[0]), "{args:?}");
            assert_eq!(job_argv(args)[1..], *args);
        }
        for args in [
            &[][..],
            &["local"],
            &["local", "ls"],
            &["local", "--here"],
            &["locals", "fetch"],
            &["up", "x"],
        ] {
            assert!(!is_job_command(args), "{args:?}");
        }
    }

    fn kit_disk() -> sbx::DiskUsage {
        serde_json::from_str(
            r#"{
  "containers": [{"name": "keep", "image": "sandbox-kit-assembled:84e04968f869b483"}],
  "images": [
    {"containers": 1, "id": "sha256:used", "created_at": "2026-10-01T00:00:00Z",
     "names": ["docker.io/library/sandbox-kit-assembled:84e04968f869b483"]},
    {"containers": 0, "id": "sha256:one", "created_at": "2026-10-01T00:00:00Z",
     "unique_size": 2500000000,
     "names": ["docker.io/library/sandbox-kit-assembled:1107f060e5a014e8"]},
    {"containers": 0, "id": "sha256:two", "created_at": "2026-10-01T00:00:00Z",
     "unique_size": 1000, "names": ["docker.io/library/sbx-kit-src:sfprobe-0123456789ab"]},
    {"containers": 0, "id": "sha256:base", "created_at": "2026-10-01T00:00:00Z",
     "unique_size": 214000000, "names": ["docker.io/sbx/shell@sha256:aa"]}
  ]
}"#,
        )
        .unwrap()
    }

    const KIT_NOW: u64 = 1_794_700_000;

    /// `sbx template prune --json` as 0.55.0 answers it, with these removed and candidates.
    fn base_answer(removed: &str, candidates: &str) -> Vec<u8> {
        format!(r#"{{"candidates": [{candidates}], "removed": [{removed}], "skipped": []}}"#)
            .into_bytes()
    }

    const BASE_IMAGES: &str = r#"{"id": "sha256:base", "name": "docker.io/sbx/shell@sha256:aa"},
        {"id": "sha256:gone", "name": "docker.io/sbx/claude@sha256:bb"}"#;

    fn kept(name: &str, sandbox: &str, in_use: bool) -> sbx::Volume {
        sbx::Volume {
            name: name.into(),
            sandbox_name: sandbox.into(),
            in_use,
            ..Default::default()
        }
    }

    #[test]
    fn prune_volumes_deletes_each_volume_of_a_removed_sandbox_and_prints_it() {
        let all = [
            kept("v-gone", "gone", false),
            kept("v-box", "box", false),
            kept("v-used", "used", true),
            kept("v-gone-2", "gone", false),
        ];
        let disk = sbx::DiskUsage {
            volumes: vec![sbx::DiskVolume {
                name: "v-gone".into(),
                size: Some(1_000),
            }],
            ..Default::default()
        };
        let mut ran: Vec<Vec<String>> = Vec::new();
        let mut out = Vec::new();
        let code = prune_volumes_in(
            &all,
            &["box".into()],
            Some(&disk),
            false,
            &mut |argv| {
                ran.push(argv.to_vec());
                true
            },
            &mut out,
        );
        assert_eq!(code.unwrap(), 0);
        assert_eq!(
            ran,
            [
                sbx::volume_rm_argv(&["v-gone"]),
                sbx::volume_rm_argv(&["v-gone-2"])
            ],
            "never one of a sandbox that exists, nor one sbx counts in use"
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "1.0 kB\tv-gone\tgone\nunknown\tv-gone-2\tgone\n"
        );

        let mut ran = 0;
        let mut out = Vec::new();
        let dry = prune_volumes_in(
            &all,
            &[],
            None,
            true,
            &mut |_| {
                ran += 1;
                true
            },
            &mut out,
        );
        assert_eq!((dry.unwrap(), ran), (0, 0), "--dry-run only prints");
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 3);

        let failed = prune_volumes_in(&all, &[], None, false, &mut |_| false, &mut Vec::new());
        assert_eq!(failed.unwrap_err().code, 1);
        assert!(matches!(
            prune_volumes(&["extra".into()]),
            Err(Fail { code: 2, .. })
        ));
    }

    #[test]
    fn rm_with_volumes_deletes_what_sbx_keeps_for_the_name() {
        let all = [
            kept("v1", "box", false),
            kept("v2", "other", false),
            kept("v3", "box", false),
        ];
        let mut ran: Vec<Vec<String>> = Vec::new();
        rm_volumes("box", &all, &mut |argv| {
            ran.push(argv.to_vec());
            true
        })
        .unwrap();
        assert_eq!(ran, [sbx::volume_rm_argv(&["v1", "v3"])]);
        let mut ran = 0;
        rm_volumes("none", &all, &mut |_| {
            ran += 1;
            true
        })
        .unwrap();
        assert_eq!(ran, 0, "nothing kept: no sbx call");
        let failed = rm_volumes("box", &all, &mut |_| false).unwrap_err();
        assert_eq!(failed.code, 1);
        assert!(
            failed.message.contains("its kit volumes stay"),
            "{}",
            failed.message
        );
        assert!(is_subcommand("prune-volumes"));
        assert!(matches!(
            rm(&["box".into(), "--volume".into()]),
            Err(Fail { code: 2, .. })
        ));
    }

    #[test]
    fn prune_images_removes_each_unused_kit_image_by_id_then_the_base_images_and_prints_them() {
        let mut ran: Vec<Vec<String>> = Vec::new();
        let mut asked: Vec<Vec<String>> = Vec::new();
        let mut out = Vec::new();
        let code = prune_images_in(
            &kit_disk(),
            &["keep".into()],
            KIT_NOW,
            false,
            &mut |argv| {
                ran.push(argv.to_vec());
                true
            },
            &mut |argv| {
                asked.push(argv.to_vec());
                Some(base_answer(BASE_IMAGES, ""))
            },
            &mut out,
        );
        assert_eq!(code.unwrap(), 0);
        assert_eq!(
            ran,
            [
                sbx::template_rm_argv("sha256:one"),
                sbx::template_rm_argv("sha256:two")
            ]
        );
        assert_eq!(asked, [sbx::template_prune_argv(false)]);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "2.5 GB\tdocker.io/library/sandbox-kit-assembled:1107f060e5a014e8\n\
             1.0 kB\tdocker.io/library/sbx-kit-src:sfprobe-0123456789ab\n\
             214.0 MB\tdocker.io/sbx/shell@sha256:aa\n\
             unknown\tdocker.io/sbx/claude@sha256:bb\n",
            "a base image sbx df does not list has no size"
        );
    }

    #[test]
    fn prune_images_dry_run_removes_nothing_and_previews_the_base_images() {
        let mut asked: Vec<Vec<String>> = Vec::new();
        let mut out = Vec::new();
        let code = prune_images_in(
            &kit_disk(),
            &["keep".into()],
            KIT_NOW,
            true,
            &mut |argv| panic!("ran {argv:?}"),
            &mut |argv| {
                asked.push(argv.to_vec());
                Some(base_answer("", BASE_IMAGES))
            },
            &mut out,
        );
        assert_eq!(code.unwrap(), 0);
        assert_eq!(asked, [sbx::template_prune_argv(true)]);
        assert!(asked[0].contains(&"--dry-run".to_string()));
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.lines().count(), 4, "{out}");
        assert!(out.contains("\tdocker.io/sbx/shell@sha256:aa\n"), "{out}");
    }

    #[test]
    fn prune_images_removes_nothing_when_a_sandbox_has_no_container_in_df() {
        let fail = prune_images_in(
            &kit_disk(),
            &["keep".into(), "lost".into()],
            KIT_NOW,
            false,
            &mut |argv| panic!("ran {argv:?}"),
            &mut |argv| panic!("ran {argv:?}"),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(fail.code, EXIT_SANDBOX);
        assert!(fail.message.contains("lost"), "{}", fail.message);
    }

    #[test]
    fn prune_images_exits_1_when_a_removal_fails_and_prints_only_the_removed() {
        let mut out = Vec::new();
        let fail = prune_images_in(
            &kit_disk(),
            &["keep".into()],
            KIT_NOW,
            false,
            &mut |argv| argv.last().is_some_and(|id| id == "sha256:two"),
            &mut |_| Some(base_answer("", "")),
            &mut out,
        )
        .unwrap_err();
        assert_eq!(fail.code, 1);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "1.0 kB\tdocker.io/library/sbx-kit-src:sfprobe-0123456789ab\n"
        );
    }

    #[test]
    fn prune_images_keeps_its_exit_when_sbx_template_prune_cannot_run() {
        // sbx 0.55.0 refuses `template prune` while it builds an image ("images are in use by
        // another operation; retry after it finishes", measured): the kit images still go.
        for answer in [None, Some(b"not json".to_vec())] {
            let mut out = Vec::new();
            let code = prune_images_in(
                &kit_disk(),
                &["keep".into()],
                KIT_NOW,
                false,
                &mut |_| true,
                &mut |_| answer.clone(),
                &mut out,
            );
            assert_eq!(code.unwrap(), 0, "{answer:?}");
            assert_eq!(String::from_utf8(out).unwrap().lines().count(), 2);
        }
    }

    #[test]
    fn prune_images_prints_a_size_sbx_could_not_measure_as_unknown() {
        let mut disk = kit_disk();
        disk.images[1].unique_size = None;
        let mut out = Vec::new();
        prune_images_in(
            &disk,
            &["keep".into()],
            KIT_NOW,
            true,
            &mut |_| true,
            &mut |_| Some(base_answer("", "")),
            &mut out,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "unknown\tdocker.io/library/sandbox-kit-assembled:1107f060e5a014e8\n\
             1.0 kB\tdocker.io/library/sbx-kit-src:sfprobe-0123456789ab\n"
        );
    }

    #[test]
    fn prune_images_takes_no_argument() {
        let fail = prune_images(&["x".into()]).unwrap_err();
        assert_eq!(fail.code, EXIT_USAGE);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "not in JOB_COMMANDS")]
    fn a_job_runs_this_binary_only_with_a_job_command() {
        job_argv(&["up", "x"]);
    }

    /// On a local backend, `up` picks among the local engines and names `--local` and
    /// `aisbx local add`.
    #[test]
    fn up_picks_a_local_engine_by_its_own_flag() {
        use litellm::Kind::Local;
        let none = pick_connection(&[], None, None, Local).unwrap_err();
        assert!(none.message.contains("no local engine"), "{}", none.message);
        assert!(none.message.contains("aisbx local add"), "{}", none.message);
        let k2 = connection("k2", "http://localhost:8095");
        let ol = connection("ollama", "http://localhost:11434");
        let several = pick_connection(&[k2.clone(), ol], None, None, Local).unwrap_err();
        assert!(
            several.message.contains("--local <name>"),
            "{}",
            several.message
        );
        assert_eq!(
            pick_connection(std::slice::from_ref(&k2), None, None, Local).unwrap(),
            k2
        );

        let flag = |kind, litellm: Option<&str>, local: Option<&str>| {
            connection_flag(kind, litellm.map(Into::into), local.map(Into::into), "b")
        };
        use litellm::Kind::Gateway;
        assert_eq!(
            flag(Some(Local), None, Some("k2")).unwrap().as_deref(),
            Some("k2")
        );
        assert_eq!(
            flag(Some(Gateway), Some("acme"), None).unwrap().as_deref(),
            Some("acme")
        );
        assert_eq!(flag(None, None, None).unwrap(), None);
        let wrong = flag(Some(Local), Some("acme"), None).unwrap_err();
        assert!(
            wrong.message.contains("pass --local NAME"),
            "{}",
            wrong.message
        );
        assert!(flag(Some(Gateway), None, Some("k2")).is_err());
        assert!(flag(None, None, Some("k2")).is_err());
        assert!(flag(None, Some("acme"), None).is_err());
    }

    /// `local discover` prints what it found, and never a key; `local ls` names each engine.
    #[test]
    fn the_local_listings_say_what_answers_and_never_a_key() {
        let found = crate::local::Found {
            engine: crate::local::Engine::LlamaServer,
            port: 8095,
            key: Some("k-secret".into()),
            key_source: Some("its key file /x/api-keys".into()),
            needs_key: false,
            models: vec![crate::models::Model {
                id: "k2-horizon-7b".into(),
                name: "k2-horizon-7b".into(),
                limits: crate::models::Limits {
                    context: Some(32768),
                    ..Default::default()
                },
                ..Default::default()
            }],
        };
        let mut k2 = connection("k2", "http://localhost:8095");
        k2.engine = Some("llama-server".into());
        let text = discover_output(
            std::slice::from_ref(&found),
            std::slice::from_ref(&k2),
            false,
        );
        assert_eq!(
            text,
            "llama-server on localhost:8095 · 1 model · 32k context  key from its key file \
             /x/api-keys  (engine k2)\n"
        );
        let json = discover_output(std::slice::from_ref(&found), &[], true);
        assert!(!json.contains("k-secret") && !text.contains("k-secret"));
        let rows: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(rows[0]["url"], "http://localhost:8095");
        assert_eq!(rows[0]["context"], 32768);
        assert_eq!(rows[0]["key_found"], true);
        assert_eq!(rows[0]["anthropic_api"], true);
        assert_eq!(rows[0]["connection"], serde_json::Value::Null);
        let ls = local_ls_output(
            std::slice::from_ref(&k2),
            Some(&sbx::Secrets::default()),
            false,
        );
        assert_eq!(
            ls,
            "k2  http://localhost:8095  llama-server  0 model(s)  no key\n"
        );
        let picked = pick_found(std::slice::from_ref(&found), &[], None, false).unwrap();
        assert_eq!(picked.port, 8095);
        let taken = pick_found(
            std::slice::from_ref(&found),
            std::slice::from_ref(&k2),
            None,
            false,
        );
        assert!(taken.unwrap_err().message.contains("not added yet"));
        assert!(pick_found(std::slice::from_ref(&found), &[k2], None, true).is_ok());
    }

    /// No connection exists under `cargo test`, so a LiteLLM backend is refused also without
    /// `--litellm`.
    #[test]
    fn up_refuses_litellm_where_it_does_not_apply() {
        let Ok(catalog) = Catalog::load() else {
            return;
        };
        if catalog.backend("claude-anthropic").is_some() {
            let raw = strings(&["--backend", "claude-anthropic", "--litellm", "acme"]);
            let fail = up(&raw).expect_err("refused");
            assert_eq!(fail.code, EXIT_USAGE);
            assert!(fail.message.contains("--litellm"), "{}", fail.message);
        }
        for backend in ["claude-litellm", "opencode-litellm"] {
            if catalog.backend(backend).is_none() {
                continue;
            }
            for raw in [
                strings(&["--backend", backend]),
                strings(&["--backend", backend, "--litellm", "acme"]),
            ] {
                let fail = up(&raw).expect_err("refused");
                assert_eq!(fail.code, EXIT_USAGE, "{raw:?}: {}", fail.message);
                assert!(fail.message.contains("connection"), "{}", fail.message);
            }
        }
    }

    #[test]
    fn the_sandboxes_on_a_connection_come_from_their_kit_lists() {
        let pairs = vec![
            (
                "claude-litellm-proj".to_string(),
                strings(&[
                    "/repo/kits/claude-litellm",
                    "/state/litellm/acme/litellm-acme-claude",
                    "/repo/kits/web",
                ]),
            ),
            (
                "opencode-proj".to_string(),
                strings(&[
                    "/repo/kits/opencode-litellm",
                    "/state/litellm/acme-2/litellm-acme-2-opencode",
                ]),
            ),
            (
                "claude-anthropic-proj".to_string(),
                strings(&["/repo/kits/claude-anthropic"]),
            ),
            ("old".to_string(), Vec::new()),
        ];
        assert_eq!(users_of("acme", &pairs), strings(&["claude-litellm-proj"]));
        assert_eq!(users_of("acme-2", &pairs), strings(&["opencode-proj"]));
        assert!(users_of("beta", &pairs).is_empty());
        assert_eq!(connection_of_kits(&pairs[2].1), None);
        let fail = rm_refusal("acme", &users_of("acme", &pairs));
        assert_eq!(fail.code, EXIT_USAGE);
        for want in ["claude-litellm-proj", "--force"] {
            assert!(fail.message.contains(want), "{}", fail.message);
        }
    }

    #[test]
    fn litellm_rm_removes_the_key_only_when_one_is_stored() {
        let stored = || {
            Ok(sbx::Secrets {
                services: Vec::new(),
                custom: vec![crate::testkit::litellm_key("acme", "litellm.example.com")],
            })
        };
        assert!(rm_has_key("acme", true, stored()).unwrap());
        assert!(rm_has_key("acme", false, stored()).unwrap(), "an orphan");
        assert!(!rm_has_key("beta", true, stored()).unwrap(), "keyless");
        let none = rm_has_key("beta", false, stored()).unwrap_err();
        assert_eq!(none.code, EXIT_USAGE);
        assert!(none.message.contains("no LiteLLM connection beta"));
        for exists in [true, false] {
            let fail = rm_has_key("acme", exists, Err(anyhow::anyhow!("daemon down"))).unwrap_err();
            assert_eq!(fail.code, EXIT_SANDBOX);
            assert!(fail.message.contains("daemon down"), "{}", fail.message);
        }
    }

    #[test]
    fn litellm_ls_reports_the_key_per_connection() {
        let acme = connection("acme", "https://litellm.example.com/v1");
        let beta = connection("beta", "https://gw.example.org");
        let gamma = connection("gamma", "https://gamma.example.net");
        let row = |name: &str, host: &str| sbx::CustomSecret {
            scope: sbx::GLOBAL_SCOPE.into(),
            targets: vec![host.to_string()],
            placeholder: litellm::placeholder(name),
            masked: "sk***".into(),
            ..sbx::CustomSecret::default()
        };
        let secrets = sbx::Secrets {
            custom: vec![
                row("acme", "litellm.example.com"),
                row("beta", "other.example.org"),
            ],
            ..sbx::Secrets::default()
        };
        assert_eq!(key_stored(Some(&secrets), &acme), Some(true));
        assert_eq!(
            key_stored(Some(&secrets), &beta),
            Some(false),
            "another host"
        );
        assert_eq!(key_stored(Some(&secrets), &gamma), Some(false));
        assert_eq!(key_stored(None, &acme), None);

        let all = [acme, beta, gamma];
        let json = litellm_ls_output(&all, Some(&secrets), Some("beta"), true);
        let rows: serde_json::Value = serde_json::from_str(&json).expect("one JSON document");
        assert_eq!(rows[0]["name"], "acme");
        assert_eq!(rows[0]["url"], "https://litellm.example.com/v1");
        // The count of the list a sandbox read last: none under `cargo test`.
        assert_eq!(rows[0]["models"], 0);
        assert_eq!(rows[0]["key_stored"], true);
        assert_eq!(rows[0]["last_used"], false);
        assert_eq!(rows[1]["key_stored"], false);
        assert_eq!(rows[1]["last_used"], true);
        let unknown = litellm_ls_output(&all, None, None, true);
        let rows: serde_json::Value = serde_json::from_str(&unknown).unwrap();
        assert_eq!(rows[0]["key_stored"], serde_json::Value::Null);
        // A failed `secret ls` still prints the connections, and exits 125.
        let (out, outcome) =
            litellm_ls_report(&all, Err(anyhow::anyhow!("daemon down")), None, true);
        assert_eq!(out, unknown);
        let fail = outcome.unwrap_err();
        assert_eq!(fail.code, EXIT_SANDBOX);
        assert!(fail.message.contains("daemon down"), "{}", fail.message);
        let (_, ok) = litellm_ls_report(&all, Ok(secrets.clone()), None, true);
        assert_eq!(ok.ok(), Some(0));

        let text = litellm_ls_output(&all, Some(&secrets), Some("beta"), false);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(
            lines[0].starts_with("acme  https://litellm.example.com/v1  0 model(s)  key stored"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].ends_with("key missing  (last used)"),
            "{}",
            lines[1]
        );
        assert_eq!(litellm_ls_output(&[], None, None, true), "[]\n");
    }

    #[test]
    fn up_takes_tmpfs_volumes_as_a_switch() {
        let fail = up(&strings(&[
            "--backend",
            "claude-anthropic",
            "--tmpfs-volumes=yes",
        ]))
        .expect_err("refused");
        assert_eq!(fail.code, EXIT_USAGE);
        assert!(
            fail.message.contains("--tmpfs-volumes takes no value"),
            "{}",
            fail.message
        );
        let fail = up(&strings(&["--backend", "nope", "--tmpfs-volumes"])).expect_err("refused");
        assert_eq!(fail.code, EXIT_USAGE);
        assert!(
            fail.message.contains("no backend kit \"nope\""),
            "{}",
            fail.message
        );
        // A calling script reads the flag off the help before it passes it.
        assert!(HELP
            .lines()
            .any(|l| l.trim_start().starts_with("--tmpfs-volumes ")));
    }

    fn parse_up(raw: &[&str]) -> Args {
        Args::parse(&strings(raw), &["no-mcp", "mcp"], &[]).unwrap()
    }

    fn create_argv_for(args: &Args) -> Vec<String> {
        let static_mcp = static_mcp_for(args);
        let kit = Path::new("/kits/claude-anthropic");
        sbx::create_argv(sbx::Create {
            name: "box",
            agent: "claude-anthropic",
            agent_kit: Some(kit),
            kit_dirs: &[kit],
            workspace: Path::new("/work"),
            mounts: &[],
            clone: false,
            ports: &[],
            skills: None,
            deny_network: &[],
            static_mcp: &static_mcp,
            cpus: None,
            memory: None,
            page_size: None,
            template: None,
        })
    }

    #[test]
    fn no_mcp_passes_static_mcp_none_once() {
        for raw in [&["--no-mcp"][..], &[][..]] {
            assert_none_once(&create_argv_for(&parse_up(raw)));
        }
    }

    fn assert_none_once(argv: &[String]) {
        let at: Vec<usize> = (0..argv.len())
            .filter(|&i| argv[i] == "--static-mcp")
            .collect();
        assert_eq!(at.len(), 1, "{argv:?}");
        assert_eq!(argv[at[0] + 1], sbx::STATIC_MCP_NONE);
        assert_eq!(argv.iter().filter(|a| a.as_str() == "none").count(), 1);
    }

    #[test]
    fn mcp_keeps_the_dynamic_mode() {
        let args = parse_up(&["--mcp"]);
        assert!(static_mcp_for(&args).is_empty());
        let argv = create_argv_for(&args);
        let has_flag = argv.iter().any(|a| a == "--static-mcp");
        assert!(!has_flag, "{argv:?}");
    }

    #[test]
    fn mcp_and_no_mcp_exclude_each_other() {
        let raw = strings(&["--backend", "claude-anthropic", "--mcp", "--no-mcp"]);
        let fail = up(&raw).expect_err("refused");
        assert_eq!(fail.code, EXIT_USAGE);
        let message = &fail.message;
        assert!(message.contains("exclude each other"), "{message}");
        assert!(check_mcp_flags(&parse_up(&["--mcp"])).is_ok());
        assert!(check_mcp_flags(&parse_up(&["--no-mcp"])).is_ok());
        assert!(check_mcp_flags(&parse_up(&[])).is_ok());
    }

    #[test]
    fn no_mcp_is_a_switch() {
        let args = parse_up(&["--no-mcp", "dir"]);
        assert!(args.has("no-mcp"));
        assert_eq!(args.positional, vec!["dir".to_string()]);
        let raw = strings(&["--backend", "claude-anthropic", "--no-mcp=x"]);
        let fail = up(&raw).expect_err("refused");
        assert_eq!(fail.code, EXIT_USAGE);
        let message = &fail.message;
        assert!(message.contains("--no-mcp takes no value"), "{message}");
    }

    #[test]
    fn no_mcp_is_documented() {
        assert!(HELP.contains("\n        --no-mcp "));
        let docs = include_str!("../../docs/headless.md");
        assert!(docs.contains("`--no-mcp`"));
        assert!(HELP.contains("\n        --mcp "));
        assert!(docs.contains("`--mcp`"));
    }

    #[test]
    fn a_reused_sandbox_keeps_its_volumes_where_they_are() {
        let kits_dir = Catalog::load().unwrap().kits_dir;
        let at = |dir: &Path, kit: &str| dir.join(kit).display().to_string();
        let disk = vec![at(&kits_dir, "claude-anthropic"), at(&kits_dir, "host-npm")];
        let ram = vec![
            at(&tmpfs::kits_dir(), "claude-anthropic"),
            at(&kits_dir, "jdk25"),
        ];
        let none = vec![at(&kits_dir, "codex-openai")];
        let refused = volumes_refusal("box", &disk, true).unwrap();
        assert!(
            refused.contains("box exists with its kit volumes on disk, not in RAM"),
            "{refused}"
        );
        assert_eq!(volumes_refusal("box", &disk, false), None);
        assert_eq!(volumes_refusal("box", &ram, true), None);
        let refused = volumes_refusal("box", &ram, false).unwrap();
        assert!(
            refused.contains("in RAM; pass --tmpfs-volumes"),
            "{refused}"
        );
        for want_ram in [true, false] {
            assert_eq!(volumes_refusal("box", &none, want_ram), None);
        }
    }

    #[test]
    fn adding_addons_on_reuse_renames_only_a_generated_label() {
        let catalog = Catalog::load().unwrap();
        let kits = strings(&["/r/kits/claude-anthropic", "/r/kits/rtk"]);
        let jdk = catalog.addon("jdk25").unwrap();
        let generated = |addons: &[&str]| {
            model::auto_label(
                &catalog,
                "claude-anthropic",
                Some("/login"),
                &strings(addons),
            )
        };
        let label = |current: &str| {
            label_after_add(
                &catalog,
                Some(current),
                "claude-anthropic",
                Some("/login"),
                &kits,
                &[jdk],
            )
        };
        assert_eq!(
            label(&generated(&["rtk"])),
            Some(generated(&["rtk", "jdk25"]))
        );
        assert_eq!(label("nightly"), None);
    }

    #[test]
    fn a_reused_sandbox_lacks_the_addons_no_kit_dir_is_named_after() {
        let wanted = strings(&["jdk25", "rtk"]);
        let kits = strings(&["/r/kits/claude-anthropic", "/r/kits/rtk"]);
        assert_eq!(missing_addons(&wanted, &kits), ["jdk25"]);
        let ram = strings(&["/s/aisbx/tmpfs/claude-anthropic", "/s/aisbx/tmpfs/host-npm"]);
        assert!(missing_addons(&strings(&["host-npm"]), &ram).is_empty());
        let twice = strings(&["statusline", "jdk25", "statusline"]);
        assert_eq!(missing_addons(&twice, &kits), ["statusline", "jdk25"]);
        let extra = strings(&["/r/kits/codex-openai", "/r/kits/rtk", "/r/kits/jdk25"]);
        assert!(missing_addons(&strings(&["jdk25"]), &extra).is_empty());
        assert!(missing_addons(&[], &kits).is_empty());
        assert_eq!(missing_addons(&strings(&["rtk"]), &[]), ["rtk"]);
    }

    #[test]
    fn a_kit_set_at_creation_is_not_added_to_a_reused_sandbox() {
        let catalog = Catalog::load().unwrap();
        let addon = |name: &str| catalog.addon(name).unwrap();
        for kit in ["jdk25", "rtk", "statusline"] {
            assert_eq!(create_time_refusal("box", &[addon(kit)]), None, "{kit}");
        }
        assert_eq!(create_time_refusal("box", &[]), None);
        let missing = [addon("jdk25"), addon("host-gradle"), addon("host-npm")];
        let refused = create_time_refusal("box", &missing).unwrap();
        assert_eq!(
            refused,
            format!(
                "a sandbox named box exists without host-gradle ({} — set when a sandbox is \
                 created), host-npm ({} — set when a sandbox is created); `aisbx rm box`, then \
                 `aisbx up` again",
                addon("host-gradle").create_time_reason().unwrap(),
                addon("host-npm").create_time_reason().unwrap()
            )
        );
        assert!(refused.contains("(extra workspaces"), "{refused}");
        assert!(refused.contains("(volumes"), "{refused}");
        assert!(!refused.contains("jdk25"), "{refused}");
    }

    #[test]
    fn nothing_missing_adds_nothing() {
        assert!(add_addons("box", &[], false, false).is_ok());
    }

    #[test]
    fn a_failed_kit_add_names_the_kit_and_what_went_in_before() {
        assert_eq!(
            add_failure("box", "jdk25", &[], "sbx kit add failed (exit status: 1)"),
            "could not add jdk25 to box (sbx kit add failed (exit status: 1)); no kit was added"
        );
        assert_eq!(
            add_failure(
                "box",
                "statusline",
                &["jdk25", "rtk"],
                "could not run sbx: gone"
            ),
            "could not add statusline to box (could not run sbx: gone); added before it: jdk25, \
             rtk"
        );
    }

    #[test]
    fn up_says_which_kits_it_moved_to_ram() {
        let kits_dir = Catalog::load().unwrap().kits_dir;
        let dirs: Vec<PathBuf> = ["claude-anthropic", "jdk25", "host-npm"]
            .iter()
            .map(|k| kits_dir.join(k))
            .collect();
        let copies = tmpfs::copies(&dirs).unwrap();
        assert_eq!(
            copies,
            [
                tmpfs::kits_dir().join("claude-anthropic"),
                dirs[1].clone(),
                tmpfs::kits_dir().join("host-npm")
            ]
        );
        let note = ram_note(&dirs, &copies);
        assert!(
            note.starts_with("volumes in RAM: claude-anthropic, host-npm (copies in "),
            "{note}"
        );
        let codex = vec![kits_dir.join("codex-openai")];
        assert_eq!(
            ram_note(&codex, &tmpfs::copies(&codex).unwrap()),
            "no kit here keeps a volume on disk: nothing to move to RAM"
        );
    }
}
