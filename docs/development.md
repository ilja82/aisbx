# Development

[← Back to the README](../README.md)

For contributors: the repository layout, how to build and test, and the sbx version the dashboard needs.

## Layout

```text
bin/unix/, bin/windows/   # the launchers aisbx and aisbx-ui: rebuild if stale, then run
bin/<platform>/build/     # the built binaries (gitignored)
Cargo.toml, Cargo.lock    # one Cargo workspace: core/, tui/, gui/; builds into target/
core/src/                 # aisbx-core: everything but the drawing, no UI library
core/assets/              # files the dashboard sends into sandboxes
core/tests/docs.rs        # checks every link and anchor in README.md and docs/*.md
tui/src/                  # aisbx, the terminal dashboard (Ratatui)
gui/src/                  # aisbx-ui, the desktop window (eframe)
kits/<name>/              # <name>.yaml, <name>.dockerfile, scripts under files/<topic>/
tests/                    # shell tests: kit-hooks/, repo-skills-test.sh, step-test.sh, workspace/layout-test.sh
tests/step/               # the step protocol's golden events, specs and reports (contract fixtures)
scripts/package.py        # packs a release archive; its test is scripts/test_package.py
.github/                  # CI and release workflows, Dependabot, issue templates
```

The modules in `core/src/`:

| Area                 | Modules                                                                                  |
|----------------------|------------------------------------------------------------------------------------------|
| Screens and input    | `app`, `actions`, `create`, `find`, `roster`, `insight`, `stats`, `repo_skills_ui`, `input`, `geom` |
| sbx and state        | `sbx` (every sbx call), `state` (`registry.json`), `bindings`, `job`                      |
| Kits and accounts    | `kits`, `tokens`, `litellm`, `models`, `model_fetch`, `model_picks`, `tmpfs`               |
| Sandboxes            | `model`, `folders`, `startdir`, `remote`, `terminal`, `skill_source`, `skill_repos`, `skill_select` |
| Scripts and tests    | `headless`, `step` (`aisbx step` and `aisbx doctor`), `step_relay` (the ACP pipe of an agent step; its tests drive the `aisbx-fake-acp` helper bin), `kit_build` (`aisbx kit build`), `testkit` |

Turn on the `test-support` feature of `aisbx-core` only in the `[dev-dependencies]` of a frontend.

### Build and test

Run all commands in the repository root:

```console
$ cargo build --workspace
$ cargo test --workspace
$ cargo fmt --all --check
$ cargo clippy --workspace --all-targets -- -D warnings
$ sh tests/workspace/layout-test.sh
$ sh tests/kit-hooks/claude-workloads-test.sh      # one script per kit topic
$ sh tests/repo-skills-test.sh
$ sh tests/step-test.sh                           # the step protocol live, up to 24 sandboxes; skips when sbx is not signed in
```

- The launchers run `cargo build --release -p aisbx` and `cargo build --release -p aisbx-ui`.
- If `cargo fmt --all --check` still fails after `cargo fmt`, run `cargo fmt` again.
- Run `tests/kit-hooks/headroom-test.sh` and `tests/kit-hooks/host-skills-test.sh` on Linux. They fail on macOS.
- `cargo test --workspace -- --ignored --nocapture preview` prints the TUI screens as text.
- CI (`.github/workflows/ci.yml`) runs these checks on every push to `main` and every pull request: lint and the
  kit hook tests on Linux, `cargo test` on Linux and macOS, a build on Windows. Lint also runs
  `python3 -m unittest scripts/test_package.py`. It skips
  `tests/kit-hooks/host-overlay-test.sh`, which needs uid 1000.

### Pinned images and packages

Your host's Docker builds each kit's image, outside every sandbox policy. So every image and npm package that build
fetches is pinned, and these fetch the same images and package versions until you refresh the pins on purpose:

- Every `FROM` of `kits/*/*.dockerfile`, other than `scratch` or an earlier build stage, names its image as
  `<image>:<tag>@sha256:<digest>`. The digest is the registry's multi-platform index for that tag, so the same file
  builds on amd64 and arm64. The tag stays for readers.
