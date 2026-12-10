# Headless use (`aisbx up`, `aisbx run`, `aisbx step`, …)

[← Back to the README](../README.md)

Drive the kits from scripts, schedulers and CI, without the dashboard: how the commands use sbx, what to prepare once,
common tasks, every option, and the exit codes.

Use the headless commands when no person sits at the dashboard: a watcher that has an agent work through files one
by one, or a nightly job. They use the same kits, connections and tokens as the dashboard.

## Quick example

Create a sandbox, run the agent once on a prompt file, read the status, and remove the sandbox:

```console
$ aisbx up --backend claude-anthropic --clone --skills off --name nightly ~/my-project
nightly
$ aisbx run nightly --prompt-file task.md --model opus --effort low --timeout 2h \
      --report run.json > result.json
$ aisbx status nightly --json
$ aisbx rm nightly
```

A headless sandbox is an ordinary row in the dashboard. Its `7 Activity` tab is a live view of a headless run.

## How headless works with sbx

The headless commands are the third front end of aisbx, beside [`aisbx`](dashboard.md) and [`aisbx-ui`](gui.md).
They use the same kits, sandbox names, LiteLLM connections and setup tokens, and each one runs plain `sbx` commands:

| Command | What runs |
| --- | --- |
| `aisbx up` | writes the connection's generated kit on a LiteLLM backend, then `sbx create` with the backend and addon kits |
| `aisbx run` | `sbx exec`: the skill links, the agent update, the prompt upload, then the agent in print mode; after the run, `sbx policy approval respond` dismisses held requests |
| `aisbx ls` | `sbx ls --json` |
| `aisbx kits` | nothing: it reads the kit folders on this computer |
| `aisbx skills` | `sbx skills ls --json`; `on` and `off` for one sandbox also `sbx ls --json`. The switches are a file in the aisbx state folder |
| `aisbx status` | `sbx ls --json`, `sbx inspect --json` and `sbx policy approval ls --json` |
| `aisbx stop` / `rm` | `sbx stop` / `sbx rm --force`; `rm --volumes` then `sbx volume ls --json` and `sbx volume rm -f` |
| `aisbx prune-volumes` | `sbx ls --json`, `sbx volume ls --json`, `sbx df --json`, then `sbx volume rm -f` for each kept volume |
| `aisbx step` | `up` with `--deny-network` and `--read-only-host`, `sbx policy ls`, `sbx policy check network` (in parallel), `sbx policy log`, the ACP adapter (`sbx exec -i`) or the checks and the commands before and after them through `sbx exec`, `sbx inspect`, then `rm` and `sbx ls` to prove the removal ([The step protocol](step-protocol.md)) |
| `aisbx kit build` | `sbx kit validate` for each kit folder a step would create from |
| `aisbx doctor` | `sbx version --json`, `sbx ls --json`, `sbx policy ls --json`, `sbx diagnose --format json`; when a check fails, `sbx daemon logs --tail 20`; the kit folders on this computer; with `--kit`, `sbx template ls --json` |

![A script runs aisbx up, which runs sbx create and prints the sandbox name. aisbx run NAME runs sbx exec for the agent update and the prompt upload, then the agent in print mode, whose output reaches the script on stdout, then dismisses held network requests. aisbx rm runs sbx rm --force.](images/headless-run.png)

- A headless sandbox is an ordinary row in the dashboard. You can open it there, start a session in it, or watch a
  run on its `7 Activity` tab.
- A sandbox made in the dashboard works with `aisbx run` too. Give its sbx name, which the dashboard shows on the
  *sbx name* line of the Overview tab.

## Before the first script: the account

