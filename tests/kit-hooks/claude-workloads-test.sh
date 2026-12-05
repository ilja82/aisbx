#!/bin/sh
# Tests the three Claude Code workloads (kits/claude-litellm, kits/claude-anthropic, kits/claude-token),
# their shared setup scripts files/claude/{prepare,seed,update}.sh, and the statusline settings merge.
#
#   sh tests/kit-hooks/claude-workloads-test.sh --static   the kits: what they share and where they differ
#   sh tests/kit-hooks/claude-workloads-test.sh            and the scripts, run against a scratch home
#
# Needs sh and jq only: no root, no sbx, no network.

root=$(cd "$(dirname "$0")/../.." && pwd) || exit 2
KITS='claude-litellm claude-anthropic claude-token'
first=$root/kits/claude-litellm
command -v jq >/dev/null 2>&1 || { echo "BLOCKED: jq"; exit 127; }

failures=0
check() {   # check <what> <command>...: one line per check, counted
  what=$1
  shift
  if "$@"; then
    printf 'ok   %s\n' "$what"
  else
    printf 'FAIL %s\n' "$what"
    failures=$((failures + 1))
  fi
}
not() { ! "$@"; }
same() { [ "$1" = "$2" ]; }
has() { case $1 in *"$2"*) return 0 ;; esac; return 1; }
code() { grep -vE '^ *#' "$1"; }   # a file without its comment lines
upper() { printf '%s' "$1" | tr '[:lower:]-' '[:upper:]_'; }
allow_list() {   # allow_list <descriptor> <install|runtime>: that phase's network allow items, space-separated
  awk -v phase="$2" '
    $0 ~ "^      " phase ":$" { p = 1; next }
    p && /^        allow:$/ { a = 1; next }
    a && /^          - / { v = $0; sub(/^          - /, "", v); sub(/[ ]+#.*$/, "", v); gsub(/"/, "", v)
                           printf "%s%s", sep, v; sep = " "; next }
    a && /^ *#/ { next }
    p && (a || /^      [^ ]/ || /^  - /) { exit }' "$1"
}
# The descriptor from its capabilities on, without comments and without what differs by design: the
# credential (claude-anthropic's alone) and the network lists.
shared_tail() {
  sed -n '/^capabilities:$/,$p' "$1" | grep -vE '^ *#' |
    awk '/^  - type: com.docker.sandbox\/(credential@1|network-policy@1)$/ { skip = 1; next }
         /^  - type: / { skip = 0 } !skip'
}

# --- static ----------------------------------------------------------------------------------------

static() {
  for kit in $KITS; do
    dir=$root/kits/$kit
    spec=$dir/$kit.yaml
    recipe=$dir/$kit.dockerfile
    check "$kit: a v3 workload" sh -c 'grep -qx "schemaVersion: \"3\"" "$1" && grep -qx "kind: workload" "$1"' sh "$spec"
    check "$kit: the Dockerfile is claude-litellm's but for the marker and the flavor" same \
      "$(diff "$first/claude-litellm.dockerfile" "$recipe" | grep '^[<>]' | sed 's/^[<>] //' | sort | tr '\n' '|')" \
      "$(if [ "$kit" != claude-litellm ]; then printf '%s\n' \
           "ENV SBX_KIT_CLAUDE_LITELLM=1" "ENV SBX_KIT_$(upper "$kit")=1" \
           'LABEL com.docker.sandboxes.flavor="claude-litellm"' "LABEL com.docker.sandboxes.flavor=\"$kit\"" |
           sort | tr '\n' '|'; fi)"
    check "$kit: marker SBX_KIT_$(upper "$kit")" grep -qx "ENV SBX_KIT_$(upper "$kit")=1" "$recipe"
    check "$kit: flavor $kit" grep -qx "LABEL com.docker.sandboxes.flavor=\"$kit\"" "$recipe"
    for f in prepare.sh seed.sh update.sh; do
      check "$kit: files/claude/$f is claude-litellm's" cmp -s "$first/files/claude/$f" "$dir/files/claude/$f"
    done
    check "$kit: files/skills/skills-store.sh is claude-litellm's" \
      cmp -s "$first/files/skills/skills-store.sh" "$dir/files/skills/skills-store.sh"
    check "$kit: the descriptor's volumes, skills, hooks and context are claude-litellm's" same \
      "$(shared_tail "$spec")" "$(shared_tail "$first/claude-litellm.yaml")"
    check "$kit: install-time egress is the updater only" same "$(allow_list "$spec" install)" downloads.claude.ai
    check "$kit: no GitHub, npm or telemetry host" not sh -c 'printf "%s\n" "$1" | grep -Eq "$2"' sh \
      "$(allow_list "$spec" install) $(allow_list "$spec" runtime)" 'github|npmjs|statsig|growthbook|sentry'
  done
  check "only claude-anthropic declares a credential" same \
    "$(for k in $KITS; do code "$root/kits/$k/$k.yaml" | grep -q credential@1 && printf '%s ' "$k"; done)" \
    "claude-anthropic "
  check "claude-litellm reaches api.anthropic.com at run time (WebFetch's domain check)" has \
    " $(allow_list "$first/claude-litellm.yaml" runtime) " " api.anthropic.com "
  check "…and no other Anthropic API host" not sh -c \
    'grep -vE "^ *#" "$1" | grep -Eq "platform.claude.com|mcp-proxy|bridge.claudeusercontent|claude.ai$"' \
    sh "$first/claude-litellm.yaml"
  check "claude-token allows no Claude in Chrome bridge" not grep -q 'bridge.claudeusercontent.com$' \
    "$root/kits/claude-token/claude-token.yaml"
  check "the telemetry block is all nine variables" same \
    "$(code "$first/claude-litellm.dockerfile" | grep -oE '(CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC|DISABLE_TELEMETRY|DISABLE_ERROR_REPORTING|DISABLE_FEEDBACK_COMMAND|DISABLE_BUG_COMMAND|CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY|DISABLE_GROWTHBOOK|DO_NOT_TRACK|DISABLE_AUTOUPDATER)=1' | sort -u | wc -l | tr -d ' ')" 9
  check "the marketplace auto-install stays on" not sh -c \
    'grep -vE "^ *#" "$1" | grep -q CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL' sh "$first/claude-litellm.dockerfile"
  check "the entrypoint skips the permission prompts" grep -qx \
    'ENTRYPOINT \["claude", "--dangerously-skip-permissions"\]' "$first/claude-litellm.dockerfile"
  for f in prepare.sh seed.sh update.sh; do
    check "files/claude/$f parses (sh -n)" sh -n "$first/files/claude/$f"
    check "files/claude/$f ends in exit 0 (never fails a hook)" same "$(tail -n 1 "$first/files/claude/$f")" "exit 0"
  done
}