- Every `# syntax=docker/dockerfile:1` line, which makes Docker fetch the Dockerfile frontend, is pinned the same way.
- The model fetcher's image (`FETCHER_IMAGE` in `core/src/model_fetch.rs`) is pinned the same way.
- The npm packages the builds install have an exact version: `CODEX_VERSION` (Codex), `OPENCODE_BUILD_VERSION`
  (OpenCode, the newest release in the range `OPENCODE_LITELLM_VERSION`), `PI_VERSION` (Pi), `ACP_VERSION`
  (`claude-acp`) and `NPM_VERSION` in every workload (npm itself, the newest release in the major the line names;
  [npm in the workloads](kits.md#npm-in-the-workloads)).
- The updates the agents run inside a sandbox, at create or at a pre-start update, still follow their range or the
  latest release, under the sandbox's policy.

`cargo test --workspace` fails, naming the file and line, on an unpinned image or an npm install without an exact
version. The JDK, Rust, Ponytail and SwiftLint downloads are checked against their SHA-256.

Two downloads are not pinned and can change between builds: `rtk` runs RTK's installer from its `master` branch,
which installs the latest RTK release, and the Pi kits install `fd-find` with `apt-get` from the base image's
package sources. An npm package with an exact version still resolves its own dependencies within their
version ranges at each build, unless it ships a shrinkwrap.

To refresh the pins, run this in the repository root with network access to Docker Hub and the npm registry:

```console
$ python3 scripts/pin_images.py           # rewrite the pins that moved, print each change
$ python3 scripts/pin_images.py --check   # write nothing; exit 1 when a pin moved
$ python3 -m unittest scripts/test_pin_images.py
```

The script uses the Python standard library only. It changes nothing but the digests and versions, and a second run
changes nothing. It exits 2 and names the item when it cannot resolve one (no network, an unknown tag, a registry
error, an image without a multi-platform index), and keeps that item as it was. It does not move `ACP_VERSION`: it
prints the latest adapter release instead, because a new adapter needs the step test (`sh tests/step-test.sh`).

Bump the ACP adapter by hand, after the live step test, together with every file that names its version:
`kits/claude-acp/acp.txt`, `kits/claude-acp/changes.txt`, `core/src/kits.rs`, `docs/kits.md`, `docs/addons.md` and
`docs/step-protocol.md`. The fixtures in `tests/step/` are recordings of real runs: they change only with a new
recording.

Refresh the pins:

- before each release;
- on an sbx upgrade;
- when a base image or an agent publishes a security fix.

A refresh changes the kits' content, so the dashboard offers each sandbox built on a changed kit a rebuild, as for
any kit change. Build one sandbox per changed backend before you merge it.

## sbx version

The dashboard needs **sbx 0.57.0** or later and refuses an older sbx. It also refuses to start while the sbx daemon
runs an older version than the CLI, as after an sbx upgrade that left the running daemon as it was: run
`sbx daemon restart`. `sbx version` shows both versions. The JSON it reads and every kit build are
measured on sbx 0.57.0. The checks by hand in [On an upgrade](#on-an-upgrade) were last run on sbx 0.50, the
setup-token swap on 0.55.0. aisbx uses these sbx features, which older releases lack:

- `sbx volume ls` and `sbx volume rm` list and delete the kit volumes that sbx keeps under a sandbox's name. The
  delete and prune confirmations, `aisbx rm --volumes` and `aisbx prune-volumes` use them.
- The setting `secret.allowPlaintextHTTP` lets sbx put stored keys into plain HTTP requests to this computer. The
  Settings screen offers it as *local keys*, for local engines with a key.
- `sbx secret ls` reports how each custom secret picks its request headers. aisbx binds the headers of its own keys
  that an sbx older than 0.55.0 stored, so sbx stops warning about them.
- A restart of the sbx daemon keeps the existing sandboxes. sbx 0.55.0 could remove them when old network
  allocations collided with saved subnets. The Settings screen tells you to run `sbx daemon restart` after two of its
  settings.
- `sbx port ls` also lists the ports a stopped sandbox keeps, marked inactive. The Ports tab shows them, and a
  rebuild publishes them again.
- `sbx template prune` removes the unused base images. `aisbx prune-images` runs it after it removes the unused kit
  images.
- `sbx df` reports the size of the kit registry cache. The prune confirmation shows it.
- `sbx daemon logs` shows the daemon's log. `aisbx doctor` prints its last lines when one of sbx's checks fails.
- `sbx create --page-size` sets the memory page size of the sandbox's kernel. The wizard and `aisbx up --page-size`
  offer it.
- The setting `clone.originFromSource` points `origin` in a clone-mode sandbox at your checkout. The Settings screen
  offers it.
- On macOS, `sbx secret rm` removes a secret that an older sbx saved, with its Keychain item. Deleting a stored
  secret, a connection or a named token relies on it.
- `sbx port ls`, `sbx port publish` and `sbx port unpublish` read and change the published ports. The Ports tab, `p`
  and `u` use them. sbx deprecates the older `sbx ports`.
- `sbx inspect` reports the mode of a sandbox's MCP gateway and the servers it has loaded. The details pane shows
  them, the MCP screen (`t`) loads and unloads servers, and a rebuild loads them again.
- `sbx policy check network` names the rule that allowed a host. The answer to `c` says who put that rule there.
- The setting `tls.postQuantumKeyExchange` turns post-quantum key exchange in sbx's own TLS connections off. The
  Settings screen offers it.
- `sbx diagnose --format json` gives each check a stable `id`. `aisbx doctor` reports the checks that did not pass.
- `sbx df --json` reports the size of each container. The details pane and the prune confirmation show it.
- The setting `claude.chrome` lets Claude Code use Claude in Chrome. The Settings screen offers it.
- `sbx run --workdir` opens the agent in its start folder, with the kit's own launch command.
- `sbx secret set-custom --value-stdin` reads a token or a gateway key from stdin. Older sbx rejects the flag.
- `sbx policy ls` lists the policy's fallback rule. The Network tab marks it `fallback`.
- `sbx inspect` names the sbx release that created a sandbox. The details pane shows it.

sbx 0.57.0 refuses a mount that overlaps its own folder, also a read-only one and one of a folder that holds it, such
as `~/.config` ([Breaking changes](deprecations.md#breaking-changes)). Its own folder is `~/.config/sbx`, or
`$XDG_CONFIG_HOME/sbx` where that variable is set, and `%APPDATA%\sbx` on Windows. sbx 0.57.0 deprecates the
kit-spec versions 1 and 2; `aisbx kits` names such a user kit when it skips it. It retires `SBX_NO_TELEMETRY`: it
refuses most commands while the variable asks for telemetry off and the setting `telemetry.disabled` is not `true`.
aisbx takes the variable out of the environment of every `sbx` it starts and saves the setting instead
([`no-telemetry-env`](deprecations.md#no-telemetry-env)).

sbx 0.55.0 puts a stored key only into HTTPS requests, so a local engine that needs a key refuses a sandbox. It
refuses a key shorter than 8 characters, and a sandbox on the home folder or a folder that holds it
([Breaking changes](deprecations.md#breaking-changes)). Its `sbx rm` refuses a running sandbox without `--force`, which
aisbx passes on every removal. `sbx df` reports a size that it cannot measure as unknown, and aisbx then shows none.

sbx 0.53.0 refuses to create a sandbox whose name differs from another one's only in upper and lower case
([Breaking changes](deprecations.md#breaking-changes)).

sbx 0.54.0 serves the clone-mode Git remote through its daemon socket. It refuses to publish sandbox port 9418 on a
clone-mode sandbox unless `clone.legacyTcpRemote` is on, and in that mode it publishes the port itself. So a rebuild
of a clone-mode sandbox leaves that port out.

sbx 0.54.0 run as root ignores `HOME` and the `XDG_*` variables and keeps its files under root's registered home
folder. aisbx run as root then writes sbx's `credentials.yaml` and reads `~/.ssh/config` there too.

sbx 0.51.0 no longer publishes Docker's Codex and OpenCode templates and no longer updates the shell templates. The
`codex-openai`, `opencode-litellm` and `pi-litellm` kits build on `docker.io/sbx/shell-docker-image`. The build steps
of the addon kits and the model fetcher use `docker.io/sbx/shell-image`. The Claude kits stay on Docker's
`claude-code-docker` template, which Docker still rebuilds.

0.51.0 also blocks symbolic links in mounted folders from reaching other host paths through `sbx cp`. Unix clients
check that the daemon socket belongs to the same user.

### aisbx version

The aisbx version is the sbx version it needs plus a counter: aisbx **0.57.0.0** needs sbx 0.57.0. Count the last
number up for each aisbx release on the same sbx version. Set it back to 0 when aisbx moves to a newer sbx.

Cargo accepts only three numbers, so the root `Cargo.toml` writes 0.57.0.0 as `version = "0.57.0+0"`.
`aisbx --version` and `aisbx-ui --version` print 0.57.0.0. A test in `core/src/lib.rs` fails when the first three
numbers differ from `sbx::REQUIRED_VERSION`.

### Rules for sbx calls

- Put every `sbx` call in `core/src/sbx.rs`.
- Start every child process in `core` with `proc::command`, not `Command::new`. The Windows GUI has no console, so a
  plain start opens a console window each time. A test fails when a file calls `Command::new` outside its tests. The one
  exception is the start in `terminal.rs` that opens the terminal the user asked for.
- Pass `--force` / `-f` on every removal. Without a terminal, a confirmation prompt exits 1.
- Do not rebuild a sandbox whose workspace folder is gone. sbx refuses to create it without a terminal.
- Do not create or rebuild a sandbox on the home folder, on sbx's own folder (`sbx::config_dir`), or on a folder
  that holds one of them, unless the setting `mounts.allowSensitiveState` is on. sbx refuses the create only after the rebuild's `sbx rm`.
- Give a new sandbox a name that no sandbox has in other upper and lower case, as `model::unique_sandbox_name` does.
  `sbx create` refuses such a name, and every other command needs the exact name.

### Deliberately not adopted

aisbx does not use these sbx features. Test the reason again before you add one.

- The v3 capabilities `network-policy@2`, capability groups, `kind: set`, `agent-skill@1`, `port@1`,
  `resources@1`, `privileged@1`, `git-identity@1`, `ssh-agent@1` and `long-running@1`.
- `sbx run --model` with `model.providers`, `sbx run --rm`, kit arguments (`--kit-arg`) and `-e` / `--env`.
- `sbx mount`, `host-mount@1` and `sbx create --mount HOST:SANDBOX_PATH`.
- `sbx setup ssh --auto-create`.
- Cloud sandboxes (`--cloud`).

### On an upgrade

1. Run the live test. It reads every sbx output on this machine and prints the JSON:

   ```console
   $ cargo test --workspace -- --ignored --nocapture live
   ```

   Set `AISBX_PLAN_SANDBOX=<name>` to print the rebuild steps of a real sandbox without running them.

2. Check by hand what no command reports:

   - **Setup-token swap:** store an invalid token for a `claude-token` sandbox and run
     `sbx exec <sandbox> sh -c 'cd /tmp && claude -p hi'`. Expect `401 OAuth access token is invalid.`
   - **Skills mounts**, one sandbox per backend: run `grep skill /proc/mounts`. Expect the store at
     `/home/agent/.local/share/aisbx/skills-store`, `ro` for `readonly`, `rw` for `readwrite`, no mount for `off`.
   - **Install hooks:** `sbx policy log <sandbox> --json` of a new `claude-litellm` sandbox shows no request to
     `api.anthropic.com`.
   - **OpenCode config:** do the `opencode debug config` check under [OpenCode](agents.md#opencode).
   - **Telemetry:** do the `strings` check under [Telemetry](network.md#telemetry-and-non-essential-traffic).

3. Set `sbx::REQUIRED_VERSION` to the new sbx version and the root `Cargo.toml` `version` to `<new>+0`
   ([aisbx version](#aisbx-version)).

4. Refresh the image and package pins ([Pinned images and packages](#pinned-images-and-packages)).

## Release

A tag `v<aisbx version>` builds the release. `.github/workflows/release.yml` then publishes one archive per
platform on the GitHub release page.

1. Refresh the image and package pins ([Pinned images and packages](#pinned-images-and-packages)). Set the root
   `Cargo.toml` `version` ([aisbx version](#aisbx-version)) and merge both into `main`.
2. Tag the merge commit and push the tag:

   ```console
   $ python3 scripts/package.py version
   0.57.0.0
   $ git tag v0.57.0.0
   $ git push origin v0.57.0.0
   ```

3. The workflow stops when the tag is not `v` plus the `Cargo.toml` version. Otherwise it makes a draft
   release, builds `aisbx` and `aisbx-ui` for each platform, uploads the archives and publishes the release.

Each archive holds `bin/` with both binaries, `kits/`, `docs/`, `README.md` and `LICENSE`.
`scripts/package.py build --target <triple>` writes it from `target/<triple>/release/` and the files git tracks.
The platforms: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`,
`x86_64-apple-darwin` and `x86_64-pc-windows-msvc`.

To build an archive locally:

```console
$ cargo build --release --locked --target aarch64-apple-darwin -p aisbx -p aisbx-ui
$ python3 scripts/package.py build --target aarch64-apple-darwin
$ python3 -m unittest scripts/test_package.py
```
