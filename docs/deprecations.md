# Deprecations and breaking changes

[← Back to the README](../README.md)

What changed in a way that can need a step from you, with that step.

## Deprecations

A deprecated item keeps working next to its replacement. It warns once per run and names the replacement. Each one
gets a section here: its id, the old way, the replacement, your step and the aisbx version that deprecated it.

### `skill-repos`

| | |
| --- | --- |
| Old way | The skill repositories: `aisbx skill-repo`, `aisbx skill`, `aisbx up --skill`, and the dashboard's *Repo skills (deprecated)* rows on `K` and on `i`. |
| Replacement | The sbx skills store with a switch per skill: `K`, *Sandbox skills* (`i`), the create wizard's *shared skills* fold, [`aisbx skills`](headless.md#aisbx-skills) and `aisbx up --skill-on` ([Switches](skills.md#switches)). |
| Your step | Add each repository on `K` with `a` (every skill comes in, off, and the repository is kept in step), or with `sbx skills add REPO` and `aisbx skills update --track REPO`. Switch the skills on for all sandboxes on `K`, or for one sandbox on `i`. Then remove the repository with `aisbx skill-repo rm REPO`. |
| Deprecated in | 0.54.0.0 |

The commands keep working. `aisbx skill-repo` and `aisbx skill` print one warning on stderr per run; stdout does not
change. The pre-start sync of the picks warns nothing.

### `host-skills`

