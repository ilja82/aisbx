# Working with sandboxes

[← Back to the README](../README.md)

The everyday tasks of the dashboard, one section each. [Without the dashboard](#without-the-dashboard) gives the plain
`sbx` commands.

## Names, kits and rebuilds

Each sandbox has a name, a set of kits, and a container that sbx builds from those kits.

### Names

- The **label** is the text you type, or a generated one such as `OpenCode · LiteLLM acme (RTK, JDK25)`. Press `r` to
  change it. The [status line](addons.md#status-line-inside-the-sandbox) prints it.
- A generated label follows the sandbox: when you add or remove kits, or change its account, the dashboard and
  `aisbx up` make the label again. A label you typed stays as it is.
- The **sbx name** is `<backend>-<folder>`, with `-2`, `-3` for repeats.
  The dashboard sets it. It allows only letters, digits, dots and hyphens, so put free text into the label.
- sbx does not tell sbx names apart by upper and lower case when it creates a sandbox. So a name that another
  sandbox has in other case counts as a repeat: next to `claude-anthropic-proj`, the folder `Proj` gets
  `claude-anthropic-Proj-2`. Every other `sbx` command needs the exact name.

### Adding and removing kits (`e`)

Press `e` to add or remove kits. *Apply* asks first, then [rebuilds](#rebuilding-r) the sandbox with the new kits.
sbx adds a kit only when it creates a sandbox: it deprecates `sbx kit add`, and has no "kit remove". The rebuild keeps
the workspace files, and the session history where the backend keeps it in kit volumes (see [Rebuilding](#rebuilding-r));
what you installed in the sandbox is lost.

`pkg-cache`, `claude-acp` and `opencode-acp` are not offered: they are headless only, and the ACP kits are for
[`aisbx step`](step-protocol.md#acp-kits) alone.

### Rebuilding (`R`)

Press `R` to delete the sandbox and create it again with the same name, workspace and kits. Rebuild to apply a kit
change, to remove a kit, or to leave detached mode.

A rebuild deletes the container and everything you installed in it. It keeps the workspace files, the `/login`, a
named setup token, and the agent's session history where the backend keeps it in kit volumes, as the Claude Code
backends do: sbx keeps a sandbox's kit volumes under its name, and the new sandbox of the same name gets them back.
A sandbox that an sbx older than 0.56.0 created loses it
([Sandboxes an older sbx created](#sandboxes-an-older-sbx-created)). Codex, OpenCode, Pi and Antigravity keep the history in the container, and a sandbox with its volumes in memory keeps
it there, so a rebuild loses it; the confirmation says so. It carries over
published ports (a stopped sandbox's too), clone mode, the skills mode, the MCP servers the sandbox has loaded, the CPU
and memory limits, the [page size](#memory-page-size), the sandbox's own folders
([`f`](#a-sandboxs-own-folders-f)), `sbx mount` folders, the sandbox's own network rules and detached mode. The
confirmation names each one.

#### Sandboxes an older sbx created

sbx 0.56.0 keeps the kit volumes of a sandbox that an older sbx created, but it does not list them in `sbx volume ls`
and gives them to no new sandbox. A rebuild of such a sandbox loses the agent's earlier sessions, and a deleted one
does not get them back. The rebuild, delete and kits confirmations say so. sbx has no command that deletes this
storage.

sbx also refuses to create a sandbox again under the same name from the same kit folder:

```console
error: sandbox "<name>" has Kit storage at "/home/agent/.claude/projects" retained by an earlier sbx version whose
ownership cannot be verified; it is kept unchanged. Create the sandbox under another name to start with empty storage
```

The dashboard and `aisbx up` then create it once more, from copies of the kits that keep volumes, in the `relocated/`
folder of the aisbx state folder. The sandbox keeps its name and starts with empty storage, and later rebuilds use the
copies again. The job window and stderr show both tries. A kit from another folder is a new kit source for sbx, so
the refusal comes only where the kit folder has not moved: a checkout, `AISBX_HOME`, or an archive unpacked to the
same folder. A Homebrew upgrade moves the kits to a folder of the new version. Without the dashboard, create the
sandbox under another name, or from a copy of the kit folder:

```console
$ sbx create --name <name>-2 <kit folder> <workspace>
```

#### Limits

- **A sandbox whose folder is gone is not rebuilt.** Restore the folder, or delete the sandbox.
- **A sandbox on your home folder, or on a folder that holds it, is not rebuilt.** sbx no longer creates such a
  sandbox, and the rebuild would delete it first. It keeps running as it is. Create a sandbox for a project folder
  instead. To keep the home folder, let sbx mount it first: `sbx settings set mounts.allowSensitiveState true`. The
  agent can then read sbx's own files and the credentials under your home folder. The dashboard does not create a
  sandbox there either.
- **A sandbox whose name another sandbox has in other upper and lower case is not rebuilt.** sbx would refuse to create
  it again ([Names](#names)). Delete the other sandbox first.
- **A kit change that removes a feature another kit needs is not rebuilt.** A kit can name the features it needs in
  `requires:` and the features it gives in `provides:`. When you remove the only kit that provides what a kept kit
  requires, sbx would refuse to create the sandbox again. Keep that kit, or remove both.
- **Right after a kit change, `R` and `e` wait a moment.** The dashboard rebuilds from the kits sbx reports, and sbx
  reports a new kit only at the next refresh. Until then, both keys say so and do nothing. Try again after a few
  seconds.

### Update detection (`⟳`)

A kit edit never reaches an existing sandbox. The dashboard marks a sandbox that a rebuild would change, and the
details quote the kit's newest lines from `kits/<kit>/changes.txt`.

| Mark | Meaning |
| --- | --- |
| `⟳ update ready — press R` | a kit the sandbox was built from has changed |
| `· extern` | the sandbox was not built from these kits: you can start, stop and delete it, but not edit its kits |

### What aisbx remembers

aisbx remembers only what sbx does not report: labels, clone mode, the skills mode, start folders, kit hashes and UI
preferences. Clone mode it also reads back from sbx, which mounts the workspace of a clone-mode sandbox at
`/run/sandbox/source`, so a rebuild keeps it also without the record. It also keeps the MCP servers chosen at creation, for a sandbox whose MCP gateway sbx does not report. It never stores a token. The registry is
`${XDG_STATE_HOME:-~/.local/state}/aisbx/registry.json` (`%LOCALAPPDATA%\aisbx\state\` on Windows). The
generated kits are next to it, in `tokens/` and `models/`. You can delete all of it: labels fall back to sbx names,
and the next rebuild writes the generated kits again. Deleting `registry.json` also forgets which clipboard switches
aisbx has handled, so a switch you turned off can be turned on again at the next start
([The host clipboard](#the-host-clipboard-t)).

## Ports (`p` / `u`)

A dev server in a sandbox is unreachable from the host until you publish a port. Press `p` and type the spec, then
open the URL that `4 Ports` lists. Press `u` to remove a port. The create wizard also takes ports.

| Spec | Binds |
| --- | --- |
| `8080:3000` | host 8080 to sandbox 3000 on IPv4, so `http://localhost:8080` works |
| `8080:3000/tcp` | host 8080 to sandbox 3000 on IPv4 and IPv6 |
| `3000` | a host port the OS picks, which changes on every restart |

Make the service listen on `0.0.0.0`. Keep the sandbox running with [`b`](#keeping-a-sandbox-running-b).

A stopped sandbox keeps its ports. The Ports tab lists them as `inactive`, and they work again when the sandbox starts.
A port whose host port the OS picks gets a new one at that start. `p` on a stopped sandbox starts it and publishes the
port. Then the sandbox stops again soon after, unless you keep it running with `b`.

## Keeping a sandbox running (`b`)

A sandbox stops about half a minute after its last session. Press `b` to keep it running, for example for a dev
server. This **detached mode** lasts across stop and start, and the row says `running · background`. Press `s` to
stop the sandbox. To leave detached mode, rebuild: `b` offers it (`auto-stop` in the footer).

## Requests held for approval (`y`)

A sandbox can hold a network request until you answer it ([Network policy](network.md#network-policy)). The header
shows `⚑ N approvals waiting`.

1. Press `y`. The list shows each request with its sandbox, destination and reason.
2. Press `a` or `↵` to allow it, or `d` to dismiss it. In `aisbx-ui`, click *Allow* or *Dismiss*.

**Allow** adds a rule for that host and port to the asking sandbox only, shown as `approved` in its Network tab.
**Dismiss** keeps the host blocked, and the next attempt asks again. To remove an allowed rule, run
`sbx policy rm network --sandbox <name> --resource <host:port>`.

![The approvals screen: one request of claude-anthropic-my-project to registry.npmjs.org:443, held because no rule allows it, with the keys a to allow and d to dismiss.](images/tui-approvals.png)

## Prune stopped sandboxes (`P`)

Press `P` to delete **every stopped sandbox on the host**. A running sandbox is never deleted. The confirmation lists
each sandbox that will go, with the size of its container's own files. It then gives what `sbx df` counts in unused
images, containers and volumes on the host, and the size of the kit registry cache. That count is sbx's estimate:
`sbx prune` alone frees less. A size that sbx cannot measure is left out.

| Deleted | Kept |
| --- | --- |
| the container | workspace files |
| sandbox-scoped secrets | named tokens, the `/login`, the skills store, kit volumes (the session history) |
| [kit images no sandbox runs](#unused-kit-images), and older base images without a tag | the base images in use, and every tagged one, such as `docker/sandbox-templates` |

The confirmation also offers to delete the kit volumes that sbx keeps from sandboxes you removed before, with their
size. Tick *Also delete the … kit volumes* with `o` or a click. The volumes of the sandboxes that this prune deletes
stay until the next prune, or until [`aisbx prune-volumes`](headless.md#aisbx-ls-status-stop-rm-prune-images-and-prune-volumes).

## Unused kit images

sbx builds one image for each set of kits a sandbox uses. `sbx rm` and `sbx prune` keep that image, so each deleted
sandbox and each rebuild with other kits leaves one behind. Most are small, but one can hold several GB.

The dashboard removes these images in the background after a delete (`d`), a prune (`P`) and a rebuild (`R`). In
scripts, run `aisbx prune-images` ([Headless](headless.md#aisbx-ls-status-stop-rm-prune-images-and-prune-volumes)).

An image is removed only if all of these are true:

- each of its tags is a kit image: `sandbox-kit-assembled:…` or `sbx-kit-src:…`;
- no container of any sandbox runs it or another image of its kit set;
- it is at least one hour old, so another create can still use it.

sbx builds a removed image again at the next create with the same kits. This takes time, but loses no data.

Then aisbx runs `sbx template prune`, which removes the base images that have no tag and that no sandbox uses, at
least one hour old. An example is an older `docker.io/sbx/shell` that a newer pull replaced. sbx keeps every image
that a sandbox or a kept image needs, every tagged image and every saved template. Preview it with
`sbx template prune --dry-run`.

## Always starting on the current agent

An agent updates itself only for its next launch. So `↵` prepares the sandbox first:

1. It writes the label for the status line.
2. It links the [store skills](skills.md#switches) that are on for the sandbox, then, with the deprecated
   [`host-skills`](addons.md#host-skills-read-only), the host's skills.
3. On an OpenCode or Pi sandbox on a connection, it writes the
   [model list](litellm.md#the-gateways-model-list) and your picks into the agent's config.
4. It updates the agent ([OpenCode](agents.md#opencode) has its own version rule).

The update takes about 2 s when nothing is new. If it fails, the agent starts on what it has. `aisbx --no-update`
skips only the update. `x` skips all four steps.

## Mounting a folder above the current one

Use this to start the agent in `~/repo/api` but mount all of `~/repo`.

1. In the create wizard, press `↵` on the *Starts in* row.
2. Choose `..`: *mount `~/repo` instead*.
3. Go back into `api` and choose **Use**.

The sandbox mounts `~/repo` and takes its name from it. It shows under *This folder* in `~/repo/api`. `..` never goes
up to your home folder. You cannot change the mount of an existing sandbox.

## Opening the agent in a subfolder (`w`)

Use `w` when the workspace holds several projects, to open the agent in one of them with its `CLAUDE.md`, settings
and session history. Press `w`, pick the folder, and choose **Start here** or **Use, don't start**.

The mount does not change, so the agent can still `cd ..`. The choice survives a rebuild and shows under the label as
`› <folder>`. A deleted folder falls back to the workspace root. `w` works for every sandbox with a host folder.

### How the start folder works

The dashboard starts the agent with `sbx run --name <sandbox> --workdir <dir>`. sbx runs the kit's own launch
command there, with its flags. Claude Code opens the folder without a trust prompt.

## Editor and app integrations (VS Code, IntelliJ, Claude Desktop)

Every sandbox is an SSH target at **`<sbx name>.sbx`**. Press `o` to list the ways in. The first time, choose *Set up
SSH now*. After you upgrade sbx, run `sbx setup ssh` once more: sbx then writes its newest configuration, which keeps
crafted host or user names from running commands on an older OpenSSH client.

| App | What `o` does |
| --- | --- |
| Terminal | hands the terminal to `ssh <name>.sbx` (`sftp` and `scp` work the same way) |
| VS Code | runs `code --remote ssh-remote+<name>.sbx <workspace>`; needs the [Remote - SSH](https://marketplace.visualstudio.com/items?itemName=ms-vscode-remote.remote-ssh) extension |
| Cursor | the same, with `cursor` |
| IntelliJ IDEA / JetBrains | prints what to enter in JetBrains Gateway → *New connection → SSH*: host `<name>.sbx`, user `agent`, the project path |
| Claude Desktop | prints what to enter under *environment drop-down → + Add SSH connection*: **SSH Host** `<name>.sbx`, port and identity file empty |

- VS Code and Cursor open the workspace by its host path. In JetBrains Gateway and Claude Desktop, open the folder
  that the row's steps name: their folder picker may start in `/home/agent`.
- Under `deny-all`, add the `remote-dev` kit, at creation or with a rebuild. The editor downloads its server into the
  sandbox, and the kit allows only those download hosts (`kits/remote-dev/remote-dev.yaml`).

### Other SSH apps

Other SSH apps, such as T3 Code and Orca (user `_default_user_`), connect the same way. `o` does not list them.

`sbx setup ssh --auto-create` (macOS and Windows) adds connections to ChatGPT and Claude Desktop. Quit both apps
first. Each connection creates its own [mountless sandbox](#mountless-sandboxes), not a way into the selected one.
`sbx setup ssh remove` takes the connections out and keeps the sandboxes.

## The host clipboard (`T`)

sbx's own default keeps sandboxes away from your clipboard. On a new install, the first start of `aisbx` or
`aisbx-ui` turns each of the two switches below on and says so once. A new install is a state folder that has no
`registry.json` yet. Where an earlier aisbx ran, the first start of this version leaves both switches as they are and
says once that `T` turns them on. The headless commands (`aisbx up`, `run`, `step`, `ls`, `status`, `stop`, `rm`)
never change them.

aisbx handles each switch once: it records the switch in `registry.json` in its state folder and never reads or sets
it at start again. It turns a switch on only where sbx reports its default (off) and no environment variable sets
it. A value stored with `true`, or set through the environment, is left as it is. On a new install, a `false` that
you set before the first start looks like sbx's default, so it is turned on once; switch it off again after that
start. A switch that sbx refuses to set is recorded too and not tried again: turn it on with `T`. A switch that could
not be read is tried again at the next start.

If `registry.json` exists but cannot be read, aisbx leaves both switches alone and warns. If the record cannot be
saved, aisbx may handle the switch again at the next start. Switch one off with `T` (or *Settings* in the window's
header) or with `sbx settings set <key> false`. The *Settings* screen reads the live values. The switches apply to
every sandbox on this host:

- **Clipboard copy** lets a sandbox copy text to your clipboard: a copy in Codex, for example, then reaches the host.
  While it is on, any process in any sandbox can put text on your clipboard.
- **Image paste** lets `Ctrl+V` paste a screenshot or another image from your clipboard into an agent such as Claude
  Code or Codex. While it is on, a process in a sandbox can read the image on your clipboard when you paste. Running
  sandboxes follow a change within seconds.

Pasting text needs neither setting: the terminal sends it. Without the dashboard:

```console
$ sbx settings set clipboard.textCopy false     # true turns it on again
$ sbx settings set clipboard.imagePaste false
```

## FUSE filesystems (`T`)

sbx gives every new local sandbox `/dev/fuse` and the `SYS_ADMIN` capability, so a process in it can mount FUSE
filesystems. Press `T` (or *Settings* in the window's header) and turn *FUSE* off to create sandboxes without them.
Then root in a new sandbox cannot mount anything, also no tmpfs or overlay, and the `host-npm` and `host-pip` addons
mount no package cache.

The setting reaches only sandboxes created after the change. An existing sandbox keeps what it was created with, also
after a restart; a rebuild (`R`) creates it again with the current setting. Without the dashboard:
`sbx settings set sandbox.fuse false`.

## Claude in Chrome and Remote Control (`T`)

Two settings let Claude Code in a sandbox reach past it, for every sandbox on this host. Both are off by default.
Press `T` (or *Settings* in the window's header) to turn one on:

- **Claude in Chrome** lets Claude Code read and act in the tabs of Chrome on this computer. Install the Claude in
  Chrome extension in Chrome and sign in to it with the account of the `/login`. Your organization must allow the
  extension. In the session, run `/chrome` and turn on *Enabled by default*: the sessions you start after that use
  Chrome. To start one session with it, run `sbx run --name <sandbox> -- --chrome`.
  Turning the setting off blocks new browser connections, also from running sandboxes. A connection that is already
  open stays: end its Claude browser session to take that access back.
- **Remote Control** lets you drive a session from claude.ai or the Claude app with Claude Code's `/remote-control`.
  The proxy signs the connection in with the credentials it keeps on this computer. Environment variables and MCP
  configuration sent from the remote side do not reach the sandbox. A change reaches running sandboxes.

Only a `claude-anthropic` sandbox can use them. Both need the `/login` sign-in through claude.ai: Claude Code turns
Chrome off without it, and Remote Control takes no API key. Only that kit also allows `bridge.claudeusercontent.com`,
the WebSocket bridge of Claude in Chrome ([Egress](network.md#egress)). Without the dashboard:

```console
$ sbx settings set claude.chrome true          # false blocks new browser connections
$ sbx settings set claude.remoteControl true
```

## Deleting a sandbox (`d`)

Press `d` to delete the selected sandbox. Your workspace files stay. sbx keeps the sandbox's kit volumes, which hold
the agent's session history, so a new sandbox of the same name and kit gets them back. To delete them too, tick
*Also delete the agent's earlier sessions* with `o` or a click before you confirm. The box shows only where sbx lists
volumes for the sandbox: sbx lists none for a sandbox that an sbx older than 0.56.0 created, and gives its volumes to
no new sandbox ([Sandboxes an older sbx created](#sandboxes-an-older-sbx-created)).

```console
$ sbx volume ls --sandbox <name>              # the volumes sbx keeps for it
$ sbx rm --force <name>
$ sbx volume rm -f $(sbx volume ls -q --sandbox <name>)
```

## Post-quantum TLS (`T`)

The sbx CLI and its daemon offer post-quantum key exchange in the TLS connections they make. A firewall or a
TLS-inspecting proxy that cannot handle it drops or stalls those connections. Then press `T` (or *Settings* in the
window's header) and turn *Post-quantum TLS* off. The daemon follows after `sbx daemon restart`; the dashboard does
not restart it for you. Without the dashboard:

```console
$ sbx settings set tls.postQuantumKeyExchange false   # true turns it on again
$ sbx daemon restart
```

## MCP servers

sbx registers [MCP](https://modelcontextprotocol.io) servers on the host and lends them to sandboxes. The host keeps
each server's OAuth token. Register a server, then tick it in the create wizard, or load it into a sandbox later
with `t`. A rebuild loads the same servers again.

When no saved answers apply, the wizard starts with *No MCP servers* ticked. Its *MCP servers* row, under *More options*, has three answers:

- **No MCP servers ticked (the default):** the agent gets no server and no tools to find or add one
  (`sbx create --static-mcp none`). You can still load a server later with `t`.
- **Nothing ticked:** untick *No MCP servers* to turn MCP on: the agent gets tools to find and attach the host's
  registered servers itself (dynamic mode).
- **Servers ticked:** the agent gets only those servers (static mode). Ticking a server unticks *No MCP servers*.

The wizard remembers this answer like the others ([Remembered answers](dashboard.md#remembered-answers-and-checks)),
and sandboxes that already exist keep what they have. When none of the remembered servers is in the host's list yet,
the wizard starts with *No MCP servers* ticked. `aisbx up` also starts without MCP; `--mcp` turns it on
([`up` options](headless.md)). See [`mcp-default`](deprecations.md#mcp-default).

Press `t` on a sandbox to see the servers registered on this computer and which of them the sandbox has loaded.
Space loads or unloads the one under the cursor: a running agent gets or loses its tools at once, a stopped sandbox
at its next start, and the change lasts across restarts. The screen names the mode: static gives the agent the
loaded servers only, dynamic also lets the agent load any registered server itself. A server that is no longer
registered stays listed under its own heading until you unload it. The details pane's *mcp* row shows the same.

```console
$ sbx mcp add notion --url https://mcp.notion.com/mcp                      # remote, OAuth discovered
$ sbx mcp add gh --command npx --args @modelcontextprotocol/server-github  # local stdio
$ sbx mcp auth notion                                                      # authorize, host-side
$ sbx mcp load notion --sandbox my-sandbox                                 # what t does
```

## Host folders (`F`) and `companion.json`

A sandbox can mount more folders beside its workspace, each at its own host path:

- **The folders the workspace's `companion.json` names**, for a public repo with a private companion repo. The public
  repo is read-write. Each related folder is `read` (the default) or `write`, as `access` says. Paths are relative
  to the workspace.
- **The host's own list**, for every sandbox. Press `F` to edit it. Give each folder a one-line purpose and choose
  read-only or read-write. Each folder has a switch for all sandboxes: see
  [Switching host folders on and off](#switching-host-folders-on-and-off).
- **The wizard's *Mount a folder…***, for one sandbox. Pick each folder in the folder picker. A picked folder is
  read-only until you pick read-write on its row. A rebuild mounts them again.
- **The sandbox's own list**, for one sandbox. Press `f` on a sandbox to change it. See
  [A sandbox's own folders](#a-sandboxs-own-folders-f).

A `companion.json` looks like this:

```json
{"public": "../my-project", "related": [{"path": "../knowledge-base", "purpose": "…", "access": "read"}]}
```

The agent's instructions file names each folder, its access and its purpose. A change reaches a sandbox at its next
create or rebuild. Read-only holds also for `sudo` in the sandbox. aisbx never mounts a missing folder, one inside the
workspace, your home folder or a folder above it, or a folder that holds credentials. The folder picker refuses such
a folder and says why, and the wizard's Review names each one from the lists.

### Approving the `companion.json` folders

aisbx mounts a folder that `companion.json` names only after you approve it. Each folder is **approved** (mounted),
**declined** (left out, with a note in the Review) or **undecided**. No sandbox is created or rebuilt on the workspace
while one folder is undecided: the wizard's Create and a rebuild say which folders are left.

- **In the wizard**, the Workspace step lists each folder of `companion.json` with its access and its state. `Space`
  (or a click in the GUI) approves it; again declines it. The create keeps the decisions.
- **Later**, press `F`: the folders of the `companion.json` of the dashboard's folder are listed under
  *companion.json*. `Space` (a switch in the GUI) approves or declines one at once; a sandbox gets the change at its
  next create or rebuild.
- **Headless**, see [`aisbx folders companion`](headless.md#approving-companionjson-folders).

aisbx keeps each decision in `companion-approvals.json` in its state folder, per `companion.json` path. A second
sandbox of the same project does not ask again. When `companion.json` changes, a folder whose path and access stay the
same keeps its decision; a new folder, or one with another path or access, asks again. A project moved or cloned to
another folder asks again. A `companion.json` that does not parse mounts none of its folders and blocks nothing. A
mountless sandbox and `aisbx up --no-host-folders` mount none of them and need no decision.

A folder without a decision that a sandbox of the workspace mounts already, with the access the folder asks for or
more, counts as approved ([`companion-preapproval`](deprecations.md#companion-preapproval)). A folder that such a
sandbox mounts read-only still asks when it asks for read-write.

### Switching host folders on and off

Each folder of the host's list is on or off for all sandboxes. A folder you add starts **off**. A folder that is on
is mounted into every new or rebuilt sandbox. Folders listed by an aisbx without switches stay on, so they are still
mounted as before.

- On the `F` screen, `Space` on a folder switches it for all sandboxes. `[x]` marks a folder that is on. In the GUI,
  each folder has a switch at the right edge.
- The create wizard lists the host's folders on its Workspace step, each ticked as its switch for all sandboxes says.
  Tick or untick one for this sandbox alone. A choice that differs is marked *set here* (*Own* in the GUI), and
  Review names the host folders the sandbox mounts.
- On the `f` screen of an existing sandbox, the host's folders are listed under *Host folders (F)* with this sandbox's
  state. `Space` switches one for this sandbox. *Apply* saves it and asks to rebuild, as for its own folders.
- A sandbox keeps its own choices in the host's list file (`mounts.json` in the aisbx state folder), by sandbox name.
  A rebuild mounts the same folders. A choice in the dashboard equal to the switch for all sandboxes is not kept;
  one from `aisbx up --folder-on` or `--folder-off` is. Changing the switch for all sandboxes keeps the choices of
  each sandbox, and so does a new path for a folder on the `F` screen. Deleting the sandbox in aisbx drops its choices.
- A folder that is switched off for a sandbox can still be added to that sandbox with *Mount a folder…* or `f`.
- Headless, `aisbx folders on DIR` and `aisbx folders off DIR` switch a folder for all sandboxes, and
  `aisbx up --folder-on DIR` or `--folder-off DIR` for the new sandbox alone ([Extra folders](headless.md#extra-folders)).

### Git folders

A folder of the host's list can be a git checkout that aisbx clones for it. Add one headless:

```sh
aisbx folders add ~/libs/api --git https://github.com/team/api --subpath docs --sync-every 30
```

- `--git REPO` clones the repo into the folder, which must be missing or empty. A failed clone leaves the folder and
  the list as they were. The clone runs no git hooks, never asks for a password and keeps a token only in git's
  environment. A `file://` URL with an absolute path is a repo on this computer.
- `--subpath SUB` mounts only that folder of the checkout into the sandboxes. It must stay inside the repo.
- `--sync-every MINUTES` (1 to 1440) syncs the folder that often (see below). Without it, the folder syncs only when
  you start it.

The `F` screen marks a git folder `git` (*· git* in the GUI). `↵` on it (*Edit* in the GUI) shows its **Sync every**
field: minutes from 1 to 1440, or empty for off. Another value is refused and nothing is saved. A local folder has no
such field.

### Syncing a git folder

The `F` screen offers **Sync** for a git folder: `s` on its row, or the *Sync* button. A local folder has no Sync.

- Sync fetches the folder's repo, the same way and with the same safeguards as the first clone (no git hooks, no
  password prompt, a token only in git's environment), and then moves the checkout's branch forward. It only
  fast-forwards: no merge, rebase or reset.
- Sync runs git on your computer in a checkout that a sandbox may have changed. So it refuses to run while a running
  sandbox can write the checkout's `.git` folder: one that mounts the folder read-write without a sub-path, or that
  holds it in its workspace or another read-write folder. Stop that sandbox, or mount the folder read-only, then
  sync again. A sandbox with the `.git` folder mounted read-only does not count.
- Sync also refuses a checkout whose own `.git/config` sets a key other than the ones `git clone` and everyday git
  commands write (the remotes, the branches, `user.name`, `core.autocrlf`, …), because a key such as
  `core.fsmonitor`, `core.sshCommand`, `url.<base>.insteadOf` or `include.path` can start a program on your computer
  or send the fetch elsewhere. The error names each key; check `.git/config`, remove the key, then sync again.
- When it ends, the status line says *updated to* the new short commit id, or *already up to date*. Sync runs in the
  background; the dashboard stays usable, and a second Sync of the same folder is refused until the first one ends.
- The checkout stays as it is, with an error that names the folder and the reason, when the fetch fails, the folder
  is missing or is no git checkout, it is on no branch (detached `HEAD`), its branch has commits of its own, or
  uncommitted changes are in the way. Commit, move or drop them yourself, then sync again.
- aisbx clones a git folder without its history. The first Sync fetches that history once, which takes longer and
  uses more disk for a big repo.
- Sync runs when you start it, and for a folder with an interval when that interval is due: while the dashboard or
  the GUI is open, on any screen, a folder syncs once its last fetch is that many minutes ago. A timed sync reports
  like Sync, but says nothing when the folder is already up to date. A failed one is tried again after its interval.
  Nothing syncs while no dashboard runs, when the screen opens, at create or rebuild, or from a headless command.
- A sandbox mounts the checkout folder itself, so a running sandbox sees the update at once, also an agent in the
  middle of a task. A folder that leads out of the checkout after a sync is left out with a note at the next create
  or rebuild.

### A sandbox's own folders (`f`)

Press `f` on a sandbox to see the folders it mounts beside its workspace: the ones picked with *Mount a folder…* when
it was created, and the ones added here later. In the GUI this is *Sandbox folders* under *Setup*.

- Type a folder or pick it with *Browse…*, choose read-only or read-write, and press *Add*. The folder is checked as at
  creation: it must exist, lie outside the workspace and not be on the host's list already.
- On a listed folder, `←` / `→` switches its access and `d` drops it. New folders are marked *(new)*.
- *Apply* saves the list and asks to rebuild the sandbox. The confirmation names the folders it mounts and the ones it
  stops mounting. sbx sets a sandbox's mounts when it creates it, so a change needs a rebuild. The rebuild keeps the
  workspace files, and the session history as [Rebuilding](#rebuilding-r) says. If you cancel, the list stays saved and the next rebuild mounts it.

To mount a folder into a running sandbox without a rebuild, run `sbx mount <name> <host-path>` on the host. aisbx
does not offer that itself, but a rebuild mounts these folders again.

**`.git` read-only.** Tick *`.git` read-only* in the create wizard. The agent can read the history but cannot commit,
check out, or change the hooks or config, so no hook it writes runs on your host. You cannot hide `.git` from the
agent. [Clone mode](#clone-mode) is the other way to keep your repo untouched.

## Clone mode

By default the agent edits your working tree. Tick **Clone mode** in the create wizard to give it a private clone in
the container, for example for parallel agents or untrusted code. Your repo is mounted read-only and gets a
`sandbox-<name>` Git remote. Clone mode needs a Git workspace, is fixed at creation, and survives a rebuild.

sbx serves the remote through its daemon socket, which only your user can reach, so a fetch needs the sandbox
running:

```console
$ git fetch sandbox-<name> && git log sandbox-<name>/<branch>
```

For a Git client that ignores the remote's `uploadpack` setting, `sbx settings set clone.legacyTcpRemote true` serves
it on a localhost TCP port instead, from the sandbox's next start. Other local accounts on the computer can then read
the repository. In that mode sbx publishes the remote's port 9418 itself, so `p` cannot take it, and a rebuild leaves
it out.

Deleting the sandbox also deletes the agent's commits that you have not fetched yet, so fetch first. The delete
confirmation says so and shows the command.

### Fetching your commits into a clone (`T`)

By default, `origin` in a clone-mode sandbox is your repository's own origin URL. Turn on **clone origin** in `T`
(the setting `clone.originFromSource`) to make `origin` your checkout on this computer, mounted read-only. Then commit
on this computer and run `git fetch origin` in the sandbox, and merge or rebase when you are ready. The setting
applies to every clone-mode sandbox from its next start.

## Mountless sandboxes

A mountless sandbox has no host folder. The agent works in `/home/agent/workspace`, and the files go with the sandbox:
copy them out with `sbx cp` before you delete it. The dashboard lists one as `no host folder (mountless)`, offers no
`w`, and rebuilds it mountless. It never creates one.

```console
$ sbx create --name scratch ./kits/claude-anthropic
$ sbx cp scratch:/home/agent/workspace/out.log ./
```

## Files host tools may run

The workspace is a folder on your disk. Some files in it run on your computer, not in the sandbox, when you use the
workspace: a git hook on the next commit, a filter or `core.fsmonitor` in `.git/config` on `git status`, a VS Code
task with `runOn: folderOpen` when you open the folder, a build file or a `package.json` script on the next build.
An agent in the sandbox can write all of them.

After [`aisbx step`](step-protocol.md#files-in-the-run-directory) and headless
[`aisbx run`](headless.md#aisbx-run), aisbx lists which of these files the work added, changed or removed:

- `.gitmodules`, `.vscode/tasks.json`, `.vscode/settings.json`, `.idea/**`, `.devcontainer/**` and `.husky/**`, at
  the workspace root, and a `.vscode`, `.idea`, `.devcontainer` or `.husky` there that is a symlink or a file;
- `.git/hooks/**` and `.git/config` of every repository in the workspace, also a nested one such as
  `sub/.git/config`, and the hooks and config of each submodule under `.git/modules/`;
- `.gitattributes`, `Makefile`, `makefile`, `GNUmakefile`, `build.gradle*`, `settings.gradle*`, `gradlew`,
  `gradlew.bat`, `gradle-wrapper.properties`, `pom.xml`, `pyproject.toml`, `setup.py`, `conftest.py`, `Cargo.toml`,
  `build.rs`, `.cargo/config.toml`, `.cargo/config`, `.npmrc`, `.envrc`, `.pre-commit-config.yaml` and
  `.devcontainer.json`, in any folder;
- each of these names in any case, such as `.VSCode/tasks.json`: a file system that ignores case, as on macOS and
  Windows, opens it for `.vscode/tasks.json`;
- a `.git` that is a file or a symlink, in any folder: it tells git where the repository is, so a changed `.git`
  can point git at another config with its own hooks and `core.fsmonitor`;
- `package.json` in any folder, when its `scripts` changed (a file that is no valid JSON or larger than 4 MiB
  counts on any change).

It skips every `node_modules` folder: what a package manager installed there is not checked. The list is not
complete: a tool can read other files, so treat a short list as no proof.

`aisbx step` writes the list to `host_run_files` in `report.json`. `aisbx run` prints it on stderr after the agent
ended, one line per file below one header line, and nothing when no such file changed.

The check only detects: it blocks and reverts nothing, and it does not tell a harmless change from a harmful one. It
reads the files as bytes, a symlink as its link text, and runs no git command or other tool on the workspace. It
compares the files before and after the work, so it misses a change the work reverted, and it also lists a change you
made on the host meanwhile. `aisbx step` compares after it removed the sandbox; `aisbx run` compares while the sandbox
still runs, so a process the agent left running can change a file after the check. It does not check the extra folders
or a mountless sandbox. Review the listed files before you commit, build or open the folder in an editor. While you read
them, open the folder in your editor's restricted mode, such as VS Code's Workspace Trust (*Don't Trust*): it then runs
no tasks and limits extensions and workspace settings. [Clone mode](#clone-mode) and [mountless
sandboxes](#mountless-sandboxes) keep the agent's files out of your working tree.

## CPU and memory limits

Every sandbox aisbx creates gets **4 CPUs and 4 GiB of memory**, and a rebuild keeps its limits. A small host gets
less: never more CPUs than it has, and never more memory than half the host. To set other limits, use
[`aisbx up --cpus N --memory SIZE`](headless.md) (`auto` takes sbx's default).

### Why 4 CPUs and 4 GiB

sbx's default gives each sandbox every CPU and half the memory, so two busy sandboxes can fill a 16 GiB host. A C
build and a Gradle build ran as fast at 4 CPUs and 4 GiB.

## Memory page size

The sandbox's kernel uses the page size of this computer where sbx has a kernel for it, else 4 KB pages. On Apple
silicon the default is 16 KB. Pick **4k** for a build tool that needs 4 KB pages: *Page size* under the wizard's
*More options*, or [`aisbx up --page-size 4k`](headless.md). The wizard shows the row only where this computer boots
more than one size: Apple silicon takes 4k and 16k, Linux on arm64 also 64k. The size is fixed at creation, and a
rebuild keeps it.

## Without the dashboard

| Task | Command |
| --- | --- |
| Add or remove a kit | rebuild with the new kits; sbx deprecates `sbx kit add` |
| Rebuild | `sbx rm --force`, then `sbx create` with the same name, workspace and kits |
| Kit volumes kept after `sbx rm` | `sbx volume ls --sandbox <name>`; `sbx volume rm -f <volume>` once the sandbox is gone |
| Publish a port | `sbx port publish <name> 8080:3000` |
| List or remove ports | `sbx port ls <name>`, `sbx port unpublish <name> 8080:3000` |
| Keep running | `sbx run --detach --name <sandbox>` |
| Answer a request | `sbx policy approval respond <id> --option allow` (or `dismiss`) |
| Prune | `sbx prune --dry-run`, then `sbx prune`; add `--filter until=168h` to keep what stopped in the last week |
| Disk use | `sbx df`; `--verbose` lists each image, container and volume |
| Remove a kit image | `sbx df --verbose` to find an image no container runs, then `sbx template rm --force <image id>` |
| Remove unused base images | `sbx template prune --dry-run`, then `sbx template prune --force` |
| Set the page size | `sbx create --page-size 4k …` at creation |
| Fetch your commits into a clone | `sbx settings set clone.originFromSource true`, then `git fetch origin` in the sandbox |
| Connect over SSH | `sbx setup ssh` once, then `ssh <name>.sbx` |
| Load or unload an MCP server | `sbx mcp load notion --sandbox my-sandbox`, `sbx mcp unload notion --sandbox my-sandbox` |
| Create without MCP servers (the wizard's default) | `sbx create --static-mcp none …` |
| A sandbox's own folders | `sbx create ./kits/claude-anthropic . ~/notes:ro` at creation; later, `sbx mount <name> ~/notes` |
| Host folders | `aisbx folders add ~/notes --purpose "..."` (`--write` for read-write), `aisbx folders on ~/notes`, `aisbx folders off ~/notes`, `aisbx folders ls`, `aisbx folders rm ~/notes` |
| A folder at a path of its own | `sbx create ./kits/claude-anthropic . ~/libs:/workspace/libs:ro` |
| `.git` read-only | `aisbx up --git-readonly` |
| Clone mode | `sbx run --clone ./kits/claude-anthropic` |
| CPU and memory | `sbx create --cpus 4 -m 4g ./kits/claude-anthropic .` |