`up` and `run` never ask for anything. Set up the account once in `aisbx` or `aisbx-ui`, for example by creating one
sandbox of that backend: the dashboard stores connections, tokens and sign-ins for every later `up`. Codex needs
`sbx secret set openai --oauth` on the host ([Codex](agents.md#codex)). On a host with no dashboard, add a LiteLLM
connection with `aisbx litellm add` ([Adding a connection](litellm.md#adding-a-connection)).

`up` warns on stderr when a secret the backend needs is not stored.

## Common tasks

One task on a fresh sandbox, for CI. `--tmpfs-volumes` leaves nothing on disk after `rm`:

```sh
name=$(aisbx up --backend claude-anthropic --clone --tmpfs-volumes --name "ci-$BUILD_ID" .)
aisbx run "$name" --no-update --prompt-file task.md --timeout 1h > result.json
status=$?
aisbx rm "$name"
exit $status
```

Many tasks on one sandbox. `up` is idempotent, so a script can call it every time:

```sh
name=$(aisbx up --backend claude-anthropic --clone ~/my-project)
for task in tasks/*.md; do
  aisbx run "$name" --prompt-file "$task" > "out/$(basename "$task" .md).json"
done
```

Other backends and addons: `--backend claude-litellm --litellm acme`, `--backend claude-token --token work`,
`--kit jdk25`. An exit code of 0 does not prove success: read the agent's output
([The contract and exit codes](#the-contract-and-exit-codes)).

## The commands

### `aisbx up`

`up` creates the sandbox unless it exists, and prints its name. It is idempotent, so a script can call it every time.
Give the workspace folder as the last argument: `aisbx up --backend <kit> [options] [WORKSPACE]`.

| Option | What it does |
| --- | --- |
| `--backend KIT` | the backend kit, by name (required) |
| `--kit ADDON` | stacks an addon, by name (repeatable); the deprecated `host-skills` warns on stderr ([Deprecations](deprecations.md#host-skills)) |
| `--token NAME` | the setup token, for `claude-token` |
| `--litellm NAME` | the LiteLLM connection, for a LiteLLM backend (see below) |
| `--local NAME` | the local engine, for a `*-local` backend (see below) |
| `--clone` | clone mode: the agent works on its own clone, your repo is read-only |
| `--skills MODE` | `off`, `readonly` or `readwrite`: how the sandbox mounts the [skills store](skills.md#shared-agent-skills); default the host's `skills.defaultMode`. A read-write create, by this flag or by the default, prints a warning on stderr ([Share modes](skills.md#share-modes)) |
| `--skill-on SKILL`, `--skill-off SKILL` | the sandbox's own switch for a skill of the [skills store](skills.md#switches) (repeatable; see below) |
| `--skill REPO[#SKILL]` | **deprecated**, use `--skill-on`: skills from a cached skill repo (repeatable; [Skills from skill repos](skills.md#skills-from-skill-repos-aisbx-skill), [Deprecations](deprecations.md#skill-repos)) |
| `--deny-network HOST` | keeps the sandbox off a host (repeatable; a deny beats every allow) |
| `--deny-set NAME` | denies every host of a named set at creation (repeatable): `accounts` (on by default) or `github` ([Deny sets](network.md#deny-sets)). A set that would deny a host the backend needs exits 2 and names the set, the host and the backend; an unknown name exits 2 and lists the sets. On an existing sandbox it warns on stderr and changes nothing, also for an unknown name |
| `--no-deny-set NAME` | leaves out a set that is on by default: `--no-deny-set accounts` keeps `/login`, the claude.ai connectors and Claude in Chrome reachable, as before ([`accounts-default`](deprecations.md#accounts-default)) |
| `--read-only-host HOST` | allows a plain host name on 443 for this sandbox and denies `POST`, `PUT`, `PATCH` and `DELETE` on every path of it (repeatable). Every other method, such as `GET`, `HEAD` or `OPTIONS`, still passes and can carry data in path, query and body: deny a host the sandbox does not need instead ([Read-only hosts](network.md#read-only-hosts)). A wildcard, port, path or scheme exits 2; a rule sbx refuses exits 125 naming the host. On an existing sandbox it adds only the rules it lacks |
| `--mount DIR[:ro]` | adds a host folder as an extra workspace (repeatable; see below) |
| `--cpus N`, `--memory SIZE` | default 4 and `4g`; `auto` takes sbx's own ([CPU and memory limits](sandboxes.md#cpu-and-memory-limits)) |
| `--page-size SIZE` | the memory page size of the sandbox's kernel: `4k`, `16k` or `64k`, at creation only; default the host's where sbx has that kernel, else 4k. Another value exits 2; sbx refuses a size the host cannot boot ([Memory page size](sandboxes.md#memory-page-size)) |
| `--name NAME` | the sandbox name; default the dashboard's own `<backend>-<folder>`, or the next of `-2`, `-3`, … where another sandbox has that name in other upper and lower case ([Names](sandboxes.md#names)); a `NAME` that only another case of exists exits 2 |
| `--label TEXT` | the label the dashboard shows |
| `--no-host-folders` | leaves out the host folders (see below) |
| `--folder-on DIR`, `--folder-off DIR` | the new sandbox's own switch for a folder of `aisbx folders` (repeatable; see below) |
| `--ssh-agent` | forwards the host's SSH agent (off by default) |
| `--git-readonly` | also mounts the workspace's `.git` read-only: the agent reads the history but cannot commit or change hooks |
| `--tmpfs-volumes` | keeps the kits' volumes in RAM (see below) |
| `--no-mcp` | no MCP servers and no tools to find the host's (`sbx create --static-mcp none`): the same mode as the default, and it silences the note below; applied at creation only: on an existing sandbox it warns on stderr and changes nothing |
| `--mcp` | lets the agent find and add the host's MCP servers (sbx's dynamic mode, no `--static-mcp`); with `--no-mcp` it exits 2; applied at creation only: on an existing sandbox it warns on stderr and changes nothing |

A create with neither flag prints one note on stderr that MCP is off now ([`mcp-default`](deprecations.md#mcp-default)); `--no-mcp` silences it.

A create also denies the deny set `accounts` unless `--no-deny-set accounts` is given: the account, connector and
bridge hosts below, minus those the backend needs. It prints one note on stderr about it
([`accounts-default`](deprecations.md#accounts-default)); `--deny-set accounts` silences it.

| Set | Hosts | Left out for |
| --- | --- | --- |
| `accounts` (default) | `claude.ai`, `claude.com`, `console.anthropic.com`, `mcp-proxy.anthropic.com`, `mcp-proxy-staging.anthropic.com`, `bridge.claudeusercontent.com`, `openai.com`, `chatgpt.com`, `www.chatgpt.com`, `aiplatform.googleapis.com`, `vertexai.googleapis.com` | each host the backend needs: `claude-anthropic` needs only `api.anthropic.com` and `platform.claude.com`; every other backend needs what its kit allows at run time and its connection's host (`codex-openai` keeps `openai.com` and `chatgpt.com`) |
| `github` | `github.com`, `**.github.com`, `**.githubusercontent.com`, `**.githubcopilot.com`, `ghcr.io`, `**.ghcr.io` | nothing: a conflict exits 2. The OpenCode backends do not need GitHub; they lose only release-asset downloads |

`aisbx step` passes `--no-deny-set accounts`: its `allow_hosts` and `deny_hosts` already decide its network.

When sbx refuses the create because an sbx older than 0.56.0 kept storage under the name, `up` prints a note on stderr
and creates the sandbox once more from copies of the kits that keep volumes. The sandbox keeps its name and starts
with empty storage ([Sandboxes an older sbx created](sandboxes.md#sandboxes-an-older-sbx-created)). Both `sbx create`
command lines go to stderr; stdout and the exit codes do not change.

#### `up --kit` on an existing sandbox

When the sandbox exists, `up` compares the `--kit` addons with the kits `sbx inspect` lists for it. Adding a missing
addon to it is deprecated ([`kit-add-reuse`](deprecations.md#kit-add-reuse)), because sbx deprecates `sbx kit add`:
run `aisbx rm NAME`, then `aisbx up` with every `--kit`. Until then:

- `up` prints one warning on stderr that names the replacement.
- `up` adds each missing addon with `sbx kit add`, in the order you gave them, and says so on stderr
  (*adding jdk25 to NAME*, *added jdk25 to NAME*). Each add recreates the container: it takes about a minute, and
  volumes in RAM ([`--tmpfs-volumes`](#up---tmpfs-volumes)) come back empty. The workspace, the kit volumes on disk
  and the container's own files stay.
- Some addons can only be set when a sandbox is created: those with volumes, credentials, network rules or extra
  workspaces (`host-gradle`, `host-npm`, `web`, …). When one of them is missing, `up` exits 2 before it adds
  anything, and names each such kit and `aisbx rm NAME`.
- When an `sbx kit add` fails, `up` stops, prints no name on stdout and exits 1. The message names the kit and the
  kits it added before it.
- When `up` cannot read the sandbox's kit list, it exits 125.
- Kits the sandbox has beyond `--kit` stay: `up` never removes a kit.
- With no `--kit`, or nothing missing, `up` runs no `sbx kit add`.

#### `up --skill-on` and `--skill-off`

`--skill-on SKILL` and `--skill-off SKILL` give the sandbox its own switches for skills of the skills store, as
[`aisbx skills on|off SANDBOX`](#aisbx-skills) does. Both are repeatable.

- `up` checks every name before it creates anything. A refused name, or a name given to both flags, exits 2.
- A new sandbox gets exactly these own switches. The own switches that an earlier sandbox of the same name left go,
  also when you give no flag.
- On an existing sandbox, `up` sets the given switches and keeps its other own switches.
- A name that the store does not hold yet is kept, with a note on stderr.
- When `up` cannot write the switches of a new sandbox, it warns on stderr and still prints the name. On an existing
  sandbox, it exits 1 and prints no name.

#### Extra folders

- `--mount` adds a host folder as an extra workspace at its own path. Add `:ro` to make it read-only.
- `--mount` refuses the home folder and any folder that holds it.
- `--mount` also refuses the places where credentials live (`~/.ssh`, `~/.aws`, `~/.config`, `~/.docker`, the
  keychains, …).
- Like the dashboard's create, `up` mounts the [host folders](sandboxes.md#host-folders-f-and-companionjson) of
  `aisbx folders` and the [approved](sandboxes.md#approving-the-companionjson-folders) folders of the workspace's
  `companion.json`. `--no-host-folders` leaves them out.
- While a folder of `companion.json` is neither approved nor declined, `up` exits 2 before it creates anything, prints
  nothing on stdout and one line per folder on stderr:
  `aisbx: error: <folder>: not decided; run: aisbx folders companion approve|decline --workspace <workspace> <folder>`.
  `--companion-approve DIR` and `--companion-decline DIR` (repeatable) decide one folder, `--companion-approve-all`
  and `--companion-decline-all` every one; `up` keeps these decisions like `aisbx folders companion`.

#### Approving `companion.json` folders

- `aisbx folders companion ls [--workspace DIR] [--json]` lists the folders of DIR's `companion.json` (else the
  current folder's): one line each with `approved`, `declined` or `undecided`, `read` or `write`, and the folder, tab
  separated. `--json` prints an array of `path`, `entry` (as `companion.json` writes it), `access`, `public` and
  `decision`.
- `aisbx folders companion approve|decline [--workspace DIR] FOLDER ...` decides the folders named, `--all` every
  one. A folder that `companion.json` does not name exits 2 and records nothing.
- A decision applies from the next create or rebuild. A reused sandbox (`up` on a name that exists) keeps its mounts.
- Of the `aisbx folders` list, `up` mounts each folder that is
  [on](sandboxes.md#switching-host-folders-on-and-off) for the sandbox: its own choice, else the switch for all
  sandboxes.
- `--folder-on DIR` mounts a folder of the list into the new sandbox, also when it is off for all sandboxes.
  `--folder-off DIR` leaves one out. `up` keeps these choices, also one equal to the switch for all sandboxes, so a
  dashboard rebuild mounts the same folders after `aisbx folders on` or `off`. A path that is not absolute, the same folder
  in both flags, or either flag with `--no-host-folders` exits 2 before anything is created, also for an existing
  sandbox. On a new sandbox, a folder that is not in the list exits 2 too. On an existing sandbox the flags otherwise
  warn on stderr and change nothing.
- `--mount` adds any folder to one sandbox, without the list.
- `aisbx folders add DIR` adds a folder **off**: `aisbx folders on DIR` switches it on for all sandboxes, `aisbx
  folders off DIR` off again. Changing a listed folder with `add` keeps its switch. `on` and `off` exit 1 for a folder
  that is not in the list, and 2 for a folder that is not an absolute path.
- `aisbx folders add DIR --git REPO [--subpath SUB] [--sync-every MINUTES]` clones the repo into `DIR` (missing or
  empty) and lists it as a [git folder](sandboxes.md#git-folders): `--subpath` mounts only that folder of it, and
  `--sync-every` (1 to 1440) fetches and fast-forwards it that often while the dashboard or the GUI is open. Only a
  fast-forward happens; `s` on the folder in `F` syncs it at once. A refused repo or sub-path, a `--sync-every`
  out of range, and `--subpath` or `--sync-every` without `--git` exit 2 before anything is cloned; a failed clone
  exits 1. Either leaves the folder and the list as they were. No headless command syncs a git folder.
- `aisbx folders ls` prints one line per folder: access, path, `on` or `off`, then the purpose. With `--json`, each
  entry has `path`, `access`, `purpose` and `enabled`; a git folder also has `source` with `kind`, `repo`, and
  `subpath` and `sync_minutes` where set.
- `aisbx rm` drops the sandbox's own folder choices, as the dashboard's delete does.

#### `up --litellm <name>`

`--litellm` picks the [LiteLLM connection](litellm.md#litellm-connections) on `claude-litellm`, `opencode-litellm`
and `pi-litellm`. `up` prints the connection it uses on stderr.

- Without `--litellm`, `up` takes the only connection.
- With several connections, `up` exits 2 and names them and the last used (*pick one: --litellm <name>*).
- `up` never falls back to what you last picked in the dashboard. So a script's gateway does not depend on a click.
- These exit 2: no connection, an unknown name, `--litellm` on another backend, and a reused sandbox on a different
  connection.
- A failed sbx call exits 125.

Add a connection in the dashboard (**Secrets** › **New LiteLLM connection**), or with `aisbx litellm add`
([Other headless commands](#other-headless-commands)).

#### `up --local <name>`

`--local` picks the [local engine](local.md) on `pi-local`, `claude-bare-local`, `opencode-local` and
`claude-local`, by the rules of `--litellm`: the only engine without it, exit 2 with several. `--litellm` on a local
backend exits 2. Add an engine in the dashboard's create wizard, or with `aisbx local add`. When sbx holds a key for
the engine, `up` warns on stderr: a sandbox sends the engine no key
([The key and the network](local.md#the-key-and-the-network)).

#### `up --template REF` is refused

`up` refuses `--template` with exit 2, before it makes anything. Every backend is a v3 workload, and sbx builds no
sandbox from a saved template (`sbx template save`) under a v3 workload. You do not need a template to save time:
sbx caches a workload's image after the first build.

#### `up --tmpfs-volumes`

`--tmpfs-volumes` keeps the kits' volumes in RAM. Use it when a script makes one sandbox per run under a fresh name.

Without the flag, sbx keeps a v3 sandbox's block volumes after `sbx rm` (`sandbox-volume-<hash>.img` in its volume
store). sbx keeps them for a sandbox made again under the same name from the same kit, and no sbx command deletes
them. A Claude Code workload has five volumes, about 37 MB; `host-npm` and `host-pip` add one image each.

With the flag:

- `up` builds from a copy of each kit that declares a volume, in `~/.local/state/aisbx/tmpfs/<kit>/`. The copy
  sets `tmpfs: true` on every volume and changes nothing else. sbx builds each copy once and caches it like the kit.
- The volumes are tmpfs mounts of the declared size. They are empty again after every stop; the container's own
  files stay.
- `aisbx rm` leaves no image behind.
- What the agent writes there counts against the sandbox's memory, for example Claude Code's transcripts and the
  host caches' new downloads.
- Only `up --tmpfs-volumes` reuses a sandbox made with the flag. Only `up` without the flag reuses one made without
  it. Otherwise `up` exits 2.
- The dashboard's overview shows a *volumes* row (*in RAM (tmpfs)*), and `R` rebuilds the sandbox from the copies
  again.
- The kits editor and the account form warn that a change loses the session history. The deprecated
  [`up --kit` on an existing sandbox](#up---kit-on-an-existing-sandbox) loses it too, because `sbx kit add` recreates
  the container: the volumes come back empty, the container's own files stay.

### `aisbx run`

`run NAME` runs the agent once in print mode: Claude Code, Codex, agy, Pi or OpenCode.

| Option | What it does |
| --- | --- |
| `--prompt TEXT` | the prompt |
| `--prompt-file FILE` | the prompt from a file; `-` reads stdin |
| `--model`, `--effort` | the model and the effort; on Pi `--effort` becomes `--thinking`; OpenCode refuses `--effort` (exit 2) |
| `--format json\|stream-json\|text` | the output format; default `json` |
| `--timeout DUR` | stops the agent after `DUR` (`90s`, `45m`, `4h`, `1h30m`); exit 124 |
| `--workdir DIR` | starts in `DIR` instead of the workspace root |
| `--report FILE` | writes a JSON summary of the run to `FILE` on the host ([The contract and exit codes](#the-contract-and-exit-codes)) |
| `--approvals MODE` | `dismiss` (default) or `keep`: what happens to requests held for approval ([Unattended defaults](#unattended-defaults)) |
| `--no-update` | skips the agent update |
| `--ssh-agent` | forwards the host's SSH agent (off by default) |
| `--system-prompt TEXT` | replaces the agent's system prompt (at most 64 KiB, 24 KiB on Windows, whose command line is shorter; not empty, no NUL byte) |
| `--system-prompt-file FILE` | the same, from a file on the host; `-` is refused (stdin may hold the prompt) |
| `--tools LIST` | lets the agent use only these tools, in the agent's own names (Claude Code `Read,Grep`); MCP tools stay (on Claude Code, `--strict-mcp` drops them) |
| `--no-tools` | no tools and no MCP server; on Claude Code only the servers that `-- --mcp-config …` names load |
| `--strict-mcp` | Claude Code only uses the MCP servers that `-- --mcp-config …` names |
| `--no-slash-commands` | turns Claude Code's slash commands and skills off |
| `--no-session` | the agent saves no session to resume |
| `-- ARGS` | agent arguments, after the flags `aisbx` adds |

The agent's output comes through untouched:

- On Codex, both JSON formats are its `--json` event stream.
- On Pi, both JSON formats are its `--mode json` JSONL stream, and `text` is `pi -p`'s final answer.
- On OpenCode, `run` is `opencode run`. Both JSON formats are its `--format json` JSONL event stream, and `text` is
  its default output. `--model` takes OpenCode's `provider/model` form, e.g. `litellm-<connection>/<model>`
  (`local-<engine>/<model>` on a local engine).

The context and tool options become the agent's own flags. An agent without such a flag refuses the option
with exit 2 and names the option to drop:

| Option | Claude Code | Pi | Codex, agy, OpenCode |
| --- | --- | --- | --- |
| `--system-prompt`, `--system-prompt-file` | `--system-prompt TEXT` | `--system-prompt TEXT` | refused |
| `--tools LIST` | `--tools LIST` | `--tools LIST` | refused |
| `--no-tools` | `--tools "" --strict-mcp-config` | `--no-tools` | refused |
| `--strict-mcp` | `--strict-mcp-config` | refused | refused |
| `--no-slash-commands` | `--disable-slash-commands` | refused | refused |
| `--no-session` | `--no-session-persistence` | `--no-session` | refused |

The system prompt is part of the agent's command line, so the process lists of the sandbox and of the host show it.
Keep secrets out of it. Pi reads a system prompt that names an existing file in the sandbox from that file. A lean
run on Claude Code, with the plain `sbx` equivalent being `sbx exec NAME claude -p … --tools "" --strict-mcp-config …`:

```console
$ aisbx run nightly --prompt-file task.md --model opus --effort xhigh \
      --system-prompt-file system.md --no-tools --strict-mcp --no-slash-commands --no-session > result.json
```

### `aisbx step`

`step --spec FILE --dir DIR` runs one unit of work in a fresh sandbox and removes the sandbox again, all in one
process: create with every unwanted host denied, prove the network, run a session with the agent or a list of check
commands (with the spec's fixed commands before and after it), read the proxy log, remove, report. A script calls it
once per pipeline step, reads NDJSON events from stdout while it runs, and finds the artefacts (`acp.ndjson` or
`checks.json`, `policy.json`, the proxy logs, `report.json`) in `DIR` afterwards. In an agent step the script is the
[ACP](https://agentclientprotocol.com) client: its messages go in on the step's stdin and the harness's come out on
stdout, through the adapter an ACP kit (`claude-acp`, `opencode-acp`) puts in the sandbox. A spec may also open the
whole web on 443 to a research step, with a proven deny list. `--prewarm` creates and proves only, for a later step
with the same spec. There are no protocol versions: the spec is strict, and an unknown field is exit 2.
[The step protocol](step-protocol.md) is the contract, with the spec file, the pipe, every event, the report and
the exit codes.

### `aisbx kit build`

`kit build --kit NAME… [--backend B] [--json]` builds the kit images a step with these kits and backend creates
from, or finds them built, outside any step. A step whose spec says `kits_prebuilt` then never builds: it creates
from them, or stops at once. `--backend` defaults to `claude-anthropic`. [Kit images](step-protocol.md#kit-images)
describes the output and the image key.

### `aisbx doctor`

`doctor [--json]` says what a script needs before its first `up` or `step`: the aisbx version, the sbx version and whether it is new enough, whether sbx is signed in, whether the policy has its
deny-all fallback, the user kit folders searched, every kit found or skipped, and how many steps may run at once
and run now (`step_concurrency`, see [Several steps at once](step-protocol.md#several-steps-at-once)). It
exits 0 whatever it finds; the `problems` list and `ok` say what is wrong. The JSON also keeps `step_protocol: 2`,
which is deprecated ([`step-protocol`](deprecations.md#step-protocol)): there are no step protocol versions.

`doctor --kit K[,K…] [--kit …] [--backend B]` also says, for each kit set, whether its kit images are `ready` for a
step with `kits_prebuilt`, `missing` or `stale` (built before a kit file changed). Each `--kit` is one set, its
kits separated by commas. A set that is not ready is a problem that names the `aisbx kit build` to run.

It also runs sbx's own checks, `sbx diagnose --format json`. `sbx_diagnose` in the JSON counts them (`checks`) and
lists each that warned or failed (`findings`: `id`, `status`, `message`, `hint`). Match a check by its `id`: sbx keeps
the `id` stable, while the text can change. A failed check is also in `problems`; a warning is not. The text form
prints one `sbx <status> <id>: <message>` line per finding. `sbx_diagnose` is `null` when sbx gave no answer.

When a check fails, or sbx gave no answer, `doctor` also reads the last 20 lines of sbx's daemon log
(`sbx daemon logs --tail 20`). `daemon_log` in the JSON holds them as sbx wrote them (`lines`), or why it could not
read them (`error`), and is `null` otherwise. The text form prints each line short: its time, level and message.

### `aisbx ls`, `status`, `stop`, `rm`, `prune-images` and `prune-volumes`

- `ls [--json]` lists every local sandbox in sbx's order and changes nothing. A line has five tab-separated fields:
  name, status, agent, the primary workspace (empty if none) and the label. The label is the one `aisbx up --label`
  or the dashboard stored, empty if the sandbox has none; a tab or newline inside a field becomes a space. With
  `--json` it prints one array whose elements have `name`, `status`, `agent`, `workspaces` (all of them, as sbx gives
  them) and `label` (`null` if none). With no sandbox it prints nothing, or `[]`. If sbx cannot be read it prints one
  line to stderr, nothing to stdout, and exits 125. It takes no argument.
- `status NAME [--json]` shows whether the sandbox exists and its status. It also shows whether sbx keeps it running
  (`detached`), the agent, workspaces, kits, and the requests it holds for approval. It exits 1 for an unknown
  sandbox.
- `stop NAME` stops the sandbox.
- `rm NAME [--volumes]` removes it. It never touches the workspace. sbx keeps the sandbox's
  [kit image](sandboxes.md#unused-kit-images), and its kit volumes for a new sandbox of the same name and kit.
  `--volumes` then deletes those volumes (`sbx volume rm`) and says how many on stderr. It exits 125 if sbx cannot
  list them, and 1 if sbx does not delete them; the sandbox is gone in both cases.
- `prune-images [--dry-run]` removes the kit images that no sandbox runs, then the unused base images without a tag
  that `sbx template prune` selects ([Unused kit images](sandboxes.md#unused-kit-images)). It prints one line per
  image: the size, a tab and the image's first tag or reference. The size is `unknown` where sbx cannot measure it. A
  summary goes to stderr. `--dry-run` only prints. It exits 125 and removes nothing if sbx cannot be read, or if
  `sbx df` lists no container for a sandbox. It exits 1 if a removal failed. sbx refuses `template prune` while it
  builds an image; then a warning goes to stderr, and the base images stay until the next run. Run it when no other
  script creates sandboxes: it keeps images younger than one hour, but a create can reuse an older one.
- `prune-volumes [--dry-run]` deletes the kit volumes that sbx keeps from removed sandboxes: the agents' earlier
  sessions. It prints one line per volume: the size, a tab, the volume, a tab and the sandbox name it belongs to. The
  size is `unknown` where `sbx df` does not measure it. A summary goes to stderr. `--dry-run` only prints. It exits
  125 and deletes nothing if sbx cannot be read, and 1 if a removal failed. sbx lists no volume of a sandbox that an
  sbx older than 0.56.0 created.

### `aisbx skills`

`aisbx skills` sets which skills of the [sbx skills store](skills.md#the-sbx-skills-store) each sandbox gets, as `K`
and `i` do in the dashboard. Every skill has a switch for all sandboxes, off until you switch it on. Each sandbox can
switch single skills the other way ([Switches](skills.md#switches)). A change applies at the sandbox's next start
([When the switches apply](skills.md#when-the-switches-apply)).

| Command | What it does |
| --- | --- |
| `skills ls [SANDBOX] [--json]` | lists the store's skills and their switches (see below) |
| `skills on --global SKILL...`, `skills off --global SKILL...` | switches skills on or off for all sandboxes |
| `skills on SANDBOX SKILL...`, `skills off SANDBOX SKILL...` | switches skills on or off for one sandbox: its own switches |
| `skills default SANDBOX [SKILL...]` | drops the sandbox's own switches, or only those of the named skills |
| `skills auto-update [on\|off]` | prints `on` or `off`, or sets the daily update of the store's Git skills ([Updates](skills.md#updates)) |
| `skills update [--track REPO]` | brings the skills of each repository added on `K` in step with it: new ones in, changed ones replaced, deleted ones out ([Updates](skills.md#updates)). `--track` adds REPO to them first, as `K` does after `sbx skills add REPO`: the store's skills of REPO are then recorded as its |
| `skills repo ls [--json]` | lists the repositories the update keeps in step, each `updating` or `paused` ([Repositories](skills.md#repositories)) |
| `skills repo pause REPO`, `skills repo resume REPO` | every update skips REPO, or takes it in again; its skills stay in the store |
| `skills repo rm REPO` | removes REPO's skills from the store (`sbx skills rm NAME... --force`), drops their switches and stops keeping REPO in step |

- `on`, `off` and `default` check every name first. A refused name exits 2, and nothing is written.
- `on` and `off` for one sandbox exit 125 when sbx lists no sandbox of that name. `default` also takes the name of a
  sandbox that is gone.
- A sandbox's switch that matches the switch for all sandboxes is not kept: the sandbox follows that one.
- A name that the store does not hold yet is kept, with a note on stderr. Its switch applies once the skill is in the
  store (`sbx skills add REPO`).
- After `on --global` or `off --global`, a note on stderr names the sandboxes whose own switch still differs.
- `on`, `off`, `default` and `auto-update on|off` print nothing on stdout. Their result goes to stderr.
  `auto-update` without an argument prints `on` or `off` on stdout.
- When the switches file (`store-skills.json` in the aisbx state folder) cannot be read, the command exits 1 and
  leaves the file as it is.

`skills ls` prints one line per store skill. The skills are grouped by where they came from
([Where a skill came from](skills.md#where-a-skill-came-from)): first your skills folders in the order
`sbx skills import` reads them, then the repositories by name, then the others. A line has three tab-separated
fields:

1. the skill's name;
2. its source: a skills folder such as `~/.claude/skills`, a repository such as `anthropics/skills`, or `-`;
3. `on` or `off` for all sandboxes.

With `SANDBOX`, a line has two more fields: `on` or `off` for that sandbox, then `own` where the sandbox has its own
switch (else the field is empty). The last line on stderr is `auto-update: on` or `auto-update: off`. A tab or
newline inside a field becomes a space.

With `--json`, `skills ls` prints one JSON document on stdout and nothing on stderr. `all` is the switch for all
sandboxes. `on` and `own` are there only with `SANDBOX`. `source` is `null` when aisbx does not know it. For
example, with `SANDBOX` (the real output puts each key on its own line, in alphabetical order):

```json
{
  "store": "/home/me/.local/state/sandboxes/sandboxes/agent-skills",
  "auto_update": true,
  "skills": [
    { "name": "slides", "source": { "folder": "~/.claude/skills" }, "all": false, "on": true, "own": true },
    { "name": "pdf", "source": { "repo": "anthropics/skills" }, "all": true, "on": true, "own": false },
    { "name": "notes", "source": null, "all": false, "on": false, "own": false }
  ]
}
```

If sbx cannot list the store, `skills ls` prints one line to stderr, nothing to stdout, and exits 125.

`skills update` prints one line per repository that changed, failed or is paused, for example
`anthropics/skills: new xlsx (off until you switch it on); changed docx; deleted old`,
`acme/skills: not updated: <why>` or `acme/tools: paused, not updated`. It prints nothing on stdout when nothing
changed and no repository is paused. It exits 1 when a repository
failed (the others are still updated), 125 when sbx cannot list the store, and 1 when the switches file cannot be
read. It never asks for credentials.

`skills repo ls` prints one line per repository with three tab-separated fields: the repository as it was added,
`updating` or `paused`, and the skills recorded as coming from it, joined by `,` (or `-`). The last line on stderr is
`auto-update: on` or `auto-update: off`. With `--json` it prints one JSON document on stdout and nothing on stderr:

```json
{
  "auto_update": true,
  "repos": [
    { "repo": "anthropics/skills", "paused": false, "skills": ["docx", "pdf"] },
    { "repo": "acme/tools", "paused": true, "skills": [] }
  ]
}
```

`skills repo pause`, `resume` and `rm` take one repository, written as `skills repo ls` lists it. One that is not
listed exits 2 and writes nothing. `pause` and `resume` only change `store-skills.json` and print their result on
stderr. `rm` reads the store, removes the repository's skills that the store holds and prints each removed skill
on stdout. When `sbx skills rm` fails it exits 125 and keeps the repository listed with the skills the store still
holds: run it again. It also exits 125 when sbx cannot list the store.

## The contract and exit codes

stdout carries only the agent's output (for `up`, the sandbox name). Everything aisbx and sbx have to say goes to
stderr. `run` exits with the agent's own exit code and reserves four:

| Exit | Means |
| --- | --- |
| 2 | usage error: nothing ran |
| 124 | `--timeout` hit; the agent and every process it started were stopped |
| 125 | the sandbox failed: the agent never started |
| 130 | interrupted (Ctrl-C); the agent was stopped |

An exit code of 0 does not prove the agent succeeded. Read the agent's own output: Claude Code's `is_error`, Codex's
`error` events, agy's `status`. aisbx does not interpret it.

After each run of a sandbox with a workspace, also one that exits 125, `run` compares the workspace files that host
tools may run (git hooks, `.git/config`, build files, `package.json` scripts, …) with their state before the agent
started. For each one added, changed or removed it prints a line on stderr below one header line:

```text
aisbx: NAME: files that host tools may run changed — review before opening (docs/sandboxes.md)
aisbx: NAME:   added .git/hooks/pre-commit
```

Nothing is printed when none changed or the sandbox has no host folder. stdout, `--report` and the exit code stay as
they are ([Files host tools may run](sandboxes.md#files-host-tools-may-run)).

`--report FILE` writes a JSON summary with these facts:

- the exit codes;
- whether the agent started, timed out or was interrupted;
- the duration;
- the hosts the network policy blocked during the run.

## Unattended defaults

- **No host SSH agent.** sbx forwards the SSH agent of whichever client creates, starts or joins a sandbox. So
  every sbx call a headless command makes drops `SSH_AUTH_SOCK`. `--ssh-agent` opts in.
- **No prompts.** Every sbx call that creates, starts, changes or runs something in a sandbox passes sbx's
  `--no-input`. A step that would ask a question, a Docker sign-in for example, fails at once and names the command
  to run. So a script never waits for an answer that nobody gives. The reads (`sbx ls`, `sbx inspect`) ask nothing.
- **Held requests are reported and dismissed** after the run, one stderr line each. `--approvals keep` leaves them
  for `y`. Under deny-all a blocked request does not hang the agent: it gets `403 Approval required for <host>` at
  once.
- **What no default closes** is in [What a sandbox can still reach](network.md#what-a-sandbox-can-still-reach).
- `up` warns when a secret the backend needs is not stored. It also warns when the local network policy is not
  deny-all.
- `run` updates the agent first, as `↵` does. `--no-update` skips it; use it right after `up`, because the kit's
  install hook just did the update.
- Before the update, `run` links the store skills that are on for the sandbox
  ([When the switches apply](skills.md#when-the-switches-apply)). Then, on a sandbox with the deprecated
  `host-skills`, it links the host's skills. Both steps run also with `--no-update`. A failure is one stderr line, and the run goes on.
  When `run` cannot read the switches, it says so on stderr and skips the store link: the sandbox keeps the links
  of its last start.

## Why `run` works this way

- **`run` needs no polling.** `sbx exec` without `-t` blocks until the process in the sandbox exits. It passes the
  exit code and stdout through. When sbx has to start the sandbox, its *"Sandbox … started successfully"* goes to
  stderr.
- **The agent gets a null stdin.** `sbx exec` forwards stdin even without `-i`, and Claude Code's print mode reads a
  piped stdin into the prompt.
- **`run` stops the agent inside the sandbox.** Killing the `sbx exec` client does not stop the process in the
  sandbox. So `run` records the agent's PID inside the sandbox. A timeout or Ctrl-C stops the agent's whole process
  tree there. `run` collects the tree before it kills anything, because a tool's subprocess is reparented the moment
  its parent dies. If that fails, `run` stops the sandbox.
- **The prompt travels into the sandbox as a file** (`sbx exec -i`), not as an argument. As an argument on the host,
  it would sit in the process table for the whole run, and a long one would meet Linux's 128 KiB per-argument limit.
  Claude Code, Codex, Pi and OpenCode get it as the positional after `--`, so a prompt that starts with `-` stays a
  prompt. agy's `--print` takes it as its value.

## Other headless commands

These commands manage what the dashboard manages on its own screens. Each page describes both ways.

| Command | Dashboard | Page |
| --- | --- | --- |
| `aisbx litellm ls \| add \| fetch \| rm` | **Secrets** (`S`), **Refresh models** (`L`) | [LiteLLM connections](litellm.md#adding-a-connection) |
| `aisbx local discover \| add \| ls \| fetch \| rm` | the create wizard's Engine step, **Refresh models** (`L`) | [Local inference engines](local.md#in-scripts) |
| `aisbx kits` | the create wizard's kit list | [Your own kits](kits.md#your-own-kits) |
| `aisbx folders ls \| add \| on \| off \| rm \| companion` | **Host folders** (`F`) | [Host folders](sandboxes.md#host-folders-f-and-companionjson) |
| `aisbx skills ls \| on \| off \| default \| auto-update \| update \| repo` | **Skills** (`K`), **Sandbox skills** (`i`) | [`aisbx skills`](#aisbx-skills), [Switches](skills.md#switches) |
| `aisbx skill-repo add \| rm \| ls \| fetch \| auto-update` (deprecated) | *Repo skills (deprecated)* on `K` | [Skill repositories](skills.md#skill-repositories-aisbx-skill-repo) |
| `aisbx skill add \| rm \| ls \| sync` (deprecated) | *Repo skills (deprecated)* on `i` | [Skills from skill repos](skills.md#skills-from-skill-repos-aisbx-skill) |

`aisbx skill-repo`, `aisbx skill` and `up --skill` are deprecated. They keep working and warn once per run on
stderr; stdout does not change. Put the skills into the store with `sbx skills add REPO`, then switch them with
[`aisbx skills`](#aisbx-skills) ([Deprecations](deprecations.md#skill-repos)).

`aisbx --help` prints every headless command with its options.

## Known limits

- **A label can get lost while the dashboard is open.** The registry is one file, and the dashboard rewrites it when
  it saves. So the label of a sandbox that `up` created meanwhile can be lost. This is cosmetic, like everything the
  registry holds.
