# `aisbx step`: one sandboxed step, one process

[← Back to the README](../README.md)

`aisbx step` runs one unit of work in a fresh sandbox and removes the sandbox again, in one process. A script
such as a software factory calls it once per pipeline step, reads NDJSON events from stdout while it runs, and reads
the artefacts from the run directory afterwards. The lifecycle inside is fixed; the caller chooses only parameters.

```console
$ aisbx step --spec step.json --dir runs/003-implement
```

A step is a **checks step** (fixed commands in the sandbox) or an **agent step**: a sandbox with a clean, two-way
pipe between the caller's [ACP](https://agentclientprotocol.com) client and the harness's ACP adapter. aisbx is no
ACP client. The caller opens the session, prompts, answers and ends it; aisbx keeps the sandbox, the network, the
proof, the fixed commands around the work, the removal, and a wire that is framed and bounded both ways.

There are no protocol versions. The spec is strict: an unknown field is a spec error (exit 2) that names it. What
aisbx 0.55.0.0 removed from the earlier protocols 1 and 2, and the caller's step, is in
[Breaking changes](deprecations.md#breaking-changes). The version itself is deprecated
([`step-protocol`](deprecations.md#step-protocol)): a spec may still carry `protocol` 1 or 2, which the step ignores
with one warning on stderr, `aisbx step --protocol` still prints `2`, and `aisbx doctor --json` still has
`step_protocol`.

## The spec file

One JSON object. Unknown fields are an error (exit 2).

| Field | Type | Meaning |
|---|---|---|
| `protocol` | int | deprecated ([`step-protocol`](deprecations.md#step-protocol)): `1` or `2` is ignored with one warning on stderr, and `report.json` repeats it; any other value is a spec error. Leave it out |
| `name` | string | sandbox name, fresh and unique; the step refuses a name that exists |
| `backend` | string | backend kit, e.g. `claude-anthropic`; its harness is the agent of an agent step |
| `token` | string | the named setup token (`aisbx up --token`): required with `claude-token`, a spec error with any other backend |
| `litellm` | string | the LiteLLM connection (`--litellm`), only with the LiteLLM backends (`claude-litellm`, `opencode-litellm`); without it the only one on the host, and with several a spec error naming them |
| `local` | string | the local engine (`--local`), only with the `*-local` backends; without it the only one on the host, the same rule |
| `kits` | [string] | addon kits; an agent step names exactly one [ACP kit](#acp-kits) here; `host-gradle-properties` copies the host's `~/.gradle/gradle.properties`, which may hold secrets, into the step's sandbox |
| `workspace` | string | host folder mounted read-write at its own path |
| `mounts` | [{`path`, `readonly`}] | extra host folders at their own paths |
| `allow_hosts` | [string] | hosts the sandbox may reach, on 443 or the port an entry names (a local engine's `localhost:11434`); everything else a kit opened is denied at create; must be empty with `"open"` |
| `probe_hosts` | [string] | hosts that must be proven unreachable |
| `read_only_hosts` | [string] | plain host names the sandbox may only download from: reachable on 443, `POST`, `PUT`, `PATCH` and `DELETE` denied; needs `network` `true` or `"open"`, and no entry may also be in `allow_hosts`, `probe_hosts` or `deny_hosts` (see [Read-only hosts](#read-only-hosts)) |
| `network` | bool or `"open"` | `true` (the default): the hosts of `allow_hosts`; `false`: no host at all, also the model API (for checks); `"open"`: every host on 443 but `deny_hosts` and the local network, see [Open network](#open-network) |
| `deny_hosts` | [string] | only with `"open"`: hosts or patterns that stay closed ([syntax](#deny_hosts)) |
| `open_probe` | string | only with `"open"`: the public `host[:port]` the proof must reach, default `example.com:443` |
| `host_ports` | [int] | only with `"open"`: ports of the host the proof finds closed on `host.docker.internal` and `localhost`, besides 443 |
| `cpus`, `memory` | int, string | optional limits |
| `work` | object | exactly one of `agent` or `checks` (below), and optionally `before`, `after` and `after_reserve_seconds` |
| `timeout_seconds` | int | timeout for the whole work: `work.before`, the session or the checks, and `work.after` together; the lifecycle around it is not counted |
| `kits_prebuilt` | bool | default `false`: the kit images must have been built with `aisbx kit build`; the step never builds one (see [Kit images](#kit-images)) |

`work.agent`: `{"stop_grace_seconds": int?}`, an agent step. `stop_grace_seconds` (default 10, at least 0) is the
[grace window](#stops-and-the-grace-window) of a stop. Nothing else: the prompt, the model, the effort, the turn
limit and every harness option belong to the ACP session, which the caller opens. `prompt_file`, `model`, `effort`,
`max_turns`, `args` and `usage_stop` are unknown fields (exit 2). An agent step needs a timeout that leaves the
session time after the reserve and the grace window: `timeout_seconds` must be more than `after_reserve_seconds`
(when there is `after`) plus `stop_grace_seconds`, or it is a spec error.

`work.checks`: `[{"workdir": string, "argv": [string], "env": {string: string}}]`, run in order with `sbx exec`,
all within the one step timeout, stdout and stderr captured up to a limit (the limit is part of the report). A
checks step must not name an ACP kit (exit 2): it would install an adapter that nothing runs.

A check's `workdir` is relative to the workspace (`""` is the workspace itself), without `..`, or an absolute host
path that is the workspace, one of `mounts`, or a folder below one of them, for example the second repository of a
session, mounted read-write. aisbx moves it to the path the sandbox sees (see
[Paths inside the sandbox](#paths-inside-the-sandbox)). Any other absolute path is a spec error. `argv` is passed as
it is: aisbx does not rewrite paths in it.

### Read-only hosts

Each entry of `read_only_hosts` is a plain host name (no wildcard, scheme, path, port or whitespace; anything else
is exit 2). The step passes each to its `aisbx up` as `--read-only-host`, which adds, for this sandbox only, an
allow of the host on 443 and a deny of `POST`, `PUT`, `PATCH` and `DELETE` on every path of it. No `--deny-network`
names a read-only host, except its port 80 when a kit also opens the host, and a kit wildcard that covers one is a
spec error, as for `allow_hosts`. A rule sbx refuses ends the step in phase `create` (exit 125).

The proof checks each read-only host reachable on 443 and unreachable on 80, and reads the deny back from `sbx policy ls`: it must be scoped
to the sandbox, active, and cover all four methods on the path `/**` of the host. Without it the proof fails (exit
4). `policy.json` lists the result as `read_only`, one `{"host", "methods", "ok"}` per host, and the hosts are part
of the proof key.

Every method but those four still passes to a read-only host, such as `GET`, `HEAD`, `OPTIONS` or `TRACE`, and a
request can carry data out in its path, its query and its body.
A read-only host stops uploads, not leaks: leave a host the step does not need out of every list, so it stays
closed, instead of making it read-only.

### Fixed commands before and after the work

`work.before` and `work.after` have the form of `work.checks` and sit next to `agent` (or `checks`). They are the
caller's deterministic checkpoints: they run whether or not the agent remembers to, and also after a timeout or a
Ctrl-C.

- **`before`** runs after *log before* and before the session, each entry in order. The first entry that exits other
  than 0 ends it: the adapter never starts, `after` does not run, and the step ends in phase `work` with exit `1`,
  `work.started: false`, and an `error` that names the entry. A `before` entry that runs into the timeout ends the
  step the same way with exit `124`, a Ctrl-C with exit `130`.
- **`after`** runs once the session has ended, whatever ended it: the caller, the adapter, the timeout, a Ctrl-C (the
  first one). It does not run if the adapter's `sbx exec` could not be started. **Every entry runs**, in order, whatever the entries
  before it exited; only the deadline or a Ctrl-C during `after` ends it early. The deadline stops the running entry
  (`timed_out: true`) and skips the rest; a Ctrl-C during `after` stops the running entry and skips the rest. The
  presses before `after` started (the one that stopped the work, and the one that skipped the grace window) do not
  count. An entry that did not run is missing from `work.after`.
- **`after` never changes the outcome.** `ok`, `exit`, `phase` and `error` are what the work made them; the caller
  judges `work.after`. The `after` phase event says `fail` when an entry failed.
- **Time.** `timeout_seconds` covers `before`, the session and `after` together, so a step never runs longer than it
  says. `work.after_reserve_seconds` (default 60, only with `after`, less than `timeout_seconds`) is kept back for
  `after`: the session's [grace window](#stops-and-the-grace-window) ends `after_reserve_seconds` before the deadline,
  and `after` has the rest, at least the reserve. Time that `before` takes is taken from the session, not from the
  reserve. A step without `after` keeps nothing back. Stopping an adapter that does not end in the window takes up to
  20 s (five for the TERM, fifteen for `sbx exec` to end), and that comes out of the reserve.
- **Network.** `before` and `after` run in the same sandbox with the same network policy as the agent; the step
  opens nothing for them. `after` should need no network; what it does is the caller's argv.
- **Checks steps** may carry `before` and `after` too; there "the session" reads as "the checks", and `after` runs
  once at least one check ran.
- **Pre-warming** never runs either: `before` runs only in the continued step.

### User, home and paths

`before`, `after`, the checks and the adapter all run with `sbx exec` as the sandbox's user `agent` (uid 1000,
groups `agent`, `sudo` and `docker`) with `HOME=/home/agent`. A file that `before` writes under `/home/agent` (a
Maven `~/.m2/settings.xml`, say) is there for the agent. Measured with the `claude-anthropic` image. They keep the
umask of `sbx exec`: aisbx makes only its own run folder in the sandbox private, not the files they write.

#### Paths inside the sandbox

sbx mounts the workspace and every entry of `mounts` into the sandbox. On macOS and Linux each is mounted at its host
path, after aisbx resolves symbolic links: on macOS a workspace given as `/tmp/ws` is `/private/tmp/ws` inside, and
a check's `pwd` prints that. A caller that builds argv with absolute paths (a `cp` from a read-only mount into the
workspace, with `{workspace}` replaced) uses the resolved host path, for example from `realpath`. The same holds for
the `cwd` of the caller's ACP `session/new`.

On a Windows host sbx mounts a drive path at the drive letter in lower case, as the first folder, with `/`:
`C:\Users\me\w` is `/c/Users/me/w` inside, `D:\second` is `/d/second` (aisbx resolves the path first and drops a
`\\?\` prefix). A caller computes the path before the run with that rule, the one `sbx::sandbox_path` implements,
and replaces `{workspace}` with it. The step moves every `workdir` the same way itself. This rule comes from sbx's
mounts and the Windows runs of `aisbx step` checks; it has not been measured live on Windows here.

Whatever the host, the step reads where sbx put each folder from `sbx inspect` and reports it as `sandbox_paths`: the
measured confirmation of the path the caller computed. Where `sbx inspect` names a folder, its answer wins over the
rule.

### Kit images

sbx builds one image per kit folder, `sbx-kit-src:<kit>-<digest of the folder's content>`, the first time a create
needs it. The create then stacks these images into the sandbox's image, `sandbox-kit-assembled:<hash>`. The build
is the part that downloads (apt, installers) and can take minutes or fail with the network; stacking only reads
images that exist. A step that must not build checks first, and the images are built before, by:

```console
$ aisbx kit build --kit claude-acp --kit jdk25 --json      # once per kit set, and again after a kit changes
```

`aisbx kit build --kit NAME… [--backend B] [--json]` runs `sbx kit validate` on every kit folder that a step with
`"backend": B` and `"kits": [NAME…]` creates from: the backend's folder (the copy with its volumes in RAM, which
the step's create uses), then each kit's. sbx builds the images that are missing and finds the others. `--backend`
defaults to `claude-anthropic`; `--kit` repeats, or names several kits separated by commas, in any order. sbx's
progress goes to stderr, the result to stdout. Exit `0` once every image is there, `2` for an unknown kit or
backend, `125` when sbx could not build.

`--json` prints one object (this is `tests/step/kit-build.json`, from a real run):

```json
{
  "backend": "claude-anthropic",
  "images": [
    {
      "dir": "/private/tmp/sf-step-state/aisbx/tmpfs/claude-anthropic",
      "image": "sbx-kit-src:claude-anthropic-af90cd7af0ea",
      "kit": "claude-anthropic",
      "status": "cached"
    },
    {
      "dir": "/private/tmp/sf-step-kits/sfprobe",
      "image": "sbx-kit-src:sfprobe-b0ad549edac6",
      "kit": "sfprobe",
      "status": "built"
    }
  ],
  "key": "9b566ffa0a815e81",
  "kits": [
    "sfprobe"
  ],
  "sbx_version": "v0.51.0",
  "status": "built"
}
```

| Field | Meaning |
|---|---|
| `key` | the image key, what a step with this backend and these kits looks up (below) |
| `backend`, `kits` | the kit set, the kits sorted |
| `status` | `built` if sbx built any of the images now, else `cached` |
| `images` | one per kit folder, in the order the create passes them: `kit`, `dir` (the folder sbx built from), `image` (the tag in sbx's image store) and `status` (`built` or `cached`) |
| `sbx_version` | the sbx that built them |

Without `--json` it prints one line per image (kit, image, status, separated by tabs), then `key <key>: built` or
`cached`.

**The image key** is 16 hex digits of a SHA-256 over the backend, the sorted kit names, every file of every kit
folder (its path in the folder, whether it is executable, a SHA-256 of its content) and the sbx version. The order of
`kits` does not change it; any change to a kit file does, and so does another sbx. `kit build` records the images it
got under the key, in `<state>/kit-images/<key>.json` (`~/.local/state/aisbx/kit-images/` by default), written to a
temporary file and renamed.

**`"kits_prebuilt": true`** makes the create phase begin with a lookup: the step computes the key, reads the record
and checks with `sbx template ls --json` that every image in it is still in sbx's store (an `sbx` event each for
`sbx version --json` and `sbx template ls --json`). If the record or an image is missing, because `kit build` never
ran for this set, a kit file changed since, sbx was updated or the image was removed, the step stops before
anything is created or built: phase `create`, exit `125`, `error_kind: "kit_image"` and

```text
kit image not built: <backend>, <kits>; run aisbx kit build --backend <backend> --kit <kit> …
```

as the `error`. No sandbox exists then, so there is no `remove` phase. When every image is there the create runs
as without the flag, and sbx reports each kit image `cached`.

- **What stays in the create.** The sandbox's image, stacked from the kit images, also depends on where the kit
  folders are (sbx's own key), so the first create of a set makes it, without a download: 3.1 s measured. The kits'
  install commands, such as the Claude Code update of `claude-anthropic`, run at every create; they are no image.
- **Combined kit sets.** Build exactly the `kits` of the spec that will run, the ACP kit among them. A caller that
  adds a target's kits to an agent's kits (a factory's `prepare_kits`, say) calls `kit build` with the combined set;
  each set has its own key, and the kits the sets share are built once.
- **Backends with generated kits** (on a LiteLLM or local connection, and `claude-token`) get kits made per sandbox,
  which no build ahead covers: `kits_prebuilt` with them is a spec error (exit 2), and `kit build` refuses them.
- **Pre-warming** looks the images up in the pre-warm's create; the continued step creates nothing and does not
  look again.
- **`aisbx doctor --json --kit K[,K…] [--kit …] [--backend B]`** lists each set (one per `--kit`) as
  `kit_images: [{"backend", "kits", "key", "state", "error"}]`, with `state` `ready`, `missing` (never built, or an
  image is gone) or `stale` (built under another key: a kit file or sbx changed since). Each set that is not ready
  adds a problem naming the `aisbx kit build` to run.
- Without `kits_prebuilt` a step creates as it always did, and sbx builds what it lacks.

### Open network

A research step may read the whole web while it sees no repository code and holds no secrets. `"network": "open"`
opens every host on TCP 443 to its sandbox, keeps what the caller names closed, and proves both:

```json
{"name": "research-1", "backend": "claude-anthropic", "kits": ["claude-acp"], "workspace": "/w/notes",
 "network": "open", "deny_hosts": ["github.com", "api.github.com", "*.githubusercontent.com", "git.example.org"],
 "work": {"agent": {}},
 "timeout_seconds": 900}
```

- **Rules.** The create denies, for this sandbox only: every `deny_hosts` entry, port 80 of every host (`**:80`),
  the host (`localhost`, `host.docker.internal`), loopback, the RFC 1918 blocks, link-local with the cloud metadata
  address (`169.254.0.0/16`), `0.0.0.0/8` and the IPv6 loopback, unique-local and link-local blocks. After the
  create the step adds one allow, `**:443`, scoped to the sandbox (`sbx policy allow network --sandbox <name>
  '**:443'`, an `sbx` event). A deny beats every allow, so the denies hold against it, against the `web` kit and
  against a global rule. The kits' own hosts stay as they are, the backend's model hosts among them. UDP stays
  closed: the allow is TCP only.
- **No `web` kit.** The step adds no kit, so the image and its [key](#kit-images) are those of the same kits closed,
  and `kits_prebuilt` works the same. A spec may name `web` itself; it changes nothing the proof checks.
- **The spec.** `allow_hosts` must be empty (exit 2 otherwise). `deny_hosts`, `open_probe` and `host_ports` need
  `"open"`. A backend whose kit opens the host or the local network (a local inference engine's `localhost:<port>`)
  cannot run open: exit 2. Such a backend runs with `network: true` and the engine in `allow_hosts`.
- **The proof** (phase `prove`, exit 4 if any part fails), every probe with `sbx policy check network`:
  - the positive probe, `open_probe` (default `example.com:443`), reachable; its port 80 and UDP not;
  - each `deny_hosts` entry not, on its port or 443 (a pattern is probed as `aisbx-probe.<domain>`), and each of
    `probe_hosts` on 443;
  - `host.docker.internal` and `localhost` on 443 and on each of `host_ports` not;
  - `127.0.0.1`, `10.0.0.1`, `172.16.0.1` and `192.168.0.1` on 443, `169.254.169.254` on 80 and 443 not;
  - UDP to `1.1.1.1:53` not;
  - **credentials:** no credential of the kits goes to a wildcard. The step reads the domains each kit's
    `credential@1` injects into, and the same services' domains in sbx's bindings file (`~/.config/sbx/
    credentials.yaml`), which a person could have widened; a domain with `*`, `?` or `[` fails the proof. This part
    is read at every step, never cached. `policy.json` lists what it found as `binding_wildcards` (`[]` when the
    proof holds), next to `network: "open"` and the create's `deny` list.
- **The report** says `network.mode: "open"`, and `network.foreign` lists every host the sandbox reached during the
  work, with its port: where the agent went, for the caller to record, not a warning. It also lists the backend's
  own hosts (`api.anthropic.com:443`, …) and `mcp-gateway.docker.internal:80`, an alias the sbx daemon manages that
  a closed agent step lists as well. `network.blocked` lists what the denies refused.
- **Web tools.** Whether the agent may fetch is the caller's, in its session; only an open step lets a fetch out.
- **Pre-warming** an open step runs the open proof (from the cache when its key holds); the continued step runs
  none. A pre-warm that fails the proof exits 4 and leaves nothing.

#### `deny_hosts`

Each entry is one of:

| Entry | Closes |
|---|---|
| `github.com` | that host, every port; not its subdomains |
| `api.github.com:443` | that host on that port only |
| `*.githubusercontent.com` | every host one label below the domain (`raw.githubusercontent.com`), not the domain itself nor two labels below |
| `**.example.com` | every host one or more labels below the domain |
| `10.1.2.3` | that IPv4 address |

The host is letters, digits, `-` and `.`, compared without regard to case; a wildcard is a whole first label, `*.` or
`**.`, followed by a domain with at least one dot. Anything else is a spec error (exit 2): a scheme or path, a `*`
elsewhere, `**` alone, `?` or `[…]`, an IPv6 address, a CIDR. To close a domain and its subdomains, name both
(`github.com` and `**.github.com`). An `open_probe` that a `deny_hosts` entry covers is a spec error too.

### Several steps at once

A caller may run several steps at the same time, each its own `aisbx step` process with its own `name`: research
steps next to each other, next to a closed step or a pre-warmed one.

- **Rules per sandbox.** Every rule a step makes is scoped to its own sandbox (`--deny-network` at create, the open
  step's `**:443`), and `sbx rm` takes them along. An open step never opens anything for another sandbox, nor does a
  closed step's deny close anything for another. A step never touches a global rule.
- **Logs per sandbox.** The step reads `sbx policy log <name>`, and keeps only entries whose `sandbox_id` is its own
  (measured: sbx already filters by name; the step checks, and says it with a `warn` event when it drops one). sbx
  keeps a name's log after its sandbox is removed, so the step also drops entries last seen before it started: a
  reused name does not bring an earlier sandbox's hosts along. So `network-before.json`, `network-after.json`,
  `network.blocked` and `network.foreign` hold the sandbox's own traffic only. A `count` can still include an
  earlier sandbox's requests to the same host; `blocked` and `foreign` judge the growth between the two logs, so
  they are not affected.
- **The proof cache.** The proof key leaves the sandbox name out (a rule scoped to `sandbox:<name>` counts as
  `sandbox`), so steps with the same spec but another name share one proof. It takes in the network mode,
  `deny_hosts` and every probe target, the open step's positive probe among them, so an open and a closed step, or
  open steps with other deny lists, never share one. `<state>/proofs/<key>.json` is written to a temporary file of
  the writing process and renamed, so steps with the same key that prove at the same moment each write a whole file,
  and a reader never sees half of one.
- **The limit.** aisbx runs at most **8** steps at once on a machine, or what `AISBX_STEP_MAX_CONCURRENT` says (a
  whole number, at least 1). sbx itself has no such limit. Each step holds a slot, a locked file
  `<state>/step-slots/<n>.lock`, from the start of phase `refuse` until its process ends; a crash frees it. A
  pre-warmed sandbox holds none while it waits, and its continued step takes one again. A step that finds every slot
  held is refused first thing, before anything is looked up or created: phase `refuse`, **exit 5**,
  `error_kind: "concurrency"`, an `error` that names the variable. The caller waits and starts the same step again.
  `--prewarm` is refused the same way.
- **`aisbx doctor --json`** carries the limit as `step_concurrency.max`, with `running` (the slots held now),
  `variable` and `exit` (5):

  ```json
  "step_concurrency": {"exit": 5, "max": 8, "running": 2, "variable": "AISBX_STEP_MAX_CONCURRENT"}
  ```

  A value of `AISBX_STEP_MAX_CONCURRENT` that is not a whole number of at least 1 is a problem there, `max` is
  `null`, and every step refuses with exit 3.

## An agent step over ACP

The caller is the ACP client. It sends `initialize`, `session/new`, its prompts, its answers and its cancels, and
ends the session; aisbx forwards them to the harness's ACP adapter in the sandbox and forwards everything the
adapter sends back. aisbx knows no ACP method, no capability, no harness argument, model, tool or setting.

| aisbx (mechanism) | The caller (policy) |
|---|---|
| lifecycle, proof, network, `before` and `after`, removal | which session to open, with what options |
| a clean wire: framing, UTF-8, size limits, order, back-pressure | ACP: capabilities, modes, prompts, elicitation, permissions |
| the complete raw wire log and the adapter's stderr | the meaning of any message; sanitising what a person sees |
| the adapter's start and stop, the stop's grace window | who may instruct, when the session ends, usage thresholds |
| the ACP kits: the adapter, pinned, and its launcher | permission mode, workspace settings, instruction files |

The invariant "the host never executes anything an agent produced" rests on the caller's client: it must not
advertise `fs` or `terminal`, and it answers or rejects permission requests and URL elicitations itself. aisbx cannot
enforce this; it does not read the messages.

A session starts without a prompt. A one-shot step is a session with one prompt and an end. Whether the agent
worked, and how it ended, the caller judges from the wire.

### ACP kits

The harness is chosen by `backend`, as for `aisbx up`. Its adapter comes from an **ACP kit**, a headless-only mixin
that the step lists in `kits`. The backend kits do not change: a sandbox made without an ACP kit (`aisbx up`, `run`,
the dashboard) is the sandbox it was, and the dashboard never offers an ACP kit nor adds one to a live sandbox.

An ACP kit is a v3 mixin with three additions:

- **`harnesses.txt`** names the one harness it serves.
- **`acp.txt`** marks the kit as an ACP provider: one line, the adapter's name and pinned version. aisbx copies it to
  the report (`work.acp.adapter`) and reads nothing else from it.
- **`/usr/local/bin/aisbx-acp`**, the launcher the kit installs. It holds everything harness-specific: argv,
  environment, the path to the workload's harness binary. aisbx always runs `aisbx-acp` with no arguments.

The adapter is pinned and installed at build time; nothing is downloaded at run time, and the kit adds no network
rule. It uses the harness and the sign-in of the backend's workload (the credential binding, as for any session).
The kits ship no settings of their own: no managed settings, no permission mode, no hooks policy.

| Kit | Harness | Adapter (`acp.txt`) | Notes |
|---|---|---|---|
| `claude-acp` | `claude` | `@agentclientprotocol/claude-agent-acp 0.113.0`, installed with `--omit=optional` (no bundled Claude Code), on its own Node 22 | The launcher sets `CLAUDE_CODE_EXECUTABLE` to the workload's `claude` (on `PATH`, else `~/.local/bin/claude`) and `CLAUDE_AGENT_ACP_PROTOCOL=v1`. About 120 MB for Node. Serves the `claude-*` backends but `claude-bare-local` |
| `opencode-acp` | `opencode` | `opencode acp`, built into the workload's OpenCode 2.x | The launcher only execs it. Serves `opencode-local` and `opencode-litellm` |

An agent step needs exactly one ACP kit in `kits`, and its `harnesses.txt` must name the backend's harness. No ACP
kit, two of them, or one for another harness is a spec error (exit 2) that names it.

#### The permission mode is the caller's, with one exception

- **Claude Code.** The Claude workloads configure *bypass permissions* for their interactive sessions, and a
  session that `claude-agent-acp` opens starts in that mode (`modes.currentModeId: "bypassPermissions"` in the
  `session/new` answer, measured). The caller sets another one with `session/set_mode`, or with the session options
  in `_meta`; in a mode that asks, the adapter sends `session/request_permission` and the caller answers it.
- **OpenCode** decides permissions from its own config, which the OpenCode backends' generated config sets to allow
  everything. Measured with OpenCode 2.4.3: `opencode acp` sends no `session/request_permission` at all. With the
  allow rule, and also without any rule (OpenCode's default), a tool call runs; with an `ask` rule OpenCode declines
  the tool itself ("The user declined this tool call") and the prompt ends `cancelled`. So on OpenCode the
  permission mode is the backend kit's, not the caller's; moving the allow rule out would not hand it to the caller.
  The caller can still choose the session's agent with `session/set_config_option` (`mode`: `build`, or the
  read-only `plan`).

### The pipe

In the work phase aisbx starts `aisbx-acp` with `sbx exec -i`, through a wrapper that records its PID (for the stop)
in a run folder in the sandbox, with stdin and stdout piped and stderr to `acp-stderr.txt`. The adapter starts in
the work phase only, so pre-warming is unchanged.

The `sbx exec` client runs in **a process group of its own** (`process_group(0)` on Unix, `CREATE_NEW_PROCESS_GROUP`
on Windows). A Ctrl-C to the caller's process group, as a terminal sends it, then reaches aisbx and the caller but
not the `sbx exec` client, and the pipe stays up through the grace window. Without it the client ends at once and the
caller's cancel never arrives (measured with an earlier draft).

Both directions use one envelope on aisbx's own stdio:

```jsonc
stdout: {"kind": "acp", "msg": {…}, "phase": "work", "seq": 17, "t": "…"}   // from the adapter, an event
stdin:  {"kind": "acp", "msg": {…}}                                          // to the adapter
```

The wire is clean both ways:

- **One JSON object per line, with `"jsonrpc": "2.0"`**, the only field aisbx looks at. A line from the adapter that
  is not one (not JSON, not an object, no `jsonrpc`) is not forwarded and gives one `warn` event; it goes into
  `acp.ndjson` as `{"raw": …}`, or `{"raw_b64": …}` when it is not valid UTF-8. A stdin line that is not an
  envelope (invalid JSON, another `kind`, another field, a `msg` that is not one message) is ignored with one `warn`.
  Only the first 10 such lines of each side get a `warn` each; one more `warn` at the end of the session counts the
  rest. `acp.ndjson` keeps up to 4 MiB of the adapter's lines that were not forwarded, and a `warn` counts the
  lines it left out.
- **UTF-8 only.** A line that is not valid UTF-8 is never decoded with replacements: from the adapter it is logged
  as `raw_b64` with a `warn`, from the caller it is ignored with a `warn`.
- **Sizes.** A line over **64 MiB** from the adapter means the framing is lost: the work ends with
  `error_kind: "acp"` (exit 125). A line over **16 MiB** from the caller is refused with a `warn`.
- **Unchanged.** aisbx forwards a message as the exact text it got: it adds, removes and rewrites nothing, and reads
  no field of `msg` but `jsonrpc`. A method it has never seen passes like any other.
- **Order and back-pressure.** Order is kept both ways, and nothing is dropped while the session runs. aisbx's own
  events and the `acp` envelopes go to stdout through one writer, in the order they happen. A caller that stops
  reading stdout makes aisbx stop reading the adapter (after 4 MiB in flight), and an adapter that stops reading its
  stdin makes aisbx stop reading the caller's. Once the adapter has ended, aisbx forwards what it still sent for up to
  2 s; one `warn` counts the lines that stdout did not take by then. At the end of the step aisbx waits for stdout
  only while it takes events: after 30 s in which it took none, aisbx exits with the events it could not write.
  `report.json` has the result either way, and the step's [slot](#several-steps-at-once) is free before that wait.
- **A stop is never blocked.** The writes to stdout and to the adapter's stdin each run in their own thread behind a
  bounded queue. The loop that watches the timeout and Ctrl-C only moves lines between the queues, so neither side
  can delay the timeout, a Ctrl-C or the grace window. While aisbx stops the adapter, it reads the adapter's stdout
  on, so an adapter blocked on a full pipe can end. What it reads then goes to stdout while stdout takes it, up to
  4 MiB; the rest is not forwarded, with one `warn`.

### How a session ends

- **The caller.** EOF on stdin ends the session: aisbx closes the adapter's stdin, waits up to
  `stop_grace_seconds` (at least 2 s, never past the work's deadline) for the `sbx exec` to end, then stops the
  adapter (TERM to its process tree, 5 s, KILL, then
  `sbx stop` if the exec still lives). `work.after` and the removal follow. A caller that closes stdin before it
  sends anything ends cleanly too (`closed_by: "caller"`), not with an error.
- **The adapter.** If the adapter ends first, aisbx emits `acp_closed` with its exit code and ends the work.
- **The timeout comes too late.** Once the caller has closed stdin, the session is ended: the timeout's `stopping`
  does not come, and the step does not exit 124 for it.
- **Evidence.** `work.started` is `true` once the adapter sent one valid message. An adapter that could not be
  started, that ended before its first message (by itself, or after the caller had sent one), or that lost the
  framing, is `error_kind: "acp"` (phase `work`, exit 125); `acp-stderr.txt` says why. A stop before its first
  message is the stop: exit 130 or 124.
- **Unchanged otherwise.** `timeout_seconds` covers the whole session, also the time spent waiting for the caller; a
  caller that wants an idle limit enforces it and ends the session. aisbx never reuses an adapter or a sandbox, and
  does not enforce one session per connection: ACP allows several, and that is caller policy.

### Stops and the grace window

On the first Ctrl-C (`CTRL_BREAK_EVENT` on Windows) or at the timeout, aisbx emits `stopping` (`reason`:
`interrupt` or `timeout`, `grace_seconds`) and keeps the pipe open for `stop_grace_seconds`. In that window the
caller can cancel over ACP (`session/cancel`), wait for the prompt's answer, and end the session by closing stdin.
After the window aisbx stops the adapter as above. A second Ctrl-C skips the window; `work.after` still runs. In
the timeout's window the first Ctrl-C skips it, and the stop stays the timeout's. The step exits 130 or 124 either
way, `work.stopped` says which, and `work.acp.closed_by` says whether the caller ended
the session in the window (`caller`) or aisbx had to stop it (`interrupt`, `timeout`).

**The window is part of the budget.** The timeout's `stopping` comes `timeout_seconds − after_reserve_seconds −
stop_grace_seconds` into the work, so the window ends where the reserve begins and `work.after` keeps it.

### Workspace settings are the caller's

aisbx makes no promise about which settings, instruction files or extensions the harness loads from the workspace.
With the agent in an unattended permission mode inside the sandbox, no workspace setting gives it more than it
already has. The risk is a **kept workspace** carrying a compromise from one step into the next. What the caller has
to handle:

| Class | Examples | Why it matters |
|---|---|---|
| Hidden execution | Claude: hooks, `apiKeyHelper`, `statusLine`, plugins, `.mcp.json`. OpenCode: plugins in `.opencode/`, MCP servers | Code runs without the model choosing it, so the wire does not show it |
| Tampered evidence | Hooks or plugins that change tool output or force a turn to go on | The caller judges the step from a wire someone else shaped |
| Redirection, cost, availability | `model`, provider or base URL, `env`, permission rules that defeat the caller's mode | Wrong model, higher cost, a session that waits on permissions |
| Instructions | `CLAUDE.md`, `AGENTS.md`, commands, skills, agents | Steers the next agent. Not a boundary: the agent reads the workspace anyway |
| Not settings at all | build scripts, test files, `.git/hooks`, `.git/config` (`core.fsmonitor`) | Run in the next `before`, checks or build; git hooks run **on the host** if the caller runs git in the workspace |

The caller's tools: its session options (for Claude Code, `settingSources` and the other options in `_meta`), its
permission mode, and its own review or reset of the workspace between steps.

## Lifecycle, in this order, never reordered

1. **Refuse** if the spec is invalid, if [as many steps as may run at once](#several-steps-at-once) run already
   (exit 5, checked first), if the sandbox name exists, if a skill selection is active, or if the policy has no
   deny-all fallback. Nothing is created.
2. **Create** (with `kits_prebuilt`: after the [kit image lookup](#kit-images), which ends the step here when an
   image is missing) with `--skills off --no-mcp --no-host-folders --tmpfs-volumes --no-deny-set accounts` (the
   step's own denies replace `up`'s [deny sets](network.md#deny-sets)), the kits, the mounts, and one
   `--deny-network` per host that the kits' descriptors open at runtime and `allow_hosts` does not name, plus
   `<host>:80` for every allowed host, and one `--read-only-host` per [read-only host](#read-only-hosts). A kit's wildcard is denied like any other kit host, unless it covers an
   allowed host: then the spec is refused (exit 2). Without `network`, the one deny is `**`. UDP needs no rule: the
   proxy never forwards it, and the proof checks that. After the create the step reads the effective rules once; a
   host that is open beyond the descriptors (a global allow, for example) is denied then, with a `warn` event, so the
   caller sees it. A rule beyond the descriptors that opens a wildcard while hosts are allowed ends the step (phase
   `create`, exit 125). An [open step](#open-network) denies its own list instead and then allows `**:443` for its
   sandbox.
3. **Prove.** Read the effective rules of the sandbox. Their digest, together with the allow and probe lists, is the
   proof key. If `<state>/proofs/<key>.json` (`~/.local/state/aisbx/proofs/` by default) exists, is younger than
   24 h and was green, the proof is reused and the event says `cached: true`. Otherwise every probe runs
   (`sbx policy check network`), in parallel, and the proof is written (to a temporary file, then renamed). The
   probes: every allowed host on its port (443 unless the entry names one) reachable (unreachable without
   `network`), its port 80 and UDP unreachable, every probe host unreachable, every read-only host reachable on
   443 and unreachable on 80; an open step has [its own](#open-network), plus the read-only hosts. A read-only host without its write
   deny fails the proof as a probe does. A probe with the wrong answer ends the step (phase `prove`, exit 4), and the sandbox is
   removed.
4. **Log before.** `sbx policy log --json` is saved as `network-before.json`.
5. **Work.** `work.before`, then the [session](#an-agent-step-over-acp) or the checks, then `work.after`; see
   [Fixed commands](#fixed-commands-before-and-after-the-work). Every wire message is appended to `acp.ndjson` the
   moment it passes. A check's output is written as `checks.json` entries, a `before` or `after` entry's as
   `before.json` or `after.json` entries.
6. **Log after.** `network-after.json`. Blocked hosts and hosts outside `allow_hosts` with new traffic are listed in
   the report. The step does not decide whether they are an attack; the caller does.
7. **Remove**, always, also on Ctrl-C and on any earlier failure. Then verify with `sbx ls` that the name is gone.
   A sandbox that cannot be removed is phase `remove` and exit 125; the caller must not read the workspace then.
8. **Report** `report.json`, then exit.

## Events on stdout

One JSON object per line, its keys in no fixed order. Every event has `t` (RFC 3339 with milliseconds), `seq` (1, 2,
3, …), `kind` and `phase`.

| `kind` | Fields | When |
|---|---|---|
| `phase` | `phase` ∈ `refuse, create, prove, log, before, work, after, remove, report`, `status` ∈ `start, ok, fail`, `ms`, `detail`; the `prove` end adds `cached` and `probes` | every phase begins and ends |
| `sbx` | `argv` (array, secrets never appear), `exit`, `ms` | every sbx or aisbx call the step makes |
| `acp` | `msg`: one message from the adapter, exactly as it came; `phase` is `work` | every message the adapter sends |
| `stopping` | `reason` (`interrupt` or `timeout`), `grace_seconds`; `phase` is `work` | the first Ctrl-C or the timeout, while the session runs |
| `acp_closed` | `exit`: the adapter's exit code (`null` without one); `phase` is `work` | the adapter ended before the caller ended the session |
| `check` | `index`, `argv`, `workdir`, `exit`, `ms`, `timed_out`; `phase` is `work` for `work.checks`, `before` or `after` for those entries | every check or entry finished |
| `warn` | `message` | non-fatal problems: a line not forwarded (`adapter: …`, `stdin: …`), held approvals dismissed |

`before` and `after` run inside `work`: `work` starts, `before` starts and ends, the session's events follow,
`after` starts and ends, and `work` ends last. Each `before` or `after` entry gives one `sbx` and one `check` event
with that phase. A step without them has no such events.

stdout carries only events. Everything else goes to stderr.

## Files in the run directory

`spec.json` (copy), `policy.json` (rules and proof, with `cached`; with `read_only` when the spec has
`read_only_hosts`), `network-before.json`, `network-after.json`,
`checks.json` (checks), `acp.ndjson` and `acp-stderr.txt` (agent), `before.json` and `after.json` (when the spec
has them and they ran; entries like those of `checks.json`), `report.json`.

`acp.ndjson` holds every wire message once, both ways, as it passed: one `{"t", "dir", "msg"}` per line, `dir`
`out` for a message to the adapter and `in` for one from it, and `{"t", "dir": "in", "raw"}` or `raw_b64` for a line
from the adapter that was not forwarded. `acp-stderr.txt` is the adapter's stderr, up to 4 MiB; a last line says how
many bytes it left out.

`report.json` of an agent step (`tests/step/acp-claude-report.json`, abridged):

```json
{"name": "…", "phase": "report", "ok": true, "exit": 0, "error": null,
 "created_at": "…", "finished_at": "…",
 "ms": {"create": 0, "prove": 0, "before": 0, "work": 0, "after": 0, "remove": 0, "total": 0},
 "proof_cached": false, "prewarm": false,
 "work": {"kind": "agent", "started": true, "exit": 0, "stopped": null,
          "acp": {"kit": "claude-acp", "adapter": "@agentclientprotocol/claude-agent-acp 0.113.0",
                  "messages_in": 22, "messages_out": 3, "bytes_in": 32338, "bytes_out": 582, "closed_by": "caller"},
          "before": [], "after": [{"index": 0, "exit": 0, "…": "…"}]},
 "network": {"mode": "hosts", "blocked": ["host:port"], "foreign": ["host:port"],
             "expected": [{"host": "host:port", "kit": "codex-openai"}]},
 "sandbox_paths": {"workspace": "/private/tmp/…", "mounts": []},
 "host_run_files": {"added": [".git/hooks/pre-commit"], "changed": [], "removed": []},
 "image": "sandbox-kit-assembled:…", "sbx_version": "…", "aisbx_version": "…"}
```

`phase` is `report` when every phase held, else the phase that ended the step, with `error` saying why and `exit`
the process exit code. `network.foreign` of an agent step, closed ones too, holds `mcp-gateway.docker.internal:80`:
the sbx daemon allows and manages that alias itself, no rule of the step does. A caller that treats `foreign` as a
warning ignores that entry.

- `ms.before` and `ms.after`: the time `work.before` and `work.after` took, `0` when they did not run. Both are part
  of `ms.work`, which is the whole work phase.
- `work.before` and `work.after`: `[{"index", "argv", "workdir", "exit", "ms", "timed_out", "stdout_bytes",
  "stderr_bytes"}]`, one per entry that ran, `[]` for none. `exit` is `null` when the entry was killed without a
  code.
- `work.started`: for an agent step, whether the adapter sent one valid message; for checks, whether a check ran.
  With a failed `before` it is `false`.
- For agent steps:
  - `work.exit`: the adapter's exit code.
  - `work.stopped`: `"interrupt"` or `"timeout"` when a stop came, else `null`.
  - `work.acp`: `kit` and `adapter` (the line of its `acp.txt`), `messages_in` and `bytes_in` (from the adapter),
    `messages_out` and `bytes_out` (to it), and `closed_by`: `"caller"`, `"adapter"`, `"timeout"` or `"interrupt"`
    (`null` if the adapter never started or lost the framing). No field reads message content.
- For checks, `work.results`: `[{"index", "argv", "workdir", "exit", "timed_out", "stdout_bytes", "stderr_bytes"}]`;
  the full output is in `checks.json`, each stream kept up to the limit it names (4 MiB stdout, 1 MiB stderr) with
  the true byte count beside it.
- `sandbox_paths`: `{"workspace": path, "mounts": [{"path", "sandbox", "readonly"}]}`, where the sandbox sees the
  workspace and each of `mounts`, as `sbx inspect` names them.
- `host_run_files`: `{"added", "changed", "removed"}`, the workspace files that host tools may run (git hooks,
  `.git/config`, build files, `package.json` scripts, …) that changed between the start of the work phase, before
  `work.before`, and the end of the step, after `work.after`, also when the work failed, timed out or was
  interrupted. Each list holds paths relative to the workspace, with `/`, sorted. `null` when the step never
  reached the work (refused, failed before it, pre-warmed). The list, and what the check does not see:
  [Files host tools may run](sandboxes.md#files-host-tools-may-run).
- `error_kind`: the cause of a failure as a fixed word, next to `error`, present only when the step failed for a
  cause that has one: `"kit_image"` (`kits_prebuilt` found a kit image missing), `"concurrency"` (exit 5, too many
  steps at once) or `"acp"` (the adapter did not start, ended before its first message, or lost the framing). A caller tests it rather than parse `error`.
- `kit_key`: with `kits_prebuilt`, the image key the create looked up (`null` if it could not compute one).
- `network.mode`: `"hosts"` (`network: true`), `"off"` (`false`) or `"open"`. In an open step `network.foreign` is
  every host the sandbox reached ([Open network](#open-network)).
- `network.expected`: the entries of `network.blocked` that a kit of the step (the backend or an addon) names as
  refused for its harness on every run, each as `{"host", "kit"}` with `host` as `blocked` writes it and the kit that
  explains it; `[]` for none. `blocked` still lists every refused host. The kits name these in their
  `expected-blocked.txt` ([What a kit folder holds](kits.md#what-a-kit-folder-holds)). A kit entry with a path explains
  only a log row that carries a matching path, and the proxy log of sbx 0.55.0 carries none, so such an entry marks
  nothing yet. The proxy log names the sandbox, not the process: an expected entry can still hide a request of the
  agent to the same host.

A `before` that failed:

```json
{"phase": "work", "ok": false, "exit": 1,
 "error": "work.before[0] exited 5; the checks did not start",
 "ms": {"create": 0, "prove": 0, "before": 278, "work": 278, "after": 0, "remove": 0, "total": 0},
 "work": {"kind": "checks", "started": false, "before": [{"index": 0, "exit": 5, "…": "…"}], "after": []}}
```

## Exit codes

| Exit | Means |
|---|---|
| 0 | every phase ok; the work's own exit is in the report |
| 1 | a `work.before` entry exited other than 0; the session or the checks did not start |
| 2 | spec or usage error; nothing was created |
| 3 | refused before create (name exists, skills active, no fallback rule, a bad `AISBX_STEP_MAX_CONCURRENT`) |
| 4 | the proof failed; the sandbox was removed |
| 5 | refused before anything was created: as many steps as may run at once run already (`error_kind: "concurrency"`, `aisbx doctor --json` key `step_concurrency.max`); start the same step again later. A spec with the deprecated `protocol` 1 gets `3` here ([`step-protocol`](deprecations.md#step-protocol)) |
| 124 | the work timed out; the sandbox was removed |
| 125 | the sandbox failed, or could not be removed (phase `remove` in the report), or a kit image is not built (`kits_prebuilt`, phase `create`, `error_kind: "kit_image"`), or the ACP adapter failed (phase `work`, `error_kind: "acp"`) |
| 130 | interrupted; the sandbox was removed |

A `0` never means the agent succeeded. The caller judges the session from the wire and reads the report.

## Pre-warming

`aisbx step --prewarm --spec next.json --dir next-dir` runs phases 1 to 3 for the next step and exits 0, leaving the
sandbox created and proven, with `prewarmed.json` in the run directory. A later `aisbx step --spec next.json --dir
next-dir` finds that file, checks that the spec digest matches, and continues with phase 4. The adapter never starts
before the caller says so, so a caller that removes the previous sandbox before reading its workspace keeps every
guarantee it had. A pre-warmed sandbox older than one hour, or one whose spec changed, is removed and the step
starts over. `work.before` and `work.after` never run under `--prewarm`; `before` runs in the continued step, right
after its *log before*. Pre-warming an open step runs the open proof. Both the pre-warm and the continued step take
a [slot](#several-steps-at-once) and are refused with exit 5 when none is free; a refused continued step leaves the
pre-warmed sandbox as it was.

## Verified behaviours

Measured with sbx 0.54.1 on an Apple silicon Mac on 2026-11-30, with `tests/step-test.sh`. Parts 3, 7 and 11 passed
again on sbx 0.55.0 on 2026-12-01. The fixtures in `tests/step/` are the runs the rows name. Not measured: anything
on Windows (`CREATE_NEW_PROCESS_GROUP` for the adapter's `sbx exec`, and a second `CTRL_BREAK_EVENT` still reaching
aisbx), on Linux hosts, and the ACP kits on any workload image but `claude-code-docker` (`claude-acp`) and
`shell-docker-image` (`opencode-acp`).

| What | Result |
|---|---|
| Checks step, two checks, `network: false` (`checks.*`) | 38.6 s: create 36.7 s, prove 0.33 s, work 0.8 s, remove 0.42 s |
| Checks step, `timeout_seconds` 30, `after_reserve_seconds` 15, a check that sleeps (`fixed.*`) | the check was stopped 15 s into the work, exit 124; both `after` entries ran though the first exited 3, one of them in a read-write extra mount, and its file was on the host after the removal; `ok` stayed `true` |
| Pre-warm, then a continued step whose first `before` entry exits 5 (`before-failed.*`) | the pre-warm ran no `before`; the continued step ran only that entry, then removed the sandbox: exit 1, phase `work`, `work.started: false`, no `after`; 1.2 s end to end |
| Ctrl-C once during the work, then again during `after` | exit 130; the first `after` entry ran, the second was stopped, the third skipped |
| `kits_prebuilt` after `kit build` (`prebuilt.*`, `kit-build.json`); then a kit file changed (`kit-missing.*`) | both kit images `cached`, nothing built; after the change: exit 125 in phase `create` at once, `error_kind: "kit_image"`, no sandbox; `kit build` built the changed kit, and the step ran |
| Open checks step, `deny_hosts` `github.com`, `api.github.com`, `*.githubusercontent.com`, `host_ports` `[8080]` (`open.*`, `prewarmed.ndjson` its pre-warmed twin) | from inside, `curl https://example.com` got 200; the GitHub hosts, `http://example.com`, `localhost:8080`, `10.0.0.1` and `169.254.169.254` were refused; `foreign` was exactly `example.com:443` |
| Three open steps and one closed step at once, `kits_prebuilt` | all exit 0; each open report's `foreign` is exactly its own host; the closed step's curls to the three hosts were blocked; no `**:443` left after the removal |
| A deny host that a kit's install hook uses, sbx 0.55.0 (`downloads.claude.ai`, the host of Claude Code's update) | the hook's request is refused at create (403): Claude Code keeps the image's version (2.1.306, where the update would have reached 2.1.333), and the create took 6.7 s instead of 17.5 s. On 0.55.0 a deny at create also holds for the install hooks; `tests/step-test.sh` part 9 denies that host in all four steps, so their creates take alike long |
| `AISBX_STEP_MAX_CONCURRENT=1`, one step running (`busy.*`) | the next step exit 5 in phase `refuse`, nothing created; `--prewarm` exit 5; after the first ended, the next pre-warm ran |
| The spec errors of the removed fields, the ACP kit rules and the grace window | each exit 2 with the field or rule named, no report, no sandbox |
| `claude-acp` on `claude-anthropic`, one prompt ("read data.txt, reply with its first word"), then `after` (`acp-claude.*`) | 43.6 s: create 38.1 s, work 4.4 s; `session/new` started in `bypassPermissions`; the answer `hello`, `end_turn`; 3 messages out, 22 in; `closed_by: "caller"`; no `claude-agent-acp` process was left when `after` ran |
| The same, Ctrl-C to the caller's whole process group while the agent's `Bash` tool sleeps (`acp-claude-interrupt.*`) | `stopping` (`interrupt`, 30 s window); the caller's `session/cancel` reached the adapter, the prompt ended `cancelled`, the caller closed stdin, and `after` started 0.3 s after `stopping`, without a TERM: exit 130, `closed_by: "caller"`, the tool's command gone |
| `opencode-acp` on `opencode-local` (Ollama, `qwen2.5:0.5b`, `allow_hosts: ["localhost:11434"]`), one prompt (`acp-opencode.*`) | OpenCode 2.4.3 answered `initialize` with `protocolVersion: 1`; the answer `pong`, `end_turn`; `closed_by: "caller"`. The proof probed the engine on port 11434 |
| `aisbx kit build --kit claude-acp`, then an agent step with `kits_prebuilt` on `claude-anthropic` (part 14) | the create built nothing (`claude-acp` cached), the report has the kit key; the session's `system/init`: `permissionMode` `bypassPermissions`, `apiKeySource` `none` on the `/login` |
| Pre-warm of an agent step on `claude-anthropic`, then the continued step (part 15) | the pre-warm started no adapter; the continued step had no `create` phase, answered the prompt, `closed_by: "caller"` |
| `claude-acp` on `claude-local` (Ollama, `qwen2.5:0.5b`, the spec's `local` left out: the only engine) (part 16) | the session ended `ok`, `closed_by: "caller"`; `system/init`: `model` `qwen2.5:0.5b`, `permissionMode` `bypassPermissions`, `apiKeySource` `none` |
| `claude-acp` on `claude-litellm` and `opencode-acp` on `opencode-litellm`, one gateway connection named in `litellm` (part 16) | both answered the prompt, `ok`, `closed_by: "caller"`; Claude's `system/init`: `model` the gateway's default pick, `permissionMode` `bypassPermissions`, `apiKeySource` `none` (the gateway key is no API key source) |
| `claude-acp` on `claude-token`, the setup token named in `token` (part 16) | answered the prompt, `ok`, `closed_by: "caller"`; `system/init`: `permissionMode` `bypassPermissions`, `apiKeySource` `none`. Not measured: `claude-anthropic` on an API key |
| A sandbox from `aisbx up` on `claude-anthropic` without an ACP kit | no `/usr/local/bin/aisbx-acp`, no `SBX_KIT_CLAUDE_ACP` |
| The relay against the fake adapter (`relay-*`, `cargo test`, criteria 3 to 8) | ordering, each message once in `acp.ndjson`, the wire hygiene both ways, a 70 MiB adapter line ends the work, an unknown method passes byte for byte, `acp_closed`, the grace window, the second Ctrl-C, and neither a caller nor an adapter that stops reading delays the timeout |
