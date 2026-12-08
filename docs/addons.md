# Stackable kits

[← Back to the README](../README.md)

Addons are kits that you stack onto any backend: build tools, host caches, web access, token savers and a status line.

Add an addon in one of these ways:

- Tick it in the create wizard (`n`). A new Claude Code sandbox has the status line ticked already, under *More
  options*.
- Press `e` on a sandbox. `jdk25`, `rtk`, `statusline` and `swiftlint` join a running sandbox.
- All other addons join only at creation or with a rebuild, because they have network rules or host folders. See
  [Names, kits and rebuilds](sandboxes.md#names-kits-and-rebuilds).

The wizard lists the host-folder kits first, under *Host caches*: `host-gradle`, `host-gradle-properties`, `host-maven`, `host-npm`
and `host-pip`. A kit that finds no folder on this host is greyed out and shows what it looked for.

## JDK / Java projects

`jdk25` adds Eclipse Temurin 25 in `/opt/jdk-25` and sets `JAVA_HOME`.

### Build egress for Gradle and Maven

Under `deny-all`, `./gradlew` and Maven need `services.gradle.org` and `repo.maven.apache.org`. Do one of these:

- Add both hosts to the kit's run-time allow-list. The kit then joins only at creation.
- Use [`host-gradle` / `host-maven`](#host-mavengradle-caches-read-only) for warm builds with no egress.

Under `balanced`, both hosts are reachable.

### Add another JDK version

A project that needs another JDK keeps it as [one of your own kits](kits.md#your-own-kits):

1. Copy `kits/jdk25/` into your kit folder as `jdk<ver>/`.
2. Rename its two files.
3. Update the tag, the SHA256s, the `/opt/jdk-<ver>` and `JAVA_HOME` paths and the marker.

Use one JDK per sandbox: sbx refuses two kits that set `JAVA_HOME` to different values.

## Rust projects

`rust` adds Rust 1.100.1: rustc, cargo, the standard library, clippy and rustfmt.

- Build output goes to `/home/agent/.cache/cargo-target`, not to the workspace's `target/`.
- The kit opens no registry. Crates come from a registry the sandbox reaches, or offline from
  [`pkg-cache`](#prepared-package-caches-npm-pip-uv--headless).

### Move to a new Rust release

Update the version, the dist date and the ten SHA256s. Take them from
`https://static.rust-lang.org/dist/channel-rust-stable.toml` (each component's `hash`).

## SwiftLint (Swift projects)

`swiftlint` adds SwiftLint 0.65.1, the static Linux build, as `swiftlint`. It lints Swift code in the sandbox
without Xcode or a Swift toolchain.

- `swiftlint lint --strict` reads the project's `.swiftlint.yml` as on macOS.
- Rules that need SourceKit are skipped with a warning, for example `statement_position` and
  `vertical_whitespace_opening_braces`. Keep a macOS lint job in CI for them.
- The kit opens no network. It builds and tests nothing: Xcode runs only on macOS.

### Move to a new SwiftLint release

Update the version and the two SHA256s. Take them from the release page,
`https://github.com/realm/SwiftLint/releases` (the `swiftlint_linux_amd64.zip` and `swiftlint_linux_arm64.zip`
digests).

## RTK token reducer

[RTK](https://github.com/rtk-ai/rtk) compresses dev-command output (`git status`, `cargo test`, `grep` and more) for
60-90% fewer tokens. It works in Claude Code and OpenCode, fully locally, with telemetry off.

- RTK rewrites Bash commands. The built-in `Read`, `Grep` and `Glob` tools bypass it: use `rtk read`, `rtk grep` and
  `rtk find` there.
- Press `e` to add it to a running sandbox. This takes about 45 s.

## Ponytail (lazy senior dev)

[Ponytail](https://github.com/DietrichGebert/ponytail) (MIT) is a prompt with plugins for Claude Code and OpenCode.
It gives a "lazy senior dev" mode (`full` by default) and the commands `/ponytail [lite|full|ultra|off]`,
`/ponytail-review`, `/ponytail-audit`, `/ponytail-debt`, `/ponytail-gain` and `/ponytail-help`. Codex and Antigravity
are not wired.

- **The Claude Code plugin is not pinned:** each create or rebuild installs upstream's current GitHub version.
- The OpenCode plugin is pinned to 5.3.3. To bump it, change the version and the sha256 together in the Dockerfile.

### What Ponytail does not touch

Ponytail adds no status line, writes none of the sandbox-managed files and sends no telemetry. A failed step never
fails a create.

## Headroom (context compression proxy, unmeasured)

[headroom](https://pypi.org/project/headroom-ai/) is a local proxy that compresses what the agent sends to the model.
Its savings are **not measured**: treat it as an experiment. Tick *headroom* in the wizard, or rebuild with it.

### What the kit runs

On every start the kit runs `headroom proxy` on `127.0.0.1:8787`, loopback only, and restarts it when it exits.

### Claude Code only

Only Claude Code sends its requests through the proxy. The proxy forwards them to the backend's own upstream, and sbx
still adds the credential. On OpenCode, Codex and Antigravity the proxy runs idle.

### Limits of headroom

- **While the proxy is down, Claude Code's requests fail.** The first request after a start can come before the
  proxy listens, and a hung proxy is not restarted.
- A custom base URL can cost Claude Code `/remote-control`, the 1M context window and on-demand tool loading.
- The running proxy asks for `huggingface.co`, `raw.githubusercontent.com` and `mobile.events.data.microsoft.com`.
  Under `deny-all` each waits for approval; press `y` to dismiss it.
- **The proxy log `~/.headroom/proxy.out` can hold prompt text.** A rebuild clears it.
- `rtk` shrinks command output, headroom the whole request. Measure on your own sessions whether either saves anything.

## Web access (WebSearch + WebFetch)

`web` allows every host, so that the agent's fetch tools can read web pages. Add it only to a sandbox whose agent must
read the web.

- **WebFetch** (Claude Code) and **webfetch** (OpenCode) fetch from inside the sandbox and need `web`.
- **WebSearch** (Claude Code) runs on the model's side. It works on the subscription backends, and on a gateway only
  if your LiteLLM forwards the `web_search` tool.
- OpenCode's **websearch** asks for a search provider on its first search, and needs `web` to reach it.
- A connection's key still goes only to its own host.

> **`web` opens a channel that a confused or malicious agent can use to send your data out.** Limit it with
> [`WebFetch(domain:…)` permission rules](https://code.claude.com/docs/en/permissions#webfetch) or
> [Blocked hosts](network.md#blocked-hosts).

## Host Maven/Gradle caches (read-only)

`host-gradle` and `host-maven` let a sandbox use the dependencies and wrapper distributions your host already has.
Warm builds then need no egress. Tick the kit your projects use. It mounts these host folders read-only, if they
exist:

| Kit | Folders |
| --- | --- |
| `host-gradle` | `~/.gradle/caches`, `~/.gradle/wrapper/dists` |
| `host-maven` | `~/.m2/repository`, `~/.m2/wrapper/dists` |

On a Windows host sbx mounts them at `/c/Users/<user>/…` (the drive letter in lower case); the kits find them
there too. New artifacts go into the sandbox's own caches.

### Why read-only, and only the caches

Read-only, so the agent cannot change artifacts that your later host builds use. Only the cache folders, because
`gradle.properties` and `settings.xml` often hold credentials. The one exception is the opt-in
[`host-gradle-properties`](#host-gradle-properties-file) addon.

### The helper command of `host-gradle`

With `host-gradle`, a small helper command is on the sandbox's `PATH`. It prints `dummy-token` and exits 0 for any
arguments, so Gradle plugins that ask for a token do not fail offline. It is a link, made at every start, into
`/usr/local/bin` or else `~/.local/bin`. When the folder is not on the `PATH` that non-interactive commands get, one
line in `/etc/sandbox-persistent.sh` adds it, so the agent's shell commands find the helper too.

The helper never hides a command of the same name that you or a kit installed. At each start, the start looks for
such a command on the `PATH` of a non-interactive shell, of a login shell and of an interactive shell, so a folder that
`/etc/profile.d/`, `~/.profile` or `~/.bashrc` adds counts too. When it finds one, the start makes no link, and it
removes the helper's link and line from an earlier start. A command that you install while the sandbox runs takes over
at the next start. A shell that already finds such a command does not add the helper's folder.

### Limits of the Maven and Gradle caches

- A hit needs the same repository URL on host and sandbox, and the same wrapper `distributionUrl`.
- Run `./gradlew` once on the host: wrapper folders that IntelliJ made do not match.
- The mounts are fixed at creation. To add a kit later, rebuild.

## Host Gradle properties file

`host-gradle-properties` is off by default and has its own row among the host kits: *Gradle properties file (may
contain secrets!)*. Ticked, it puts the host's `~/.gradle/gradle.properties` into the sandbox's `~/.gradle`, so
Gradle finds the repository settings you use on the host.

> **Beware: this file may contain secrets!** Everything in the sandbox can read the copy, so tick the addon only
> for a sandbox you trust with them. The hook never prints the content. On Windows, aisbx sets no access rights of
> its own on the copy: it gets those the state folder passes on, so keep that folder private to your account.
>
> Two risks are accepted and not guarded: two aisbx processes that run at the same moment (one create without the
> addon, one with it) can race, as there is no lock between processes; and an interruption between the two renames
> in the sandbox's start hook leaves the copy in place, no longer refreshed, which keeps the file and fails safe.

How it works: `sbx` mounts folders only. When a create, a rebuild or `aisbx up` really runs, aisbx copies the host file
to `<state folder>/aisbx-gradle-properties/gradle.properties` (folder 0700, file 0600; a symlink is read through) and
mounts that folder read-only. At every start, the sandbox copies the file to `~/.gradle/gradle.properties` (0600).

- The file on the host is the authority at the moment of copying. A later edit on the host reaches an existing sandbox
  when you rebuild it or run `aisbx up` for it again, and the sandbox copies it at its next start. A confirmation that
  you cancel copies nothing. If the host file is gone, `aisbx up` and the next create or rebuild remove the copy.
- `aisbx up` for an existing sandbox copies again when the sandbox has the addon, with or without `--kit`.
- The copy folder is mounted whenever the addon is on, also while the host file is missing, so a file that appears on
  the host later reaches the sandbox the same way.
- The copy folder is shared by every sandbox that has the addon: refreshing it for one sandbox changes what the others
  copy at their next start.
- aisbx refuses to copy, and starts no create or rebuild that would copy, when the state folder is not an absolute
  path or has a `:` or `,` in it (a Windows drive letter aside). It also refuses when a mount of any sandbox,
  its workspace, an extra folder or one added with `sbx mount` (also one a rebuild adds back), overlaps the copy's
  folder in either direction (it holds the folder, or lies inside it): a sandbox without the addon would see the copy.
  The one exception is the addon's own read-only mount of the folder on a sandbox that has the addon. A mount that
  cannot be resolved is refused too, naming the sandbox; if it is the addon's own folder that is gone, rebuild that
  sandbox. aisbx reads the current mounts from `sbx` first, and copies nothing when it cannot (`aisbx up` exits
  125). Set `XDG_STATE_HOME` to a folder outside them. For an existing sandbox, `aisbx up` only warns.
- A new sandbox without the addon is refused when its workspace or an extra folder holds a copy an earlier sandbox
  left in the state folder.
- A rebuild adds the copy's mount when you confirm, together with the copy. A sandbox without a host folder
  (mountless) cannot take the addon: its read-only mount needs a workspace, so the kits editor refuses.
- Each new sandbox needs a fresh tick: the create form never remembers this addon from the last create.
- A file the agent edited in the sandbox stays: it is replaced only while it is still the copy the hook made.
- Without the file on the host, the row is greyed out, and the sandbox starts as usual.
- Nothing else in `~/.gradle` is copied.
- The copy is the host's file as it is. A key that names a host path, such as `org.gradle.java.home`, or a proxy of
  the host, such as `systemProp.https.proxyHost`, applies in the sandbox too and can make its Gradle builds fail there.

## Host npm/pip/uv caches (read-only)

`host-npm` and `host-pip` let a sandbox use the host's npm, pip and uv caches read-only: `~/.npm/_cacache`,
`~/Library/Caches/pip` (macOS) or `~/.cache/pip` (Linux), and `~/.cache/uv`. A folder that a symlink reaches is
left out with a note.

### Why an overlay

npm, pip and uv write into their caches even on a hit. So each kit puts a writable layer over the host cache, at the
tool's default path. Writes stay in the sandbox.

### Status of the cache overlays

Each start writes `/run/host-caches/<cache>.status`: `overlay …`, `none …` or `failed <why>`. The agent can start
before this file exists: wait for it before you rely on the cache.

### Limits of the npm and pip caches

- **Only platform-neutral entries help.** A Mac's darwin builds (esbuild, rollup, macOS wheels) do not work in the
  Linux sandbox.
- A hit needs the same registry or index URL.
- `host-npm` turns audit and fund off (`npm_config_audit=false`, `npm_config_fund=false`), so `npm ci` and
  `npm install` send no audit request. `npm audit` or `--audit` turns audit on again.
- pip cannot install offline. npm and uv can: `npm ci --offline`, `uv sync --offline`, `uv pip install --offline`.
- **Private packages in your caches become readable to the agent.**
- The agent cannot write to the host caches, also not as root.
- The mounts are fixed at creation. To add a kit later, rebuild.
- **They need sbx's FUSE setting on**, which is its default. With *FUSE* off (`T`), root in a new sandbox cannot
  mount, so the overlay fails and the status file says `failed`. See [FUSE](sandboxes.md#fuse-filesystems-t).

## Host skills (read-only)

**Deprecated:** import your skills into the skills store on `K` instead, and switch them on there or per sandbox on
`i` ([Shared agent skills](skills.md#quick-start), [Deprecations](deprecations.md#host-skills)). The create wizard no
longer offers this kit. A sandbox that has it keeps working; `e` removes it with a rebuild.

`host-skills` gives a sandbox your host skills from `~/.agents/skills` and `~/.claude/skills`, live and read-only, on
every backend. Unlike `sbx skills import` (`K` → `i`), nothing is copied:

- An edit to a host skill shows inside at once.
- A skill added or removed on the host shows at the next session that aisbx starts.

`aisbx up --kit host-skills` still adds it at creation, with a warning on stderr.

### When the links are made

aisbx links the skills before each session it starts (`↵`, `aisbx run`). A session started another way (`sbx run`,
`sbx exec`, SSH, an editor) can start before the links exist.

### The read-only bound

The kit links a skill only if all of it resolves inside the two read-only folders. A skill that links elsewhere is
skipped as `outside`, or as `unreachable` if its target is not mounted.

### What it never touches

The kit removes only the links it made. **A switched-on skill of the sbx store wins over a host skill of the same
name** (`clash`): switch the store copy off (`K`, or `i` for one sandbox) or remove it (`K` → `d`) to get the live
one. With `--skills readwrite`, the agent sees only the store.

### Status of the skill links

Each run writes `~/.cache/host-skills/status`: the count per folder, then the `clash`, `dup`, `outside` and
`unreachable` names.

### Limits of host skills

- **A symlinked top-level folder is not mounted.** With `~/.claude/skills -> ~/.agents/skills`, Claude Code gets no
  host skills from this kit.
- **Every host skill becomes readable to the agent**, scripts and notes included.
- The mounts are fixed at creation. To add the kit or a new skills folder later, rebuild.

## Prepared package caches (npm, pip, uv) — headless

`pkg-cache` lets a sandbox with a closed network install packages from a cache that a caller prepared for Linux. The
dashboard does not offer it; use it from [headless](headless.md):

```console
$ aisbx up --mount <dir>:ro --kit pkg-cache …
```

`<dir>` holds `npm/`, `wheels/`, `uv/` and/or `cargo/`, plus the marker file `.aisbx-pkg-cache`. At start the kit
copies it into the sandbox and sets npm, pip, uv and cargo offline. Then `npm ci`, `uv sync --frozen`,
`uv pip install -r requirements.txt` and cargo resolve with no network.

## ACP adapters (`claude-acp`, `opencode-acp`) — `aisbx step` only

An agent step of [`aisbx step`](step-protocol.md#an-agent-step-over-acp) talks to the harness over the
[Agent Client Protocol](https://agentclientprotocol.com): the caller is the ACP client, and the adapter runs in the
sandbox. The step names exactly one of these kits, the one for its backend's harness. The dashboard never offers them,
and `e` never adds them; a sandbox without one is unchanged.

- **`claude-acp`** installs `@agentclientprotocol/claude-agent-acp` 0.115.0 with its own Node 22 under
  `/usr/local/lib/aisbx/claude-acp`, without its optional packages (its own Claude Code). The launcher
  `/usr/local/bin/aisbx-acp` points it at the workload's Claude Code and speaks ACP v1. About 120 MB.
- **`opencode-acp`** installs only the launcher: it runs `opencode acp`, the ACP server built into the workload's
  OpenCode 2.x.

Both are pinned at build time, download nothing at run time, open no host, and set no permission mode or other
setting: those are the caller's, in its session. On OpenCode the backend's own config decides permissions
([why](step-protocol.md#the-permission-mode-is-the-callers-with-one-exception)).

## Status line inside the sandbox

`statusline` adds a two-line [Claude Code status line](https://code.claude.com/docs/en/statusline), so you can tell
sandboxes on one folder apart. It does nothing on OpenCode.

- The create wizard (`n`) ticks it for every new Claude Code sandbox. To create one without it, untick *Status line*
  under *More options* on the *Workspace and options* step. The next sandbox on that backend starts with the choice of
  the last one.
- Press `e` to add it to a running sandbox, or to remove it.
- `aisbx up` adds it only when you name it: `aisbx up --kit statusline`.

```text
⬢ claude-token-my-project (jdk25 rtk web) · my-project · Opus 5 (high) · ctx 45k/1M (4.5%)
Σ 37.1M (new 3.2M · sub 6.6M) · $3.41 · left: 5h 76% (in 2h14) · 7d 2% (in 4d2h)
```

Line one: the sandbox label with its addons, the directory, the model with its effort, and the context fill.

| | |
| --- | --- |
| `ctx` | how full the context window is now. It drops on compaction. Subagents are not in it |
| `Σ` | tokens over the whole session, subagents included. **new** is input + cache creation + output; the rest is cache reads, about ten times cheaper. **sub** is the subagents' share |
| `$` | Claude Code's own cost estimate |
| `left` | how much of the 5-hour and 7-day limits is left, and when each resets |

A missing value is left out, not shown as `0`. On a gateway backend line two often shows only `Σ`.

### Subagent rows

Each running subagent gets a row with its context fill, runtime, pace (`idle` after 20 s) and a sparkline:

```text
Throwaway task · ctx 15k/1M (1%) · 0:35 · ≈26k/min · ▇▃▁▂▁▁▁
```

A Claude Code mod draws these rows: the plugin `aisbx-statusline` in `/usr/local/lib/aisbx/statusline/mod`, which runs
`subagent-statusline.sh` for each row. The install hook lists that folder in `env.CLAUDE_CODE_PLUGIN_DIRS` of
`~/.claude/settings.json`, after any folders already there, and removes the kit's older `subagentStatusLine` entry,
which Claude Code deprecated. A `subagentStatusLine` of your own stays in the file, but the mod draws the rows while it
is loaded. To get the default rows back, remove the folder from `CLAUDE_CODE_PLUGIN_DIRS`. A Claude Code without mods
shows the default rows.

Claude Code reads `env` in `settings.json` over the process environment, so the hook carries the folders of a
`CLAUDE_CODE_PLUGIN_DIRS` that a kit of yours sets with `ENV` into that list: first the folders already in
`settings.json`, then your kit's, then the mod's. Each folder is listed once, so their plugins still load.

### Where the label and the kits come from

The label is the dashboard's label. A rename (`r`) shows at the next start. A sandbox started another way (`x`,
`sbx run`) shows its sbx name.

### What the kit installs

Two scripts, the mod, and their entries in `~/.claude/settings.json`. It opens no egress. The same script works on the host as
`~/.claude/statusline.sh`, without the `⬢` segment.

### Write your own status line

Start from the kit's scripts in `kits/statusline/files/statusline/`.

## Without the dashboard

Stack addons with `--kit` on `sbx run` or `sbx create`. A host-folder kit needs its folders as extra read-only
workspaces:

```console
$ sbx run --kit ./kits/statusline ./kits/claude-anthropic
$ sbx run --kit ./kits/host-gradle --kit ./kits/host-maven ./kits/claude-anthropic \
    "$PWD" ~/.gradle/caches:ro ~/.gradle/wrapper/dists:ro \
    ~/.m2/repository:ro ~/.m2/wrapper/dists:ro
$ sbx run --kit ./kits/host-npm --kit ./kits/host-pip ./kits/claude-anthropic \
    "$PWD" ~/.npm/_cacache:ro ~/Library/Caches/pip:ro ~/.cache/uv:ro
$ sbx run --kit ./kits/host-skills ./kits/claude-anthropic \
    "$PWD" ~/.agents/skills:ro ~/.claude/skills:ro
```

`aisbx up --kit headroom …` works too.