| | |
| --- | --- |
| Old way | The `host-skills` addon: the host's `~/.agents/skills` and `~/.claude/skills`, mounted read-only and linked into the agent's skills folders. |
| Replacement | The sbx skills store: add your skills from Git on `K` (*Add from a Git repository*, or `sbx skills add REPO` and `aisbx skills update --track REPO`), then switch them on for all sandboxes on `K`, or for one sandbox on `i` ([Switches](skills.md#switches)). |
| Your step | Press `K`, choose *Add from a Git repository* for each repository that holds your skills, and switch on the skills that every sandbox needs. Then press `e` on each sandbox that has `host-skills`, untick it and apply: that is a rebuild. In scripts, drop `--kit host-skills` from `aisbx up`, add the skills with `sbx skills add REPO` and `aisbx skills update --track REPO`, and switch them on with `aisbx skills on --global SKILL`. |
| Deprecated in | 0.54.1.2 |

Sandboxes that have the kit keep working: aisbx links the host's skills before each start, and a rebuild keeps the
kit. The create wizard no longer offers it, and the kits editor (`e`) lists it only on a sandbox that has it. Such a
sandbox says so in its details, and shows `⟳ update ready` once, because the kit's description now says it is
deprecated. `aisbx up --kit host-skills` still works and prints one warning on stderr; stdout does not change.

The store holds a copy of each skill, not the host folder. A repository added from Git stays in step: aisbx updates its
skills daily ([Updates](skills.md#updates)). *Import this host's skills* also exists, but it is not recommended: an
imported skill does not update, and an edit on the host reaches the sandboxes only when you import it again.

### `step-protocol`

| | |
| --- | --- |
| Old way | The [step protocol](step-protocol.md) versions: `protocol` in a step spec, `aisbx step --protocol`, and `step_protocol` in `aisbx doctor --json`. |
| Replacement | None: there are no protocol versions. A spec without `protocol` runs by the current rules, and the [fixtures](step-protocol.md#verified-behaviours) in `tests/step/` show them. |
| Your step | Remove `protocol` from each spec. Stop pinning `aisbx step --protocol` and `step_protocol`. An agent step needs more: see [Breaking changes](#breaking-changes). |
| Deprecated in | 0.55.0.0 |

A spec with `protocol` 1 or 2 still runs; the step ignores the value, runs by the current rules and prints one warning
on stderr. One old rule stays: a protocol 1 step refused because as many steps as may run at once run already exits
`3`, not `5`. `report.json` repeats the value as `protocol`, as before. Any other value exits 2. `aisbx step --protocol`
prints `2` on stdout, with one warning on stderr. `aisbx doctor --json` keeps `step_protocol: 2`.

### `kit-add-reuse`

| | |
| --- | --- |
| Old way | `aisbx up --kit KIT` on an existing sandbox that lacks `KIT`: `up` adds it with `sbx kit add`, which sbx 0.56.0 deprecates. |
| Replacement | Remove the sandbox and create it again with every kit: `aisbx rm NAME`, then `aisbx up --kit …`. The dashboard's kits editor (`e`) rebuilds. |
| Your step | Where a script passes a new `--kit` to a sandbox it reuses, run `aisbx rm NAME` first. The new sandbox of the same name gets the session history back only where the backend keeps it in kit volumes, as the Claude Code backends do: sbx keeps them under the sandbox's name, but gives none to a sandbox that an sbx older than 0.56.0 created ([Sandboxes an older sbx created](sandboxes.md#sandboxes-an-older-sbx-created)). Codex, OpenCode, Pi and Antigravity keep it in the container, and `--tmpfs-volumes` in memory, so it is lost. `aisbx rm` also forgets the sandbox's model pins, its skill selection and its own skill and folder switches: set them again. |
| Deprecated in | 0.56.0.0 |

`up` still adds the missing kits and prints one warning on stderr; stdout and the exit codes do not change. The
dashboard's kits editor no longer runs `sbx kit add`: every kit change there is a rebuild, after a confirmation.

### `mcp-default`

| | |
| --- | --- |
| Old way | `aisbx up` created a sandbox in sbx's dynamic MCP mode: the agent could find and add the host's MCP servers. The create wizard opened with no MCP answer ticked, the same mode. |
| Replacement | MCP is off by default: `aisbx up` passes `--static-mcp none`, and the wizard opens with *No MCP servers* ticked. `aisbx up --mcp` and unticking *No MCP servers* give the old mode ([MCP servers](sandboxes.md#mcp-servers), [`up` options](headless.md)). |
| Your step | Add `--mcp` to each `aisbx up` that relies on the agent reaching the host's MCP servers. `--no-mcp` stays accepted: it keeps the new default and silences the note; both flags together exit 2. In the wizard, untick *No MCP servers* once: the wizard remembers it. |
| Deprecated in | 0.54.1.0 |

Sandboxes that exist, the wizard's saved answers and rebuilds do not change. A saved empty MCP answer stays the
dynamic mode. A create with neither flag prints one note on stderr, which `--no-mcp` silences; stdout does not change.

### `accounts-default`

| | |
| --- | --- |
| Old way | `aisbx up` created a sandbox that could reach every host its kits allow, also the account, connector and bridge hosts where sbx puts your sign-ins: `/login`, the claude.ai connectors through `mcp-proxy.anthropic.com`, the ChatGPT and OpenAI account pages. |
| Replacement | `aisbx up` denies the deny set `accounts` at creation, minus the hosts the backend needs ([Deny sets](network.md#deny-sets)). `aisbx up --no-deny-set accounts` gives the old reach. |
| Your step | Add `--no-deny-set accounts` to each `aisbx up` whose sandbox needs `/login`, the claude.ai connectors or Claude in Chrome. `--deny-set accounts` keeps the new default and silences the note. |
| Deprecated in | 0.56.0.0 |

Sandboxes that exist, the dashboard and `aisbx step` do not change. A create with neither flag naming `accounts`
prints one note on stderr; stdout does not change.

### `companion-preapproval`

| | |
| --- | --- |
| Old way | A new or rebuilt sandbox mounted every folder its workspace's `companion.json` names, without asking. |
| Replacement | Each folder is approved or declined once per `companion.json` ([Approving the `companion.json` folders](sandboxes.md#approving-the-companionjson-folders)): on the wizard's Workspace step, on `F`, with `aisbx folders companion approve\|decline` or with `aisbx up --companion-approve DIR`. |
| Your step | None for a project whose sandboxes mount its folders already. For any other project, decide each folder once: `aisbx folders companion ls` shows them, `aisbx folders companion approve --all` approves them all. |
| Deprecated in | 0.56.0.0 |

A folder that a sandbox of the same workspace mounts already, with the access the folder asks for or more, counts as
approved: the first create or rebuild that needs it records *approved* and prints one warning (stderr for `up`, the status line in the dashboard). A new project,
or a folder added to `companion.json` later, still asks. Change the recorded decision on `F` or with
`aisbx folders companion decline`.

### `no-telemetry-env`

| | |
| --- | --- |
| Old way | `SBX_NO_TELEMETRY` in the environment of `aisbx` and `aisbx-ui`: `1` turned sbx's telemetry off, `0` left it to the setting. sbx 0.57.0 retires the variable and refuses most commands while it is `1` and `telemetry.disabled` is not `true`. |
| Replacement | The setting `telemetry.disabled`: `T` in the dashboard, or `sbx settings set telemetry.disabled true` ([sbx's own telemetry](network.md#sbxs-own-telemetry-t)). |
| Your step | None: aisbx saves `telemetry.disabled true` for you. Remove `SBX_NO_TELEMETRY` to stop aisbx's warning. Run `sbx daemon restart` so the running daemon stops sending telemetry now, not only at its next start. |
| Deprecated in | 0.57.0.0 |

aisbx takes the variable out of the environment of every `sbx` it starts, so sbx never refuses a command for it. Where
it asks for telemetry off (any value but empty, `0` and `false`) and the setting is not `true`, aisbx saves
`telemetry.disabled true`, as sbx's own upgrade step says. Each run that finds the variable warns once: the dashboard
in its status line, `aisbx up`, `run`, `step`, `ls`, `status`, `stop` and `rm` on stderr. stdout does not change.

## Breaking changes

A break comes from an sbx release that removed what aisbx needs, where no aisbx change can keep the old behavior, or
from a decision of aisbx, named as such. aisbx also moves to each new sbx release: the first aisbx release on it
refuses an older sbx, and a row names that sbx release.

| Break | sbx version | Your step |
| --- | --- | --- |
| aisbx 0.57.0.0 needs sbx 0.57.0 or later and refuses an older sbx. | 0.57.0 | Upgrade sbx to 0.57.0 or later, then check it with `sbx version`. |
| sbx no longer creates a sandbox on its own folder `~/.config/sbx` (`$XDG_CONFIG_HOME/sbx` where that variable is set, `%APPDATA%\sbx` on Windows), a folder in it or a folder that holds it, such as `~/.config`. The dashboard refuses such a create, and a rebuild of an older such sandbox, which would delete it first. The sandbox itself keeps running. Extra folders there were refused by aisbx before. | 0.57.0 | Only if a sandbox works on sbx's own folder or a folder that holds it, such as `~/.config`. It keeps running. Before you rebuild it, or to create a new one there, pick a narrower folder, such as `~/.config/nvim`. If you need the whole folder, run `sbx settings set mounts.allowSensitiveState true` before the rebuild. The agent can then read sbx's credential bindings. |
| aisbx 0.56.0.0 needs sbx 0.56.0 or later and refuses an older sbx. | 0.56.0 | Upgrade sbx to 0.56.0 or later, then check it with `sbx version`. |
| aisbx 0.56.0.0 creates or rebuilds no sandbox while a folder of its workspace's `companion.json` is neither approved nor declined. `aisbx up` then exits 2, prints nothing on stdout and names each folder and the command that decides it on stderr. Folders that a sandbox of the workspace mounts already count as approved ([`companion-preapproval`](#companion-preapproval)). This is a decision of aisbx, not of sbx. | none (aisbx) | Run `aisbx folders companion approve\|decline --workspace DIR FOLDER` once per folder, or pass `--companion-approve DIR`, `--companion-decline DIR`, `--companion-approve-all` or `--companion-decline-all` to `aisbx up`. `--no-host-folders` needs no decision. |
| aisbx 0.56.0.0 adds a folder **off** with `aisbx folders add DIR` and the dashboard's `F`: a new or rebuilt sandbox mounts it only where it is switched on ([Switching host folders on and off](sandboxes.md#switching-host-folders-on-and-off)). Folders listed before stay on. `aisbx folders ls` prints a tab and `on` or `off` after the path, then the purpose. This is a decision of aisbx, not of sbx. | none (aisbx) | Run `aisbx folders on DIR` after `aisbx folders add DIR` for a folder every sandbox mounts, or pass `aisbx up --folder-on DIR` for one sandbox. A script that reads `folders ls` reads `folders ls --json` instead. |
| aisbx 0.56.0.0 creates a sandbox with `aisbx up` that cannot reach the account, connector and bridge hosts of the deny set `accounts` (`claude.ai`, `mcp-proxy.anthropic.com`, `chatgpt.com`, …) unless its backend needs them ([`accounts-default`](#accounts-default)). A `/login` inside such a sandbox fails. This is a decision of aisbx, not of sbx. | none (aisbx) | Add `--no-deny-set accounts` to each `aisbx up` that needs `/login` or the claude.ai connectors. |
| aisbx 0.55.0.0 changes the agent step of the [step protocol](step-protocol.md); its versions are deprecated ([`step-protocol`](#step-protocol)). An agent step is an ACP session that the caller drives: `work.agent` takes only `stop_grace_seconds`, so `prompt_file`, `model`, `effort`, `max_turns`, `args` and `usage_stop` exit 2. Exit 75, `stream.ndjson` and the `agent` and `usage` events are gone. This is a decision of aisbx, not of sbx. | none (aisbx) | For an agent step, add an ACP kit (`claude-acp`, `opencode-acp`) to `kits`, speak ACP on the step's stdin and stdout, and send the prompt, the model and the turn limit in the session ([The pipe](step-protocol.md#the-pipe)). Read `acp.ndjson` instead of `stream.ndjson`, and stop the session yourself at a usage threshold. |
| aisbx 0.55.0.0 needs sbx 0.55.0 or later and refuses an older sbx. | 0.55.0 | Upgrade sbx to 0.55.0 or later, then check it with `sbx version`. |
| sbx puts a stored key only into HTTPS requests. The `*-local` backends reach their engine over HTTP, so an engine that needs a key refuses the sandbox's requests. An engine without a key works as before. aisbx warns where it stores or finds an engine key ([The key and the network](local.md#the-key-and-the-network)). | 0.55.0 | Start the engine without a key, listening on 127.0.0.1 only, for example `llama-server --host 127.0.0.1` without `--api-key-file`. Or let sbx send the key over HTTP to this computer: turn on *local keys* in Settings (`T`), or run `sbx settings set secret.allowPlaintextHTTP localhost` (sbx 0.56.0). |
| sbx refuses a key or setup token shorter than 8 characters, and a shorter one stored before reaches no request. | 0.55.0 | Store a key of 8 characters or more: `S`, then the connection or token, then type the new key. |
| sbx no longer creates a sandbox on the home folder or a folder that holds it. The dashboard refuses such a create, and a rebuild of an older such sandbox, which would delete it first. The sandbox itself keeps running. | 0.55.0 | Create a sandbox for a project folder instead. To keep the home folder, let sbx mount it first: `sbx settings set mounts.allowSensitiveState true`. The agent can then read the credentials under your home folder. |
| aisbx 0.54.1.0 creates a sandbox without MCP servers unless you ask for them: `aisbx up` passes `--static-mcp none`, and the wizard opens with *No MCP servers* ticked ([`mcp-default`](#mcp-default)). This is a decision of aisbx, not of sbx. | none (aisbx) | Add `--mcp` to each `aisbx up` that needs the host's MCP servers. In the wizard, untick *No MCP servers* once. |
| aisbx 0.54.1.0 needs sbx 0.54.1 or later and refuses an older sbx. | 0.54.1 | Upgrade sbx to 0.54.1 or later, then check it with `sbx version`. |
| aisbx 0.54.0.0 switches every skill of the sbx skills store off, also the skills already in it: a sandbox gets a store skill only when you switch it on. Before, every sharing sandbox got every store skill. This is a decision of aisbx, not of sbx. | none (aisbx) | Press `K` and switch on the skills every sandbox should get, or press `i` on a sandbox to switch skills on for it alone ([Switches](skills.md#switches)). `aisbx skills on --global SKILL` does the same in a script. |
| aisbx 0.54.0.0 needs sbx 0.54.0 or later and refuses an older sbx. | 0.54.0 | Upgrade sbx to 0.54.0 or later, then check it with `sbx version`. |
| aisbx 0.53.0.0 needs sbx 0.53.0 or later and refuses an older sbx. | 0.53.0 | Upgrade sbx to 0.53.0 or later, then check it with `sbx version`. |
| sbx refuses to create a sandbox whose name differs from an existing sandbox's name only in upper and lower case. `aisbx up --name NAME` then exits 2 and names the other sandbox. Without `--name`, `aisbx up` and the dashboard take the next free name, such as `claude-anthropic-Proj-2` next to `claude-anthropic-proj`. A rebuild of a sandbox whose name another sandbox has in other case is refused. | 0.53.0 | Pick another `--name`. To rebuild a sandbox with such a twin, delete the other one first ([Names](sandboxes.md#names)). |
