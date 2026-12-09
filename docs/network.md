# Network and privacy

[← Back to the README](../README.md)

This page tells where a sandbox may connect, how to answer a blocked request, and which telemetry the kits switch off, and what a sandbox can still reach.

## Network policy

The network policy of the host applies to every sandbox on the machine. Set it to `deny-all` once, so that only the
kits' allow-lists open hosts:

```console
$ sbx policy init deny-all
$ sbx policy reset --force && sbx policy init deny-all   # if sbx already has a policy
```

**`sbx policy reset` stops every sandbox.** Until you set a policy, sbx refuses every create; the create wizard
warns you first. Under the `balanced` preset, GitHub, npm, Maven Central and `**.gradle.org` are open to every
sandbox, whatever the kits say.

### Check a host

Select a sandbox and press `c`, then type the host. The dashboard tells whether the policy allows it, and for an
allowed host who put the rule there, in the words of the *5 Network* tab: `kit`, `added`, `approved`, `preset` or
`org`. This opens no connection. Without the dashboard, run `sbx policy check network --sandbox <name> <host>`.

The *5 Network* tab shows every rule that applies to the sandbox and where it came from. The last row, marked
`fallback`, is the policy's own `deny **`: it decides every request that no other rule matches.

### A blocked host asks first

Under `deny-all` and `balanced`, sbx holds a request that no rule allows. The agent gets
`403 Approval required for <host>`. Press `y` to allow or dismiss it for that sandbox
([Requests held for approval](sandboxes.md#requests-held-for-approval-y)).

![A rule allows the host: the proxy forwards the request and adds a bound key. No rule allows it: the request is held and the agent gets 403. You press y: Allow adds a rule for this sandbox only, so the next attempt goes through; Dismiss keeps the host blocked.](images/network-decision.png)

### Rules for part of an API

A rule can name HTTP methods, paths and query parameters. Add one with `sbx policy`:

```console
$ sbx policy allow network <host> --method GET --path '/v1/**'
$ sbx policy deny network <host> --method GET --path '/v1/**' --query team=platform
```

sbx matches the letters of a path and of query names and values without case: the first rule also allows
`GET <host>/V1/items`. Do not rely on case to tell an allowed request from a denied one.

#### Read-only hosts

`aisbx up --read-only-host HOST` (repeatable) and a step's
[`read_only_hosts`](step-protocol.md#read-only-hosts) make a host download-only for one sandbox: aisbx allows the
host on 443 for that sandbox and denies `POST`, `PUT`, `PATCH` and `DELETE` on every path of it. By hand:

```console
$ sbx policy allow network --sandbox <name> <host>:443
$ sbx policy deny network --sandbox <name> <host> --method POST,PUT,PATCH,DELETE --path '/**'
```

This stops an upload such as `npm publish` with a token the agent got from somewhere. It does not make the host
safe for secrets: every other method still passes, such as `GET`, `HEAD`, `OPTIONS`, `TRACE` or WebDAV's `MKCOL`,
and a request can carry data out in its path, its query and its body (measured on sbx 0.55.0: a `GET` or `TRACE`
with a body reached the host).
Deny a host the sandbox does not need (`--deny-network`) instead of making it read-only.

A deny beats the read-only allow. So `aisbx up` exits 2 before it creates anything when a read-only host is also
denied at creation, by `--deny-network` or a [deny set](#deny-sets), and a step does the same for `deny_hosts`.

## Egress

A kit's allow-list can only open hosts, never close one. Under `deny-all`, these lists are all a sandbox can reach.
*Install* hosts are open only while the kits install at creation; the others are open while the sandbox runs.

| Kit | Allows (at run time unless marked) |
| --- | --- |
| `claude-litellm` | `downloads.claude.ai` (updates; also at install), `code.claude.com` (docs), `api.anthropic.com` (WebFetch's domain check only); the gateway host |
| `claude-anthropic` | `api.anthropic.com`, `claude.ai`, `platform.claude.com`, `claude.com`, `mcp-proxy.anthropic.com`, `bridge.claudeusercontent.com` (Claude in Chrome), `downloads.claude.ai` (also at install), `code.claude.com` |
| `claude-token` | `api.anthropic.com`, `downloads.claude.ai` (also at install), `code.claude.com` |
| `opencode-litellm` | the npm registry (updates; also at install), `models.dev`, `models.opencode.ai`, `github.com`, `*.github.com`, `*.githubusercontent.com`; the gateway host |
| `codex-openai` | `api.openai.com`, `openai.com`, `auth.openai.com`, `chatgpt.com`, `files.openai.com`, the npm registry (also at install) ([Codex](agents.md#codex)) |
| `agy` | Google's sign-in, model, picture, plugin and updater hosts, `storage.googleapis.com`; **denies** `play.googleapis.com`, agy's log sink ([Antigravity](agents.md#antigravity-agy)) |
| `pi-litellm` | the npm registry (updates; also at install); the gateway host ([Pi](agents.md#pi)) |
| `pi-local`, `claude-bare-local`, `opencode-local`, `claude-local` | what `pi-litellm`, `claude-litellm`, `opencode-litellm` and `claude-litellm` allow; the engine's port on this computer instead of a gateway host ([Local inference engines](local.md#the-key-and-the-network)) |
| `rust` | at install only: Ubuntu's mirrors and `download.docker.com` |
| `headroom` | at install only: `pypi.org`, `files.pythonhosted.org` |
| `ponytail` | at install only: `github.com` |
| `web` | `**`: every host, see [Web access](addons.md#web-access-websearch--webfetch) |
| `remote-dev` | the editors' server download hosts, see [Editor and app integrations](sandboxes.md#editor-and-app-integrations-vs-code-intellij-claude-desktop) |
| `jdk25`, `rtk`, `swiftlint`, `host-gradle`, `host-gradle-properties`, `host-maven`, `host-npm`, `host-pip`, `host-skills`, `pkg-cache`, `statusline`, `claude-acp`, `opencode-acp` | nothing |

- A connection's kit allows exactly `<host>:443` of its URL. A local engine's kit allows exactly `localhost:<port>`,
  the name sbx checks a sandbox's request to `host.docker.internal:<port>` against.
- Every backend also allows `plugins.gradle.org`, `plugins-artifacts.gradle.org`, the Ubuntu apt mirrors and
  `download.docker.com`.
- The image build downloads the tools (JDK, rtk, Rust, OpenCode, Pi, ponytail) on your host's Docker, outside the
  sandbox policy. Its base images and npm packages are pinned by digest and exact version
  ([Pinned images and packages](development.md#pinned-images-and-packages)).

### What the lists guarantee

- **A credential goes only to its own host.** `web`'s `**` widens where traffic goes, never which host gets a key.
- **A backend inherits nothing** from sbx's built-in agents: its list is all it opens.
- **No kit allows a telemetry host.**
- A host that is not allowed cannot be resolved by DNS. ICMP is blocked.

### Deny sets

A deny set is a named list of hosts that [`aisbx up`](headless.md#aisbx-up) denies for one sandbox at creation, as
`--deny-network` does for one host. A deny beats every allow, also a kit's. Name a set with `--deny-set NAME`
(repeatable). aisbx defines these sets:

| Set | Hosts | Default |
| --- | --- | --- |
| `accounts` | `claude.ai`, `claude.com`, `console.anthropic.com`, `mcp-proxy.anthropic.com`, `mcp-proxy-staging.anthropic.com`, `bridge.claudeusercontent.com`, `openai.com`, `chatgpt.com`, `www.chatgpt.com`, `aiplatform.googleapis.com`, `vertexai.googleapis.com` | on |
| `github` | `github.com`, `**.github.com`, `**.githubusercontent.com`, `**.githubcopilot.com`, `ghcr.io`, `**.ghcr.io` | off |

`accounts` holds the account, connector and bridge hosts where sbx puts your sign-ins: the claude.ai connectors
(through `mcp-proxy.anthropic.com`), the ChatGPT and OpenAI account pages, and Vertex AI. It leaves out the hosts the
sandbox's backend needs:

| Backend | Needs (never denied by `accounts`) |
| --- | --- |
| `claude-anthropic` | `api.anthropic.com`, `platform.claude.com` (the token refresh of a stored `/login`) |
| `codex-openai`, `agy` | every host its kit allows at run time (see the table above): `codex-openai` keeps `openai.com` and `chatgpt.com` |
| every other backend | every host its kit allows at run time, and its connection's or engine's host |

- **On by default.** `aisbx up` adds `accounts` to every sandbox it creates and prints one note on stderr about it
  ([`accounts-default`](deprecations.md#accounts-default)). `--deny-set accounts` keeps it without the note.
- **The opt-out.** `aisbx up --no-deny-set accounts` leaves the set out, as before: use it where the sandbox needs
  `/login`, the claude.ai connectors or Claude in Chrome. `--deny-set` and `--no-deny-set` with the same set exit 2.
- **`github` is opt-in.** An OpenCode backend allows GitHub for release assets (language servers); with
  `--deny-set github` it works, without those downloads.
- **A conflict exits 2.** A set you name with `--deny-set` must not deny a host the backend needs, by its exact name
  or by a wildcard: `up` exits 2 before it creates anything and names the set, the host and the backend. An unknown
  set name exits 2 and lists the sets.
- **At creation only.** On an existing sandbox `--deny-set` and `--no-deny-set` warn on stderr and change nothing,
  also for an unknown set name.
  The dashboard does not apply the sets.
- An [`aisbx step`](step-protocol.md) passes `--no-deny-set accounts` to its inner `up`: a step with `network: true`
  already denies every kit host that `allow_hosts` does not name, and an open step lists in `deny_hosts` what stays
  closed.

### Open steps

An [`aisbx step`](step-protocol.md) with `"network": "open"` allows every host on TCP 443 to its own sandbox, with
a sandbox-scoped `**:443` rule instead of the `web` kit. It denies, for that sandbox only, the hosts the caller lists
in `deny_hosts`, port 80 of every host, `localhost`, `host.docker.internal`, the private, loopback and link-local
networks and the cloud metadata address, and proves that before the work starts. Its proof also fails when a
credential of its kits would go to a wildcard domain, in a kit or in sbx's bindings file. See
[Open network](step-protocol.md#open-network).

sbx sets `GH_TOKEN` in a sandbox to a proxy-managed placeholder. A step that must not reach GitHub with whatever
the proxy holds for it lists GitHub's hosts in `deny_hosts`.

## Telemetry and non-essential traffic

The kits configure each agent not to send telemetry at all. This matters because under `balanced` the telemetry
hosts may be open, and Anthropic metrics can go through `api.anthropic.com`.

### sbx's own telemetry (`T`)

sbx's CLI and daemon send usage data to Docker unless you turn it off. The dashboard turns it off when it starts,
and `aisbx up`, `run`, `status`, `stop` and `rm` before they run, while the setting still has sbx's default.
Each says so once (the dashboard in its status line, a headless run on stderr). A value you set yourself stays. Press `T`
(or *Settings* in the window's header) and choose *telemetry*: `↵` turns it on or off again. A running daemon follows the change after
`sbx daemon restart`. Without the dashboard:

```console
$ sbx settings set telemetry.disabled true
$ sbx daemon restart
```

`SBX_NO_TELEMETRY=1` in sbx's environment turns it off too, but the setting does not show that. `aisbx` and
`aisbx-ui` set it for every `sbx` they start, unless it already has a value; set `SBX_NO_TELEMETRY=0` before you
start them to leave it to the setting.

### The Claude kits' switches

All three Claude kits set these variables in their image:

| Variable | Turns off |
| --- | --- |
| `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` | the umbrella: metrics, error reports, `/feedback`, surveys |
| `DISABLE_TELEMETRY=1` | usage metrics |
| `DISABLE_ERROR_REPORTING=1` | error reports to a third-party tracker |
| `DISABLE_FEEDBACK_COMMAND=1` | `/feedback`, which uploads the conversation **including code** |
| `DISABLE_BUG_COMMAND=1` | `/bug` and `/share` |
| `CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY=1` | the session-rating prompt |
| `DISABLE_GROWTHBOOK=1` | remote feature flags from `cdn.growthbook.io` |
| `DO_NOT_TRACK=1` | the cross-tool convention |
| `DISABLE_AUTOUPDATER=1` | the background updater only; `claude update` still works |

**Keep every variable, not only the umbrella:** a release can narrow what the umbrella covers.

#### Install hooks

Each install hook that runs `claude` sets the same variables, so a create sends no telemetry.

#### Re-derive the list

After a Claude Code upgrade, list the switches the binary knows:

```console
$ strings "$(readlink -f "$(command -v claude)")" \
    | grep -oE '\b(DISABLE_[A-Z0-9_]+|CLAUDE_CODE_[A-Z0-9_]+|DO_NOT_TRACK)\b' | sort -u
```

`DISABLE_NON_ESSENTIAL_MODEL_CALLS`, which hardening guides recommend, does not exist.

### Deliberately left on

- **The official plugin marketplace.** See [Plugins](agents.md#plugins-and-the-official-marketplace).
- **WebFetch's domain safety check.** It sends only the target hostname to `api.anthropic.com`.
- **Local transcripts** in `~/.claude/projects/`. They stay on the machine. Set `CLAUDE_CODE_SKIP_PROMPT_HISTORY=1`
  to keep no history.

### Other agents

- OpenCode: config settings, see [OpenCode](agents.md#opencode).
- Codex: config keys, see [Codex](agents.md#codex).
- agy has no switch, so its kit denies its log sink. See [Antigravity](agents.md#antigravity-agy).

## Blocked hosts

Keep one sandbox off hosts that the policy or a kit would open. Type them in the create wizard's *Blocked hosts*
field under *More options*, separated by spaces or commas. Wildcards are allowed. A deny beats every allow, also
`web`'s `**`, and a rebuild keeps it.

To add or remove one later, use `sbx policy`:

```console
$ sbx policy deny network --sandbox my-sandbox ads.example.com
$ sbx policy rm network --sandbox my-sandbox --resource ads.example.com
```

## What a sandbox can still reach

No setting closes these. Each paragraph says what aisbx does, what you can do and what stays open. This was reviewed
from the code and docs for sbx 0.55.0, not measured live, unless a paragraph names a version.

- **The model API.** The kits allow the model host of the backend, and the agent talks to it.
  Every file the agent reads, every tool result and the instructions go there. A [local engine](local.md) keeps this
  on your machine; the local kits can still allow other hosts, so check the allow-list. What the model API receives
  stays open for every other backend.
- **The provider's terms.** Retention and training rules of the provider apply to the prompts, also upstream behind a
  LiteLLM gateway. Read the terms of the tier you use ([Accounts](accounts.md)). aisbx cannot verify or change them.
- **Uploads by the agent.** The kits set the switches under [The Claude kits' switches](#the-claude-kits-switches),
  [Other agents](#other-agents) and [sbx's own telemetry (`T`)](#sbxs-own-telemetry-t). A harness update, a new
  command or your own override can still upload. Pi's `/share` uploads a session as a GitHub gist whenever GitHub is
  reachable ([Pi](agents.md#pi)); block GitHub to stop it. Whether a future version adds an upload is not measured.
- **Tools and flags that miss a process.** Vendor-side tools such as WebSearch run at the vendor and pass with the
  model request, so a host deny does not stop them; not measured here. `--tools`, `--no-tools` and `--strict-mcp`
  ([`aisbx run`](headless.md#aisbx-run)) hold for the one process they start; another process in the sandbox is not
  bound. Only a deny rule ([Blocked hosts](#blocked-hosts)) holds for every process.
- **The sbx MCP gateway.** A sandbox keeps the gateway's own tools even with no server chosen; whether they appear on
  0.55.0 is not measured. A reused sandbox keeps the MCP mode it was created with, and a later `--mcp` or a load with
  `t` can add servers. To change the mode, recreate the sandbox ([MCP servers](sandboxes.md#mcp-servers)).
- **Data in GET requests.** A request to an allowed host can carry data in its path and query, and method rules do not
  stop that ([Rules for part of an API](#rules-for-part-of-an-api)). Remove hosts the work does not need and narrow
  the routes of the rest. Whether a host logs such requests is not measured.
- **Your public IP.** Every allowed host sees the public address of the machine that runs sbx, because the proxy runs
  on the host. A VPN or your organization's network may change that address; aisbx cannot hide it. Not measured.
- **Cookies on localhost.** Browsers do not separate cookies by port, so a server an agent wrote and you published
  with `p` ([Ports](sandboxes.md#ports-p--u)) can read the cookies of your other `localhost` apps. Open such ports in
  a separate browser profile. Not measured here.
- **Work budgets.** The task timeout and the step concurrency limit work and parallel steps, not connections. Many
  connections can still strain your network. sbx 0.47 stalled connections in the article this review follows; no
  current stall is measured.
- **What stays after removal.** Give each unattended run a fresh name (`--name "ci-$BUILD_ID"`) and add
  [`--tmpfs-volumes`](headless.md#up---tmpfs-volumes) so new kit volumes stay in RAM. Older disk volumes stay, and so
  do workspace files and logs. A reused name can show the old policy log, and sbx gives the kept volumes to a
  sandbox of the same name (measured on sbx 0.56.0). `aisbx rm --volumes NAME` deletes them.
- **The token that publishes the result.** A tool that publishes what the agent wrote needs its own fine-grained
  token, limited to the intended repositories and without workflow write. Keep it out of the sandbox and out of
  sbx's bindings. aisbx cannot check what that token may do.