# --- behaviour ---------------------------------------------------------------------------------------

scratch=""
cleanup() { [ -n "$scratch" ] && rm -rf "$scratch"; }
trap cleanup EXIT INT TERM

behaviour() {
  scratch=$(mktemp -d "${TMPDIR:-/tmp}/claude-workloads-test.XXXXXX") || exit 2
  H=$scratch/home
  stub=$scratch/stub
  mkdir -p "$H" "$stub"
  cat > "$stub/claude" <<EOF
#!/bin/sh
echo "\$*" >> "$scratch/claude.log"
EOF
  chmod +x "$stub/claude"
  owner="$(id -un):$(id -gn)"
  run() {   # run <script> [VAR=value...]: one setup script, as the hook runs it
    script=$1
    shift
    env -i PATH="$stub:/usr/bin:/bin" AISBX_CLAUDE_HOME="$H" AISBX_CLAUDE_OWNER="$owner" "$@" \
      sh "$first/files/claude/$script" > "$scratch/out" 2>&1
  }

  run prepare.sh
  check "prepare: exits 0" same "$?" 0
  for d in .claude .claude/projects .claude/sessions .claude/todos .claude/shell-snapshots .claude/statsig; do
    check "prepare: makes $d" test -d "$H/$d"
  done

  printf '{"oauthAccount":{"emailAddress":"x@example.com"},"projects":{"/other":{"allowedTools":["Bash"]}}}\n' \
    > "$H/.claude.json"
  printf '{"model":"opus","apiKeyHelper":"left over"}\n' > "$H/.claude/settings.json"
  run seed.sh WORKSPACE_DIR=/work/my\ proj MCP_GATEWAY_URL=http://mcp-gateway.docker.internal/mcp \
    MCP_SENTINEL_TOKEN_NAME=proxy-managed
  check "seed: exits 0" same "$?" 0
  j() { jq -c "$1" "$2"; }
  check "seed: trusts the workspace" same "$(j '.projects["/work/my proj"].hasTrustDialogAccepted' "$H/.claude.json")" true
  check "seed: trusts /" same "$(j '.projects["/"].hasTrustDialogAccepted' "$H/.claude.json")" true
  check "seed: onboarding done, bypass accepted" same \
    "$(j '[.hasCompletedOnboarding, .bypassPermissionsModeAccepted]' "$H/.claude.json")" '[true,true]'
  check "seed: no auto-mode nudge" same "$(j .hasSeenAutoDefaultNudge "$H/.claude.json")" true
  check "seed: the account record stays" same "$(j .oauthAccount.emailAddress "$H/.claude.json")" '"x@example.com"'
  check "seed: another project's settings stay" same "$(j '.projects["/other"].allowedTools' "$H/.claude.json")" '["Bash"]'
  check "seed: bypass-permissions mode" same \
    "$(j '[.permissions.defaultMode, .skipDangerousModePermissionPrompt, .bypassPermissionsModeAccepted]' "$H/.claude/settings.json")" \
    '["bypassPermissions",true,true]'
  check "seed: a key of its own stays" same "$(j .model "$H/.claude/settings.json")" '"opus"'
  check "seed: no apiKeyHelper without an API key" same "$(j 'has("apiKeyHelper")' "$H/.claude/settings.json")" false
  check "seed: registers the MCP gateway in the user config" grep -qx \
    'mcp add mcp-gateway http://mcp-gateway.docker.internal/mcp --transport http --scope user --header Authorization: Bearer proxy-managed' \
    "$scratch/claude.log"

  run seed.sh SBX_CRED_ANTHROPIC_MODE=apikey
  check "seed: an API key gets the proxy-managed helper" same "$(j .apiKeyHelper "$H/.claude/settings.json")" \
    '"echo proxy-managed"'
  run seed.sh SBX_CRED_ANTHROPIC_MODE=oauth
  check "seed: a subscription gets none" same "$(j 'has("apiKeyHelper")' "$H/.claude/settings.json")" false
  : > "$scratch/claude.log"
  run seed.sh
  check "seed: no gateway, nothing registered" not test -s "$scratch/claude.log"

  env -i PATH="/usr/bin:/bin" AISBX_STATUSLINE_SETTINGS="$H/.claude/settings.json" \
    sh "$root/kits/statusline/files/statusline/install.sh"
  check "statusline: exits 0" same "$?" 0
  check "statusline: the bar points at the image's script" same \
    "$(j .statusLine.command "$H/.claude/settings.json")" '"/usr/local/lib/aisbx/statusline/statusline.sh"'
  check "statusline: no subagentStatusLine" same "$(j 'has("subagentStatusLine")' "$H/.claude/settings.json")" false
  check "statusline: registers the mod for the subagent rows" same \
    "$(j .env.CLAUDE_CODE_PLUGIN_DIRS "$H/.claude/settings.json")" '"/usr/local/lib/aisbx/statusline/mod"'
  check "statusline: the seeded mode stays" same "$(j .permissions.defaultMode "$H/.claude/settings.json")" \
    '"bypassPermissions"'
  sl() {
    env -i PATH="/usr/bin:/bin" AISBX_STATUSLINE_SETTINGS="$H/.claude/settings.json" \
      sh "$root/kits/statusline/files/statusline/install.sh"
  }
  old_rows=/usr/local/lib/aisbx/statusline/subagent-statusline.sh
  printf '{"subagentStatusLine":{"type":"command","command":"%s"},"env":{"CLAUDE_CODE_PLUGIN_DIRS":"/x","A":"1"}}\n' \
    "$old_rows" > "$H/.claude/settings.json"
  sl
  check "statusline: an old sandbox loses the kit's subagentStatusLine" same \
    "$(j 'has("subagentStatusLine")' "$H/.claude/settings.json")" false
  check "statusline: and appends the mod to its plugin dirs" same \
    "$(j .env "$H/.claude/settings.json")" '{"CLAUDE_CODE_PLUGIN_DIRS":"/x:/usr/local/lib/aisbx/statusline/mod","A":"1"}'
  check "statusline: and still points the bar at the image's script" same \
    "$(j .statusLine.command "$H/.claude/settings.json")" '"/usr/local/lib/aisbx/statusline/statusline.sh"'
  cp "$H/.claude/settings.json" "$scratch/settings.once"
  sl
  check "statusline: a second run changes nothing" cmp -s "$scratch/settings.once" "$H/.claude/settings.json"
  check "statusline: the install hook gets the plugin dirs a kit sets with ENV" grep -qx \
    '          env: \[CLAUDE_CODE_PLUGIN_DIRS\]' "$root/kits/statusline/statusline.yaml"
  sl_with_dirs() {   # sl_with_dirs <CLAUDE_CODE_PLUGIN_DIRS of the image>
    env -i PATH="/usr/bin:/bin" AISBX_STATUSLINE_SETTINGS="$H/.claude/settings.json" CLAUDE_CODE_PLUGIN_DIRS="$1" \
      sh "$root/kits/statusline/files/statusline/install.sh"
  }
  printf '{"model":"opus"}\n' > "$H/.claude/settings.json"
  sl_with_dirs "/opt/mine:/opt/two"
  check "statusline: a kit's own plugin dirs come first, then the mod" same \
    "$(j .env.CLAUDE_CODE_PLUGIN_DIRS "$H/.claude/settings.json")" '"/opt/mine:/opt/two:/usr/local/lib/aisbx/statusline/mod"'
  printf '{"env":{"CLAUDE_CODE_PLUGIN_DIRS":"/x"}}\n' > "$H/.claude/settings.json"
  sl_with_dirs "/opt/mine:/x:"
  check "statusline: the settings' own dirs stay first, and none twice" same \
    "$(j .env.CLAUDE_CODE_PLUGIN_DIRS "$H/.claude/settings.json")" '"/x:/opt/mine:/usr/local/lib/aisbx/statusline/mod"'
  cp "$H/.claude/settings.json" "$scratch/settings.twice"
  sl_with_dirs "/opt/mine:/x:"
  check "statusline: and a second run with them changes nothing" cmp -s "$scratch/settings.twice" "$H/.claude/settings.json"
  printf '{"subagentStatusLine":{"type":"command","command":"/home/agent/my.sh"}}\n' > "$H/.claude/settings.json"
  sl
  check "statusline: a subagentStatusLine of the user's own stays" same \
    "$(j .subagentStatusLine.command "$H/.claude/settings.json")" '"/home/agent/my.sh"'
  mod=$root/kits/statusline/files/statusline/mod
  check "statusline: the mod's manifests are JSON" sh -c 'jq -e . "$1" "$2" >/dev/null' sh \
    "$mod/.claude-plugin/plugin.json" "$mod/hooks/hooks.json"
  check "statusline: the mod is aisbx-statusline" same "$(j .name "$mod/.claude-plugin/plugin.json")" '"aisbx-statusline"'
  check "statusline: hooks.json names register.ts" same "$(j .modules "$mod/hooks/hooks.json")" '["./register.ts"]'
  check "statusline: the mod hooks the agent rows" grep -q "on('ui.render', { component: 'AgentRow' }" \
    "$mod/hooks/register.ts"
  check "statusline: and runs the image's row script" grep -qF "'$old_rows'" "$mod/hooks/register.ts"
  check "statusline: and falls back to the default row" grep -q "return next(e)" "$mod/hooks/register.ts"
  cat > "$scratch/mod-harness.mjs" <<'JS'
import { pathToFileURL } from 'node:url'
const { register } = await import(pathToFileURL(process.argv[2]).href)
const hooks = []
register((ev, match, fn) => hooks.push({ ev, match, fn }))
const props = { id: 'a1', label: 'Task', description: 'Task', taskStatus: 'running', status: 'other',
  tokenCount: 7, contextWindowSize: 100, startTime: 1, tokenSamples: [1, 2], columns: 80 }
const draw = async (answer) => {
  const calls = []
  const $ = { process: { run: async (argv, init) => {
    calls.push({ argv, init })
    if (answer instanceof Error) throw answer
    return { stderr: '', ...answer }
  } } }
  const e = { props }
  const out = await hooks[0].fn($, e, async (x) => x)
  return { body: out === e ? null : out.props.body, calls }
}
const row = (id, content) => JSON.stringify({ id, content })
const matched = await draw({ exitCode: 0, stdout: `noise\n${row('zz', 'OTHER')}\n${row('a1', 'ROW')}\n` })
console.log(JSON.stringify({
  hooks: hooks.map(({ ev, match }) => ({ ev, match })),
  matched: matched.body,
  argv: matched.calls[0].argv,
  timeout: matched.calls[0].init.timeoutMs,
  input: JSON.parse(matched.calls[0].init.stdin),
  other_id: (await draw({ exitCode: 0, stdout: row('zz', 'ROW') })).body,
  no_string: (await draw({ exitCode: 0, stdout: JSON.stringify({ id: 'a1', content: 5 }) })).body,
  failed: (await draw({ exitCode: 1, stdout: row('a1', 'ROW') })).body,
  rejected: (await draw(new Error('timed out'))).body,
}))
JS
  printf 'export const x: number = 1\n' > "$scratch/probe.ts"
  printf 'import { x } from "./probe.ts"\nif (x !== 1) process.exit(1)\n' > "$scratch/probe.mjs"
  ts_flag=none
  if command -v node >/dev/null 2>&1; then
    for flag in "" --experimental-strip-types; do
      if node $flag "$scratch/probe.mjs" >/dev/null 2>&1; then
        ts_flag=$flag
        break
      fi
    done
  fi
  if [ "$ts_flag" != none ]; then
    node $ts_flag "$scratch/mod-harness.mjs" "$mod/hooks/register.ts" > "$scratch/mod.json" 2> "$scratch/mod.err"
    ran=$?
    check "statusline: node runs the mod ($(head -c 300 "$scratch/mod.err" | tr '\n' ' '))" same "$ran" 0
    mj() { jq -c "$1" "$scratch/mod.json" 2>/dev/null; }
    check "statusline: the mod registers one AgentRow render hook" same "$(mj .hooks)" \
      '[{"ev":"ui.render","match":{"component":"AgentRow"}}]'
    check "statusline: the mod draws the line with the row's id" same "$(mj .matched)" '"ROW"'
    check "statusline: and runs the row script alone, with a 2 s limit" same "$(mj '[.argv, .timeout]')" \
      "[[\"$old_rows\"],2000]"
    check "statusline: and hands it the row as the script reads it" same "$(mj .input)" \
      '{"columns":80,"tasks":[{"id":"a1","label":"Task","status":"running","tokenCount":7,"contextWindowSize":100,"startTime":1,"description":"Task","tokenSamples":[1,2]}]}'
    check "statusline: another row's line, a non-string body, a failed or refused run: the default row" same \
      "$(mj '[.other_id, .no_string, .failed, .rejected]')" '[null,null,null,null]'
  elif [ -n "${CI:-}" ]; then
    check "statusline: a node that runs TypeScript (22.6 or later, an official build) runs the mod" false
  else
    printf 'skip statusline: the mod needs a node that runs TypeScript (22.6 or later, an official build)\n'
  fi
  printf 'not json\n' > "$H/.claude/settings.json"
  env -i PATH="/usr/bin:/bin" AISBX_STATUSLINE_SETTINGS="$H/.claude/settings.json" \
    sh "$root/kits/statusline/files/statusline/install.sh" 2>/dev/null
  check "statusline: a file that is not JSON is left as it is" same "$(cat "$H/.claude/settings.json")" "not json"
  run seed.sh
  check "seed: so is the seed's" same "$(cat "$H/.claude/settings.json")" "not json"
  check "seed: and says so" grep -q "settings.json is not valid JSON - left unchanged" "$scratch/out"
  printf '{"model":"opus"}\n' > "$H/.claude/settings.json"
  printf '#!/bin/sh\nkill -9 $$\n' > "$stub/jq"
  chmod +x "$stub/jq"
  run seed.sh
  status=$?
  rm "$stub/jq"
  check "seed: a jq killed by a signal never fails the create" same "$status" 0
  check "seed: and leaves the file as it is" same "$(cat "$H/.claude/settings.json")" '{"model":"opus"}'
  check "seed: and names the signal, not invalid JSON" sh -c \
    'grep -q "jq was stopped by signal 9" "$1" && ! grep -q "not valid JSON" "$1"' sh "$scratch/out"

  run update.sh
  check "update: exits 0 and asks claude to update" sh -c '[ "$1" = 0 ] && grep -qx update "$2"' sh "$?" "$scratch/claude.log"
  rm "$stub/claude"
  printf '#!/bin/sh\nexit 3\n' > "$stub/claude"
  chmod +x "$stub/claude"
  run update.sh
  check "update: a failed update never fails the create" same "$?" 0
  check "update: and says so" grep -q "could not update Claude Code" "$scratch/out"

  printf '#!/bin/sh\necho "$*" >> "%s"\n' "$scratch/claude.log" > "$stub/claude"
  if command -v timeout >/dev/null 2>&1; then
    mkdir -p "$scratch/bin"
    for tool in sh sleep; do ln -sf "$(command -v "$tool")" "$scratch/bin/$tool"; done
    : > "$scratch/claude.log"
    env -i PATH="$stub:$scratch/bin" AISBX_CLAUDE_HOME="$H" \
      "$scratch/bin/sh" "$first/files/claude/update.sh" > "$scratch/out" 2>&1
    check "update: without timeout, still updates" sh -c '[ "$1" = 0 ] && grep -qx update "$2"' sh "$?" \
      "$scratch/claude.log"

    printf '#!/bin/sh\nexec sleep 30\n' > "$stub/claude"
    started=$(date +%s)
    run update.sh AISBX_CLAUDE_UPDATE_TIMEOUT=1
    status=$?
    took=$(($(date +%s) - started))
    check "update: a hanging update never fails the create" same "$status" 0
    check "update: and ends at the time limit" test "$took" -lt 10
    check "update: and says so" grep -q "took longer than 1s" "$scratch/out"

    started=$(date +%s)
    run seed.sh MCP_GATEWAY_URL=http://mcp-gateway.docker.internal/mcp AISBX_CLAUDE_MCP_TIMEOUT=1
    status=$?
    took=$(($(date +%s) - started))
    check "seed: a hanging claude mcp add never fails the create" same "$status" 0
    check "seed: and ends at the time limit" test "$took" -lt 10
    check "seed: and says so" grep -q "claude mcp add took longer than 1s" "$scratch/out"
  else
    echo "skip update: no timeout on this host, the time limit is not checked"
  fi
}

case ${1-} in
  --static) static ;;
  "") static; behaviour ;;
  *) echo "usage: sh $0 [--static]" >&2; exit 2 ;;
esac

if [ "$failures" -gt 0 ]; then
  echo "$failures check(s) failed"
  exit 1
fi
echo "all checks passed"
exit 0
