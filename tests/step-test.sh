#!/bin/sh
# Checks the golden fixtures in tests/step/ statically, then runs `aisbx step` against real
# sandboxes and checks what the protocol promises: the events, the artefacts, the report, the
# removal. The live steps, one after the other:
#
#   1. two check commands;
#   2. work.before, a check that runs into the timeout, and work.after;
#   3. Ctrl-C once (the check stops, work.after runs), and again during work.after (the rest is
#      skipped), each to the whole process group, as a terminal sends it;
#   4. pre-warm (work.before does not run), then the continued step, whose work.before fails (the
#      checks and work.after do not run);
#   5. the spec errors (exit 2, nothing created): the removed fields, the ACP kit rules, the grace
#      window, a `protocol` other than 1 or 2; and the deprecated `step --protocol` (prints 2);
#   6. kits_prebuilt. `aisbx kit build` builds a probe kit in a user kit folder, the step creates
#      without building; a changed kit file makes the next step fail in create at once (exit 125,
#      error_kind kit_image), and `kit build` fixes it;
#   7. an agent step over ACP: claude-acp on claude-anthropic, a caller that sends one prompt and
#      closes stdin; work.after runs once the session is over;
#   8. network "open" with deny_hosts: the open proof, what the sandbox reaches and the report's
#      list of it; a spec error; a pre-warm that runs the open proof;
#   9. three open steps and one closed step at once (kits_prebuilt, so nothing builds while they
#      run): own rules, own logs, one shared proof written at the same moment;
#  10. the concurrency limit: exit 5 before create, also under --prewarm; exit 3 for a spec with
#      the deprecated protocol 1;
#  11. Ctrl-C to the caller's whole process group while the agent's tool runs: aisbx opens the
#      grace window, the caller's session/cancel reaches the adapter, the caller ends the session,
#      exit 130, and the agent is gone before work.after runs;
#  12. an agent step over ACP: opencode-acp on opencode-local, one prompt (a skip line when aisbx
#      has no local engine: aisbx local add);
#  13. a sandbox that `aisbx up` makes on claude-anthropic without an ACP kit has no aisbx-acp;
#  14. `aisbx kit build` with claude-acp, then an agent step with kits_prebuilt that builds nothing;
#      prints the session's system/init (model, permissionMode, apiKeySource);
#  15. pre-warm of an agent step, then the continued step: the adapter starts only in the
#      continued step, which creates nothing;
#  16. one prompt per further backend, each a skip line when the host lacks it: claude-local (a
#      local engine with a model), claude-litellm and opencode-litellm (STEP_TEST_LITELLM=<name> of
#      a LiteLLM connection), claude-token (STEP_TEST_TOKEN=<name> of a setup token); prints the
#      system/init of the Claude ones.
#
#   sh tests/step-test.sh                 static checks, then the live steps (skipped when sbx is not signed in)
#   sh tests/step-test.sh --static        the static checks only
#   sh tests/step-test.sh --only "8 9"    static checks, then only these live steps
#   STEP_TEST_KEEP=1 sh tests/step-test.sh   keep the run directories (events, reports) afterwards
#
# Makes up to twenty-four sandboxes, sf-step-test-<pid>-<n>…, and removes them, and builds two tiny kit
# images, which it removes too. Part 9 runs four sandboxes at once. Needs python3 for the JSON
# checks, the ACP caller and the process groups. On a machine where kit builds must not overlap,
# run it under that machine's build lock.

root=$(cd "$(dirname "$0")/.." && pwd) || exit 2
fixtures=$root/tests/step
export SBX_NO_TELEMETRY=1
unset SSH_AUTH_SOCK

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

# events_ok <file>: every line is JSON with t, seq (1, 2, 3 …), kind and phase; the phases run in
# the documented order, before and after inside work, before first; the report phase comes last.
# The ACP events (acp, stopping, acp_closed) are in the work phase, between before and after.
events_ok() {
  python3 - "$1" <<'PY'
import json, sys
order = ["refuse", "create", "prove", "log", "work", "log", "remove", "report"]
seq = 0
phases = []
inside = []   # the work, before and after phase events, in order
acp_at = []   # where the ACP events came, among inside
for line in open(sys.argv[1]):
    if not line.strip():
        continue
    d = json.loads(line)
    seq += 1
    assert d["seq"] == seq, (d["seq"], seq)
    assert d["t"].endswith("Z") and "T" in d["t"], d["t"]
    assert d["kind"] in ("phase", "sbx", "check", "warn", "acp", "stopping", "acp_closed"), d["kind"]
    assert isinstance(d["phase"], str) and d["phase"]
    if d["kind"] in ("acp", "stopping", "acp_closed"):
        assert d["phase"] == "work", d
        acp_at.append(list(inside))
    if d["kind"] == "acp":
        assert isinstance(d["msg"], dict) and d["msg"]["jsonrpc"] == "2.0", d
    if d["kind"] == "phase" and d["phase"] in ("work", "before", "after"):
        inside.append(d["phase"])
    if d["kind"] == "phase" and d["status"] in ("ok", "fail") and d["phase"] not in ("before", "after"):
        phases.append(d["phase"])
    if d["kind"] == "sbx":
        assert isinstance(d["argv"], list) and "ms" in d
assert phases[-1] == "report", phases
done = [p for p in phases if p != "report"]
full = order[:-1]
continued = ["refuse", "log", "work", "log", "remove"]   # a continued pre-warm skips create and prove
# a step that failed goes from the failed phase straight to remove
head = done[:-1] if done and done[-1] == "remove" else done
assert head == full[: len(head)] or head == continued[: len(head)], done
# before and after start and end inside work, before first
assert inside in ([], ["work"] * 2) or (inside[0] == inside[-1] == "work" and inside[1:-1] in (
    ["before"] * 2, ["after"] * 2, ["before"] * 2 + ["after"] * 2)), inside
# the session runs after before and before after
for at in acp_at:
    assert at and at[0] == "work" and "after" not in at and at.count("before") in (0, 2), at
PY
}

report_ok() {   # report_ok <file> <kind>: the keys every report has
  python3 - "$1" "$2" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
assert "protocol" not in d, "there are no protocol versions"
for key in ("name", "phase", "ok", "exit", "created_at", "finished_at", "ms", "proof_cached", "work", "network", "image",
            "sbx_version", "aisbx_version", "sandbox_paths", "host_run_files"):
    assert key in d, key
h = d["host_run_files"]
assert h is None or (set(h) == {"added", "changed", "removed"} and all(v == sorted(v) for v in h.values())), h
for key in ("create", "prove", "before", "work", "after", "remove", "total"):
    assert isinstance(d["ms"][key], int), key
w = d["work"]
assert w["kind"] == sys.argv[2]
assert isinstance(w["started"], bool)
assert isinstance(d["network"]["blocked"], list) and isinstance(d["network"]["foreign"], list)
assert d["network"]["mode"] in ("off", "hosts", "open")
for k in ("before", "after"):
    for e in w[k]:
        assert set(e) >= {"index", "argv", "workdir", "exit", "ms", "timed_out"}, e
assert isinstance(d["sandbox_paths"]["workspace"], str) and isinstance(d["sandbox_paths"]["mounts"], list)
if w["kind"] == "agent":
    assert set(w) == {"kind", "started", "exit", "stopped", "acp", "before", "after"}, sorted(w)
    assert w["stopped"] in (None, "interrupt", "timeout"), w["stopped"]
    a = w["acp"]
    assert set(a) == {"kit", "adapter", "messages_in", "messages_out", "bytes_in", "bytes_out", "closed_by"}, sorted(a)
    assert a["closed_by"] in (None, "caller", "adapter", "timeout", "interrupt"), a
else:
    assert isinstance(w["results"], list)
PY
}

# json_ok <file> <python expression over d>: the expression holds for the JSON document d.
json_ok() {
  python3 -c "
import json, sys
d = json.load(open(sys.argv[1]))
assert ($2), d
" "$1"
}

# acp_log_ok <acp.ndjson> <events.ndjson>: every wire message once, {t, dir, msg}; what came from the
# adapter is what the caller got, in order.
acp_log_ok() {
  python3 - "$1" "$2" <<'PY'
import json, sys
log = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
events = [json.loads(l) for l in open(sys.argv[2]) if l.strip()]
assert log and all(set(l) == {"t", "dir", "msg"} and l["dir"] in ("in", "out") for l in log), log[:3]
assert [l["msg"] for l in log if l["dir"] == "in"] == [e["msg"] for e in events if e["kind"] == "acp"]
assert all(l["msg"]["jsonrpc"] == "2.0" for l in log)
PY
}

# --- static: the golden fixtures ---------------------------------------------------------------

for f in checks prewarmed fixed before-failed prebuilt kit-missing open busy acp-claude acp-claude-interrupt acp-opencode; do
  check "fixture $f.ndjson follows the event rules" events_ok "$fixtures/$f.ndjson"
done
for f in checks fixed before-failed prebuilt kit-missing open busy; do
  check "fixture $f-report.json is a checks report" report_ok "$fixtures/$f-report.json" checks
done
for f in acp-claude acp-claude-interrupt acp-opencode; do
  check "fixture $f-report.json is an agent report" report_ok "$fixtures/$f-report.json" agent
  check "fixture $f-acp.ndjson is the wire of $f.ndjson" acp_log_ok "$fixtures/$f-acp.ndjson" "$fixtures/$f.ndjson"
done
check "the prebuilt fixture created from the images kit-build.json names" \
  python3 -c "
import json
b = json.load(open('$fixtures/kit-build.json'))
d = json.load(open('$fixtures/prebuilt-report.json'))
assert d['ok'] and d['kit_key'] == b['key'] and 'error_kind' not in d, d
assert b['status'] in ('built', 'cached') and all(i['image'].startswith('sbx-kit-src:') for i in b['images']), b
"
check "the kit-missing fixture stopped in create with error_kind kit_image" \
  json_ok "$fixtures/kit-missing-report.json" \
  "d['exit'] == 125 and d['phase'] == 'create' and d['error_kind'] == 'kit_image' and d['error'].startswith('kit image not built: claude-anthropic, sfprobe; run aisbx kit build')"
check "the before-failed fixture: the checks never started" \
  json_ok "$fixtures/before-failed-report.json" \
  "d['exit'] == 1 and d['phase'] == 'work' and not d['ok'] and not d['work']['started'] and d['work']['after'] == []"
check "the open fixture: mode open, the one host it reached listed, the denied ones blocked" \
  json_ok "$fixtures/open-report.json" \
  "d['ok'] and d['network']['mode'] == 'open' and d['network']['foreign'] == ['example.com:443'] and 'github.com:443' in d['network']['blocked']"
check "the busy fixture: refused before create with exit 5 and error_kind concurrency" \
  json_ok "$fixtures/busy-report.json" \
  "d['exit'] == 5 and d['phase'] == 'refuse' and d['error_kind'] == 'concurrency' and not d['work']['started']"
check "the acp-claude fixture: one prompt, ended by the caller, after ran" \
  json_ok "$fixtures/acp-claude-report.json" \
  "d['ok'] and d['exit'] == 0 and d['work']['started'] and d['work']['stopped'] is None and d['work']['acp']['closed_by'] == 'caller' and d['work']['acp']['kit'] == 'claude-acp' and [e['exit'] for e in d['work']['after']] == [0]"
check "the acp-claude-interrupt fixture: the cancel went through in the window, exit 130" \
  python3 -c "
import json
d = json.load(open('$fixtures/acp-claude-interrupt-report.json'))
assert d['exit'] == 130 and d['work']['stopped'] == 'interrupt' and d['work']['acp']['closed_by'] == 'caller', d['work']
log = [json.loads(l) for l in open('$fixtures/acp-claude-interrupt-acp.ndjson')]
assert any(l['dir'] == 'out' and l['msg'].get('method') == 'session/cancel' for l in log)
assert any(l['dir'] == 'in' and (l['msg'].get('result') or {}).get('stopReason') == 'cancelled' for l in log)
ev = [json.loads(l) for l in open('$fixtures/acp-claude-interrupt.ndjson')]
assert [e['reason'] for e in ev if e['kind'] == 'stopping'] == ['interrupt']
"
check "the acp-opencode fixture: one prompt over opencode acp, ended by the caller" \
  json_ok "$fixtures/acp-opencode-report.json" \
  "d['ok'] and d['exit'] == 0 and d['work']['started'] and d['work']['acp']['adapter'] == 'opencode acp' and d['work']['acp']['closed_by'] == 'caller'"
check "the fixtures name no real account (user@example.com only)" \
  python3 -c "
import glob, re
found = {m for f in glob.glob('$fixtures/*') for m in re.findall(r'[\w.+-]+@[\w-]+(?:\.[\w-]+)+', open(f).read())}
assert found <= {'user@example.com'}, found
"
check "the protocol page has no versions" sh -c "! grep -q 'Protocol version' '$root/docs/step-protocol.md'"

[ "${1:-}" = "--static" ] && { [ "$failures" -eq 0 ]; exit; }
only=""
[ "${1:-}" = "--only" ] && only=" ${2:-} "
part() {   # part <n>: whether to run live step n
  [ -z "$only" ] || case "$only" in *" $1 "*) return 0 ;; *) return 1 ;; esac
}

# --- live ----------------------------------------------------------------------------------------

if ! command -v sbx >/dev/null 2>&1 || ! sbx ls --json >/dev/null 2>&1; then
  printf 'skip the live steps: sbx is not installed or not signed in\n'
  [ "$failures" -eq 0 ]
  exit
fi
bin=${AISBX_BIN:-}
if [ -z "$bin" ]; then
  bin=$root/target/debug/aisbx
  if ! cargo build -q -p aisbx --manifest-path "$root/Cargo.toml" >/dev/null 2>&1; then
    printf 'FAIL build the binary\n'
    exit 1
  fi
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/aisbx-step-test.XXXXXX") || exit 2
names=""
gone() {   # gone <name>: sbx no longer lists it
  ! sbx ls --json | grep -q "\"$1\""
}
# wait_for <file> <pattern> <seconds>: until a line of the file matches
wait_for() {
  i=0
  while ! grep -q "$2" "$1" 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -gt $(($3 * 10)) ] && return 1
    sleep 0.1
  done
}
own_group() {   # own_group <command>... &: the command leads its own process group, as a terminal runs a job; $! is it
  exec python3 -c 'import os, sys; os.setpgid(0, 0); os.execvp(sys.argv[1], sys.argv[1:])' "$@"
}
ctrl_c() {   # ctrl_c <pid>: SIGINT to the process group of <pid>, as Ctrl-C in a terminal sends it
  python3 -c 'import os, signal, sys; os.killpg(int(sys.argv[1]), signal.SIGINT)' "$1"
}
# init_of <events>: model, permissionMode and apiKeySource of the session's system/init (CALLER_RAW=1)
init_of() {
  python3 -c "
import json, sys
for l in open(sys.argv[1]):
    d = json.loads(l)
    m = d.get('msg', {}) if d['kind'] == 'acp' else {}
    if m.get('method') == '_claude/sdkMessage':
        s = m['params']['message']
        if s.get('type') == 'system' and s.get('subtype') == 'init':
            print('model=%s permissionMode=%s apiKeySource=%s' % (s.get('model'), s.get('permissionMode'), s.get('apiKeySource')))
            sys.exit(0)
sys.exit(1)
" "$1"
}
# The ACP caller: `python3 caller.py <aisbx> <spec> <run> <events> <workspace> <prompt file> [cancel]`.
# It runs the step with its stdin and stdout as the pipe, opens a session in the workspace without
# fs or terminal, sends one prompt, rejects any permission request, and closes stdin once the
# prompt has its answer. With `cancel` it outlives a Ctrl-C to its process group, as the factory
# does, and sends session/cancel when aisbx says `stopping`.
cat > "$work/caller.py" <<'PY'
import json, os, signal, subprocess, sys
aisbx, spec, run, events, workspace, prompt = sys.argv[1:7]
cancel = sys.argv[7:] == ["cancel"]
if cancel:
    signal.signal(signal.SIGINT, signal.SIG_IGN)
p = subprocess.Popen([aisbx, "step", "--spec", spec, "--dir", run], stdin=subprocess.PIPE,
                     stdout=subprocess.PIPE, text=True)
def send(msg):
    if not p.stdin.closed:
        p.stdin.write(json.dumps({"kind": "acp", "msg": msg}) + "\n")
        p.stdin.flush()
send({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": 1,
      "clientCapabilities": {"fs": {"readTextFile": False, "writeTextFile": False}, "terminal": False}}})
session = None
with open(events, "w") as out:
    for line in p.stdout:
        out.write(line)
        out.flush()
        d = json.loads(line)
        if d["kind"] == "stopping" and session:
            send({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}})
        if d["kind"] != "acp":
            continue
        m = d["msg"]
        if m.get("id") == 0 and "result" in m:
            params = {"cwd": os.path.realpath(workspace), "mcpServers": []}
            if os.environ.get("CALLER_RAW"):   # Claude Code's raw SDK messages, for system/init
                params["_meta"] = {"claudeCode": {"emitRawSDKMessages": [{"type": "system"}, {"type": "result"}]}}
            send({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": params})
        elif m.get("id") == 1 and "result" in m:
            session = m["result"]["sessionId"]
            send({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                  "params": {"sessionId": session, "prompt": [{"type": "text", "text": open(prompt).read()}]}})
        elif m.get("id") in (0, 1, 2) and "error" in m or m.get("id") == 2:
            p.stdin.close()
        elif m.get("method") == "session/request_permission":
            option = next(o for o in m["params"]["options"] if o["kind"].startswith("reject"))
            send({"jsonrpc": "2.0", "id": m["id"],
                  "result": {"outcome": {"outcome": "selected", "optionId": option["optionId"]}}})
sys.exit(p.wait())
PY
if part 1; then
# 1. two checks
mkdir -p "$work/1/ws/app" "$work/1/run"
printf 'hello\n' > "$work/1/ws/README.md"
name=sf-step-test-$$-1
names="$names $name"
cat > "$work/1/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/1/ws",
 "allow_hosts": ["api.anthropic.com"], "probe_hosts": ["github.com", "example.com"], "network": false,
 "work": {"checks": [{"workdir": "app", "argv": ["sh", "-c", "pwd; echo \$MARK"], "env": {"MARK": "marked"}},
                     {"workdir": "", "argv": ["sh", "-c", "printf 'all:\\n' > Makefile; exit 7"]}]},
 "timeout_seconds": 120}
EOF
run=$work/1/run
"$bin" step --spec "$work/1/spec.json" --dir "$run" > "$work/1/events.ndjson" 2> "$work/1/stderr.txt"
code=$?
check "1: the step exits 0 (a check's own exit is in the report)" [ "$code" -eq 0 ]
check "1: stdout carries only events" events_ok "$work/1/events.ndjson"
check "1: the report is a checks report" report_ok "$run/report.json" checks
check "1: the artefacts are there" sh -c "for f in spec.json policy.json network-before.json network-after.json checks.json report.json; do [ -f '$run/'\$f ] || exit 1; done"
check "1: the first check ran in its workdir with its env" \
  python3 -c "
import json
c = json.load(open('$run/checks.json'))
assert c[0]['exit'] == 0 and c[0]['stdout'].strip().endswith('ws/app\nmarked'), c[0]
assert c[1]['exit'] == 7, c[1]
"
check "1: the report lists both checks with their exits" \
  json_ok "$run/report.json" \
  "[x['exit'] for x in d['work']['results']] == [0, 7] and d['ok'] and d['exit'] == 0 and d['phase'] == 'report'"
check "1: the report lists the Makefile the second check wrote as a host-run file" \
  json_ok "$run/report.json" \
  "d['host_run_files'] == {'added': ['Makefile'], 'changed': [], 'removed': []}"
check "1: the proof was written and holds" \
  python3 -c "
import json
p = json.load(open('$run/policy.json'))
assert p['ok'] and all(x['allowed'] == x['must_allow'] for x in p['probes']), p
assert not any(x['allowed'] for x in p['probes']), 'nothing may be reachable without network'
"
check "1: no before or after events" sh -c "! grep -q '\"phase\":\"before\"\\|\"phase\":\"after\"' '$work/1/events.ndjson'"
check "1: the sandbox is gone" gone "$name"

fi
if part 2; then
# 2. before, a check into the timeout, after (one entry fails, the next still runs),
#    with one after entry in a read-write extra mount
mkdir -p "$work/2/ws" "$work/2/second" "$work/2/run"
name=sf-step-test-$$-2
names="$names $name"
cat > "$work/2/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/2/ws",
 "mounts": [{"path": "$work/2/second"}], "network": false,
 "work": {"before": [{"workdir": "", "argv": ["sh", "-c", "id -un > before.txt; echo \$HOME >> before.txt"]}],
          "checks": [{"workdir": "", "argv": ["sleep", "300"]}],
          "after": [{"workdir": "", "argv": ["sh", "-c", "exit 3"]},
                    {"workdir": "$work/2/second", "argv": ["sh", "-c", "pwd > after.txt"]}],
          "after_reserve_seconds": 15},
 "timeout_seconds": 30}
EOF
run=$work/2/run
"$bin" step --spec "$work/2/spec.json" --dir "$run" > "$work/2/events.ndjson" 2> "$work/2/stderr.txt"
code=$?
check "2: the step exits 124 (timeout)" [ "$code" -eq 124 ]
check "2: stdout carries only events, before and after inside work" events_ok "$work/2/events.ndjson"
check "2: the report is a checks report" report_ok "$run/report.json" checks
check "2: before ran as agent with HOME /home/agent" \
  sh -c "[ \"\$(cat '$work/2/ws/before.txt')\" = \"\$(printf 'agent\n/home/agent')\" ]"
check "2: the check was stopped at the deadline less the reserve" \
  json_ok "$run/report.json" \
  "d['work']['results'][0]['timed_out'] and 13000 <= d['ms']['work'] - d['ms']['before'] - d['ms']['after'] <= 30000"
check "2: every after entry ran though the first failed; the step's ok and exit stay" \
  json_ok "$run/report.json" \
  "[e['exit'] for e in d['work']['after']] == [3, 0] and d['ok'] and d['exit'] == 124 and d['phase'] == 'report'"
check "2: after's file in the extra mount exists after the removal" [ -s "$work/2/second/after.txt" ]
check "2: before.json and after.json hold the output" \
  sh -c "[ -f '$run/before.json' ] && [ -f '$run/after.json' ]"
check "2: the sandbox is gone" gone "$name"

fi
if part 3; then
# 3. Ctrl-C once during the check (after runs), again during after (the rest skipped)
mkdir -p "$work/3/ws" "$work/3/run"
name=sf-step-test-$$-3
names="$names $name"
cat > "$work/3/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/3/ws", "network": false,
 "work": {"before": [{"workdir": "", "argv": ["true"]}],
          "checks": [{"workdir": "", "argv": ["sleep", "300"]}],
          "after": [{"workdir": "", "argv": ["sh", "-c", "echo checkpoint > after.txt && ! pgrep -fx 'sleep 300'"]},
                    {"workdir": "", "argv": ["sleep", "300"]},
                    {"workdir": "", "argv": ["sh", "-c", "echo never > never.txt"]}]},
 "timeout_seconds": 600}
EOF
run=$work/3/run
events=$work/3/events.ndjson
own_group "$bin" step --spec "$work/3/spec.json" --dir "$run" > "$events" 2> "$work/3/stderr.txt" &
pid=$!
if wait_for "$events" '"phase":"before","seq":[0-9]*,"status":"ok"' 180; then
  sleep 3
  ctrl_c "$pid"
  if wait_for "$events" '"index":0,"kind":"check","ms":[0-9]*,"phase":"after"' 60; then
    sleep 3
    ctrl_c "$pid"
  fi
fi
wait "$pid"
code=$?
check "3: the step exits 130 (interrupted)" [ "$code" -eq 130 ]
check "3: the first Ctrl-C stopped the check before after ran" \
  json_ok "$run/report.json" "d['work']['after'][0]['exit'] == 0"
check "3: stdout carries only events" events_ok "$events"
check "3: the report is a checks report" report_ok "$run/report.json" checks
check "3: after ran after the first Ctrl-C; the second stopped it and skipped the rest" \
  json_ok "$run/report.json" \
  "len(d['work']['after']) == 2 and d['work']['after'][0]['exit'] == 0 and d['work']['after'][1]['exit'] != 0 and not d['work']['after'][1]['timed_out']"
check "3: after's file exists after the removal, the skipped entry's does not" \
  sh -c "[ -s '$work/3/ws/after.txt' ] && [ ! -e '$work/3/ws/never.txt' ]"
check "3: the sandbox is gone" gone "$name"

fi
if part 4; then
# 4. pre-warm, then a before that fails
mkdir -p "$work/4/ws" "$work/4/run"
name=sf-step-test-$$-4
names="$names $name"
cat > "$work/4/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/4/ws", "network": false,
 "work": {"before": [{"workdir": "", "argv": ["sh", "-c", "echo ran > before.txt; exit 5"]},
                     {"workdir": "", "argv": ["sh", "-c", "echo never > never.txt"]}],
          "checks": [{"workdir": "", "argv": ["sh", "-c", "echo never > checks.txt"]}],
          "after": [{"workdir": "", "argv": ["sh", "-c", "echo never > after.txt"]}]},
 "timeout_seconds": 120}
EOF
run=$work/4/run
"$bin" step --prewarm --spec "$work/4/spec.json" --dir "$run" > "$work/4/prewarm.ndjson" 2> "$work/4/stderr.txt"
code=$?
check "4: the pre-warm exits 0" [ "$code" -eq 0 ]
check "4: the pre-warm ran no before" \
  sh -c "[ ! -e '$work/4/ws/before.txt' ] && ! grep -q '\"phase\":\"before\"' '$work/4/prewarm.ndjson'"
"$bin" step --spec "$work/4/spec.json" --dir "$run" > "$work/4/events.ndjson" 2>> "$work/4/stderr.txt"
code=$?
check "4: the continued step exits 1 (a before entry failed)" [ "$code" -eq 1 ]
check "4: stdout carries only events" events_ok "$work/4/events.ndjson"
check "4: the report is a checks report" report_ok "$run/report.json" checks
check "4: the report says the checks never started, in phase work" \
  json_ok "$run/report.json" \
  "not d['ok'] and d['phase'] == 'work' and not d['work']['started'] and [e['exit'] for e in d['work']['before']] == [5] and d['work']['after'] == [] and d['work']['results'] == [] and 'did not start' in d['error']"
check "4: only the failing before entry ran" \
  sh -c "[ -s '$work/4/ws/before.txt' ] && [ ! -e '$work/4/ws/never.txt' ] && [ ! -e '$work/4/ws/checks.txt' ] && [ ! -e '$work/4/ws/after.txt' ]"
check "4: the sandbox is gone" gone "$name"

fi
if part 5; then
# 5. the spec errors: exit 2 before anything is created, and no report
mkdir -p "$work/5/ws"
name=sf-step-test-$$-5
names="$names $name"
cat > "$work/5/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "kits": ["claude-acp"], "workspace": "$work/5/ws",
 "allow_hosts": ["api.anthropic.com"], "work": {"agent": {}}, "timeout_seconds": 120}
EOF
"$bin" step --protocol > "$work/5/protocol.out" 2> "$work/5/protocol.err"
code=$?
check "5: the deprecated step --protocol prints 2, exit 0, one warning naming the row" \
  sh -c "[ $code -eq 0 ] && [ \"\$(cat '$work/5/protocol.out')\" = 2 ] && [ \$(wc -l < '$work/5/protocol.err') -eq 1 ] && grep -q 'deprecations.md#step-protocol' '$work/5/protocol.err'"
refused() {   # refused <label> <sed expression>: the spec with that change is exit 2, naming <grep>
  sed "$2" "$work/5/spec.json" > "$work/5/$1.json"
  "$bin" step --spec "$work/5/$1.json" --dir "$work/5/refused" > "$work/5/$1.out" 2> "$work/5/$1.err"
  code=$?
  check "5: $1 is exit 2 and named ($3)" sh -c "[ $code -eq 2 ] && grep -q -- '$3' '$work/5/$1.err' && [ ! -s '$work/5/$1.out' ]"
}
refused protocol 's/"name"/"protocol": 3, "name"/' 'protocol 3 is not one'
for field in prompt_file:'"p.md"' model:'"haiku"' effort:'"high"' max_turns:3 args:'["--tools"]' usage_stop:'{"five_hour": 0.9}'; do
  refused "${field%%:*}" "s/\"agent\": {}/\"agent\": {\"${field%%:*}\": ${field#*:}}/" "unknown field \`${field%%:*}\`"
done
refused no-acp-kit 's/"kits": \["claude-acp"\]/"kits": []/' 'needs the ACP kit for claude'
refused two-acp-kits 's/"kits": \["claude-acp"\]/"kits": ["claude-acp", "opencode-acp"]/' 'exactly one'
refused other-harness 's/"kits": \["claude-acp"\]/"kits": ["opencode-acp"]/' 'serves opencode'
refused acp-in-checks 's/"agent": {}/"checks": [{"workdir": "", "argv": ["true"]}]/' 'a checks step runs no adapter'
refused negative-grace 's/"agent": {}/"agent": {"stop_grace_seconds": -1}/' 'stop_grace_seconds must be 0 or more'
refused no-work-time 's/"agent": {}/"agent": {"stop_grace_seconds": 120}/' 'leaves the agent no time'
check "5: no refused spec made a report" [ ! -e "$work/5/refused/report.json" ]
check "5: no refused spec made a sandbox" gone "$name"
fi
if part 6; then
# 6. kits_prebuilt, with a probe kit in a user kit folder that builds in seconds; its
#    mark is new for each run, so the first `kit build` builds
mkdir -p "$work/6/kits/sfprobe" "$work/6/ws"
probe() {   # probe <mark>: the probe kit with that mark
  cat > "$work/6/kits/sfprobe/sfprobe.yaml" <<EOF
# syntax=docker/sandbox-kit:3
# The probe kit of tests/step-test.sh: one variable, no download.
schemaVersion: "3"
kind: mixin
description: The probe kit of tests/step-test.sh.

build: |
  FROM scratch
  ENV SBX_KIT_SFPROBE=1
  ENV SFPROBE_MARK=$1
EOF
}
probe "one-$$"
export AISBX_KITS_PATH="$work/6/kits"
"$bin" kit build --kit sfprobe --json > "$work/6/build1.json" 2> "$work/6/build.txt"
check "6: kit build exits 0 and built the probe kit" \
  json_ok "$work/6/build1.json" \
  "d['status'] == 'built' and d['kits'] == ['sfprobe'] and [i['kit'] for i in d['images']] == ['claude-anthropic', 'sfprobe'] and d['images'][1]['status'] == 'built' and len(d['key']) == 16"
"$bin" kit build --kit sfprobe --json > "$work/6/build2.json" 2>> "$work/6/build.txt"
check "6: a second kit build finds the images cached, under the same key" \
  python3 -c "
import json
a, b = (json.load(open('$work/6/build%d.json' % i)) for i in (1, 2))
assert b['status'] == 'cached' and b['key'] == a['key'] and b['images'] == [dict(i, status='cached') for i in a['images']], (a, b)
"
key1=$(python3 -c "import json, sys; print(json.load(open(sys.argv[1]))['key'])" "$work/6/build1.json")
"$bin" doctor --json --kit sfprobe > "$work/6/doctor1.json"
check "6: doctor says the kit set is ready" \
  json_ok "$work/6/doctor1.json" "d['kit_images'][0]['state'] == 'ready' and d['kit_images'][0]['key'] == '$key1'"
prebuilt_spec() {   # prebuilt_spec <n>: a checks step with kits_prebuilt
  name=sf-step-test-$$-$1
  names="$names $name"
  mkdir -p "$work/6/run$1"
  cat > "$work/6/spec$1.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "kits": ["sfprobe"], "kits_prebuilt": true,
 "workspace": "$work/6/ws", "network": false,
 "work": {"checks": [{"workdir": "", "argv": ["sh", "-c", "echo \$SFPROBE_MARK"]}]},
 "timeout_seconds": 120}
EOF
}
prebuilt_spec 6
"$bin" step --spec "$work/6/spec6.json" --dir "$work/6/run6" > "$work/6/events6.ndjson" 2> "$work/6/stderr6.txt"
code=$?
check "6: the prebuilt step exits 0" [ "$code" -eq 0 ]
check "6: stdout carries only events" events_ok "$work/6/events6.ndjson"
check "6: the report is a checks report with the kit key" \
  json_ok "$work/6/run6/report.json" "d['ok'] and d['kit_key'] == '$key1' and 'error_kind' not in d"
check "6: the create built no kit image" \
  sh -c "grep -q 'sfprobe — cached' '$work/6/stderr6.txt' && ! grep -qE 'building|— built' '$work/6/stderr6.txt'"
check "6: the check saw the probe kit's image" \
  json_ok "$work/6/run6/checks.json" "d[0]['stdout'].strip() == 'one-$$'"
check "6: the sandbox is gone" gone "$name"
probe "two-$$"
"$bin" doctor --json --kit sfprobe > "$work/6/doctor2.json"
check "6: doctor says the kit set is stale once a kit file changed" \
  json_ok "$work/6/doctor2.json" "d['kit_images'][0]['state'] == 'stale' and not d['ok']"
prebuilt_spec 7
"$bin" step --spec "$work/6/spec7.json" --dir "$work/6/run7" > "$work/6/events7.ndjson" 2> "$work/6/stderr7.txt"
code=$?
check "6: the step after the change exits 125" [ "$code" -eq 125 ]
check "6: stdout carries only events" events_ok "$work/6/events7.ndjson"
check "6: the report says kit_image, in phase create, at once" \
  json_ok "$work/6/run7/report.json" \
  "not d['ok'] and d['phase'] == 'create' and d['error_kind'] == 'kit_image' and d['error'].startswith('kit image not built: claude-anthropic, sfprobe; run aisbx kit build') and d['ms']['total'] < 10000"
check "6: nothing was created or built" \
  sh -c "! grep -q '\"aisbx\",\"up\"' '$work/6/events7.ndjson' && ! grep -q 'KITS' '$work/6/stderr7.txt'"
check "6: the sandbox does not exist" gone "$name"
"$bin" kit build --kit sfprobe --json > "$work/6/build3.json" 2>> "$work/6/build.txt"
check "6: kit build builds the changed kit" json_ok "$work/6/build3.json" "d['status'] == 'built' and d['key'] != '$key1'"
# The failed run stays, as the kit-missing fixture; the same step runs again in a fresh folder.
mv "$work/6/run7" "$work/6/run7-missing"
mv "$work/6/events7.ndjson" "$work/6/events7-missing.ndjson"
"$bin" step --spec "$work/6/spec7.json" --dir "$work/6/run7" > "$work/6/events7.ndjson" 2> "$work/6/stderr7.txt"
code=$?
check "6: then the same step exits 0, on the changed kit" \
  sh -c "[ $code -eq 0 ] && grep -q 'two-$$' '$work/6/run7/checks.json'"
check "6: the sandbox is gone" gone "$name"
unset AISBX_KITS_PATH
# The probe's images (its kit images, and the sandbox images stacked from them) and records go; the
# kit images of the kits shipped here stay, as removing a tag keeps an image that another tag names.
{
  for f in "$work"/6/build*.json; do
    python3 -c "import json, sys; print(json.load(open(sys.argv[1]))['images'][1]['image'])" "$f"
  done
  for f in "$work"/6/run*/report.json; do
    python3 -c "
import json, sys
image = json.load(open(sys.argv[1]))['image']
if image.startswith('sandbox-kit-assembled:'):
    print('\n'.join(image + s for s in ('', '-kit-0', '-kit-1', '-template')))
" "$f"
  done
} 2>/dev/null | sort -u | while read -r image; do
  sbx template rm --force "$image" >/dev/null 2>&1
done
python3 - <<'PY'
import glob, json, os
state = os.environ.get("XDG_STATE_HOME") or os.path.expanduser("~/.local/state")
for f in glob.glob(os.path.join(state, "aisbx", "kit-images", "*.json")):
    try:
        if json.load(open(f)).get("kits") == ["sfprobe"]:
            os.remove(f)
    except (OSError, ValueError):
        pass
PY

fi
if part 7; then
# 7. an agent step over ACP: claude-acp on claude-anthropic, one prompt, then work.after
mkdir -p "$work/7/ws" "$work/7/run"
printf 'hello from the workspace\n' > "$work/7/ws/data.txt"
printf 'Read the file data.txt and reply with its first word only.\n' > "$work/7/prompt.md"
name=sf-step-test-$$-7
names="$names $name"
cat > "$work/7/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "kits": ["claude-acp"], "workspace": "$work/7/ws",
 "allow_hosts": ["api.anthropic.com"], "probe_hosts": ["github.com"],
 "work": {"agent": {"stop_grace_seconds": 10},
          "after": [{"workdir": "", "argv": ["sh", "-c", "! pgrep -f '[c]laude-agent-acp' && echo after > after.txt"]}],
          "after_reserve_seconds": 30},
 "timeout_seconds": 300}
EOF
run=$work/7/run
python3 "$work/caller.py" "$bin" "$work/7/spec.json" "$run" "$work/7/events.ndjson" "$work/7/ws" "$work/7/prompt.md" \
  2> "$work/7/stderr.txt"
code=$?
check "7: the session exits 0" [ "$code" -eq 0 ]
check "7: stdout carries only events and envelopes" events_ok "$work/7/events.ndjson"
check "7: the report is an agent report" report_ok "$run/report.json" agent
check "7: the adapter answered, the caller closed the session, nothing was stopped" \
  json_ok "$run/report.json" \
  "d['ok'] and d['work']['started'] and d['work']['exit'] == 0 and d['work']['stopped'] is None and d['work']['acp']['closed_by'] == 'caller' and d['work']['acp']['kit'] == 'claude-acp' and d['work']['acp']['adapter'].startswith('@agentclientprotocol/claude-agent-acp ') and d['work']['acp']['messages_out'] == 3"
check "7: the prompt ended its turn and the answer named the file's first word" \
  python3 -c "
import json
ev = [json.loads(l)['msg'] for l in open('$work/7/events.ndjson') if '\"kind\":\"acp\"' in l]
assert any(m.get('id') == 2 and m['result']['stopReason'] == 'end_turn' for m in ev)
text = ''.join(m['params']['update']['content'].get('text', '') for m in ev if m.get('method') == 'session/update' and m['params']['update'].get('sessionUpdate') == 'agent_message_chunk')
assert 'hello' in text.lower(), text
"
check "7: acp.ndjson holds the wire, both ways" acp_log_ok "$run/acp.ndjson" "$work/7/events.ndjson"
check "7: acp-stderr.txt holds the adapter's stderr, and there is no stream.ndjson" \
  sh -c "[ -f '$run/acp-stderr.txt' ] && [ ! -e '$run/stream.ndjson' ]"
check "7: the adapter was gone when after ran" json_ok "$run/report.json" "[e['exit'] for e in d['work']['after']] == [0]"
check "7: the sandbox is gone" gone "$name"
fi

if part 8; then
# 8. network "open". Every host on 443 but deny_hosts and the local network; the
#    proof reaches example.com and finds the rest closed; the report lists where the step went.
#    Then the spec errors, and a pre-warm of an open step, which runs the open proof.
mkdir -p "$work/8/ws" "$work/8/run"
name=sf-step-test-$$-8open
names="$names $name"
cat > "$work/8/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/8/ws",
 "network": "open", "deny_hosts": ["github.com", "api.github.com", "*.githubusercontent.com"], "host_ports": [8080],
 "work": {"checks": [{"workdir": "", "argv": ["sh", "-c", "for u in https://example.com http://example.com https://github.com https://api.github.com https://raw.githubusercontent.com https://host.docker.internal:8080 https://10.0.0.1 http://169.254.169.254; do c=\$(curl -s -m 10 -o /dev/null -w '%{http_code}' \$u); echo \"\$u \${c:-none}\"; done"]}]},
 "timeout_seconds": 120}
EOF
run=$work/8/run
"$bin" step --spec "$work/8/spec.json" --dir "$run" > "$work/8/events.ndjson" 2> "$work/8/stderr.txt"
code=$?
check "8: the open step exits 0" [ "$code" -eq 0 ]
check "8: stdout carries only events" events_ok "$work/8/events.ndjson"
check "8: the report is a checks report" report_ok "$run/report.json" checks 2
check "8: network.mode is open" json_ok "$run/report.json" "d['network']['mode'] == 'open' and d['ok']"
check "8: the proof reached example.com and found every deny host, the host and the local network closed" \
  python3 -c "
import json
p = json.load(open('$run/policy.json'))
assert p['ok'] and p['network'] == 'open' and p['binding_wildcards'] == [], p
probes = {(x['protocol'], x['target']): x for x in p['probes']}
assert probes[('tcp', 'example.com:443')]['allowed'], probes
for t in ['example.com:80', 'github.com:443', 'api.github.com:443', 'aisbx-probe.githubusercontent.com:443',
          'host.docker.internal:443', 'host.docker.internal:8080', 'localhost:8080', '10.0.0.1:443',
          '172.16.0.1:443', '192.168.0.1:443', '169.254.169.254:80', '169.254.169.254:443']:
    assert not probes[('tcp', t)]['allowed'], t
assert not probes[('udp', 'example.com:443')]['allowed']
"
check "8: from inside, example.com answered and every closed host was refused" \
  python3 -c "
import json
out = json.load(open('$run/checks.json'))[0]['stdout'].split('\n')
codes = dict(l.split(' ', 1) for l in out if l.strip())
assert codes['https://example.com'] == '200', codes
assert all(c != '200' for u, c in codes.items() if u != 'https://example.com'), codes
"
check "8: the report lists the host the step reached, and what was blocked" \
  json_ok "$run/report.json" \
  "d['network']['foreign'] == ['example.com:443'] and {'github.com:443', 'example.com:80', 'raw.githubusercontent.com:443'} <= set(d['network']['blocked'])"
check "8: the sandbox is gone" gone "$name"
sed 's/"network": "open"/"allow_hosts": ["api.anthropic.com"], "network": "open"/' "$work/8/spec.json" > "$work/8/listed.json"
"$bin" step --spec "$work/8/listed.json" --dir "$work/8/refused" > /dev/null 2>&1
check "8: open with allow_hosts is a spec error (exit 2)" [ $? -eq 2 ]
check "8: no refused spec created a sandbox" gone "$name"
# A pre-warm runs the open proof (another deny list, so not the cached one), the continued step
# the work.
name=sf-step-test-$$-8warm
names="$names $name"
sed -e "s/sf-step-test-$$-8open/$name/" -e "s/\"api.github.com\", /\"api.github.com\", \"deny-$$.example.invalid\", /" "$work/8/spec.json" > "$work/8/warm.json"
"$bin" step --prewarm --spec "$work/8/warm.json" --dir "$work/8/warm" > "$work/8/prewarm.ndjson" 2> "$work/8/stderr-warm.txt"
code=$?
check "8: the pre-warm of an open step exits 0 after the open proof" \
  sh -c "[ $code -eq 0 ] && grep -q '\"phase\":\"prove\",\"probes\":[0-9]*,\"seq\":[0-9]*,\"status\":\"ok\"' '$work/8/prewarm.ndjson'"
check "8: the pre-warm's proof was open, not cached, and held" \
  json_ok "$work/8/warm/policy.json" "d['ok'] and d['network'] == 'open' and not d['cached'] and any(x['must_allow'] and x['allowed'] for x in d['probes'])"
"$bin" step --spec "$work/8/warm.json" --dir "$work/8/warm" > "$work/8/warm.ndjson" 2>> "$work/8/stderr-warm.txt"
code=$?
check "8: the continued open step exits 0" [ "$code" -eq 0 ]
check "8: the continued open step reached example.com" \
  json_ok "$work/8/warm/report.json" "d['ok'] and d['network']['mode'] == 'open' and d['network']['foreign'] == ['example.com:443']"
check "8: the sandbox is gone" gone "$name"
fi

if part 9; then
# 9. several steps at once. The images are built first (kit build); then three open
#    steps and one closed step start within one second, all kits_prebuilt, so that none builds.
#    Each open step reaches its own host; each report lists only its own; the closed step proves
#    and keeps its closed list. The three open steps have the same proof key, new to this run, and
#    write it at the same moment: all succeed, and the proof file is valid JSON. Like the closed
#    step, the open ones deny downloads.claude.ai, so no create updates Claude Code.
mkdir -p "$work/9"
"$bin" kit build --json > "$work/9/build.json" 2> "$work/9/build.txt"
check "9: kit build has the backend's image" json_ok "$work/9/build.json" "d['status'] in ('built', 'cached') and d['kits'] == []"
deny="deny-$$.example.invalid"
targets="example.com example.org example.net"
i=0
for host in $targets; do
  i=$((i + 1))
  mkdir -p "$work/9/ws$i" "$work/9/run$i"
  name=sf-step-test-$$-9open$i
  names="$names $name"
  cat > "$work/9/spec$i.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/9/ws$i", "kits_prebuilt": true,
 "network": "open", "deny_hosts": ["github.com", "downloads.claude.ai", "$deny"],
 "work": {"checks": [{"workdir": "", "argv": ["sh", "-c", "sleep 20; curl -sS -m 10 -o /dev/null -w '%{http_code}' https://$host"]}]},
 "timeout_seconds": 180}
EOF
done
mkdir -p "$work/9/ws0" "$work/9/run0"
name=sf-step-test-$$-9closed
names="$names $name"
cat > "$work/9/spec0.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/9/ws0", "kits_prebuilt": true,
 "allow_hosts": ["api.anthropic.com"], "probe_hosts": ["github.com", "example.com"],
 "work": {"checks": [{"workdir": "", "argv": ["sh", "-c", "sleep 20; for h in example.com example.org example.net; do curl -sS -m 10 -o /dev/null -w '%{http_code} ' https://\$h; done; true"]}]},
 "timeout_seconds": 180}
EOF
pids=""
for i in 1 2 3 0; do
  "$bin" step --spec "$work/9/spec$i.json" --dir "$work/9/run$i" > "$work/9/events$i.ndjson" 2> "$work/9/stderr$i.txt" &
  pids="$pids $!"
done
codes=""
for pid in $pids; do
  wait "$pid"
  codes="$codes $?"
done
check "9: all four steps exit 0 ($codes)" [ "$codes" = " 0 0 0 0" ]
check "9: the four started within one second" \
  python3 -c "
import json, datetime
ts = [datetime.datetime.fromisoformat(json.loads(open('$work/9/events%d.ndjson' % i).readline())['t'].replace('Z', '+00:00')) for i in range(4)]
assert (max(ts) - min(ts)).total_seconds() < 1, ts
"
check "9: the work of the four overlapped" \
  python3 -c "
import json, datetime
def span(i):
    ev = [json.loads(l) for l in open('$work/9/events%d.ndjson' % i)]
    w = [datetime.datetime.fromisoformat(e['t'].replace('Z', '+00:00')) for e in ev if e['kind'] == 'phase' and e['phase'] == 'work']
    return w[0], w[-1]
spans = [span(i) for i in range(4)]
assert max(s for s, _ in spans) < min(e for _, e in spans), spans
"
i=0
for host in $targets; do
  i=$((i + 1))
  check "9: open step $i reached $host, and its report lists only that host" \
    json_ok "$work/9/run$i/report.json" "d['ok'] and d['network']['mode'] == 'open' and d['network']['foreign'] == ['$host:443'] and d['work']['results'][0]['exit'] == 0"
  check "9: open step $i built nothing" sh -c "! grep -qE '— built' '$work/9/stderr$i.txt'"
done
check "9: the closed step proved its closed list and reached none of the open steps' hosts" \
  python3 -c "
import json
p = json.load(open('$work/9/run0/policy.json'))
r = json.load(open('$work/9/run0/report.json'))
probes = {x['target']: x['allowed'] for x in p['probes'] if x['protocol'] == 'tcp'}
assert p['ok'] and probes['api.anthropic.com:443'] and not probes['example.com:443'] and not probes['github.com:443'], p
assert not any(x['type'] == 'network' and x['decision'] == 'allow' and any('*' in res for res in x['resources']) for x in p['rules']), p['rules']
assert r['ok'] and r['network']['mode'] == 'hosts' and r['network']['foreign'] == [], r['network']
c = json.load(open('$work/9/run0/checks.json'))[0]['stdout'].split()
assert '200' not in c, c
assert {'example.com:443', 'example.org:443', 'example.net:443'} <= set(r['network']['blocked']), r['network']
"
check "9: the three open steps had one proof key; the proof file is valid JSON and green" \
  python3 -c "
import json, os
keys = {json.load(open('$work/9/run%d/policy.json' % i))['key'] for i in (1, 2, 3)}
assert len(keys) == 1, keys
state = os.environ.get('XDG_STATE_HOME') or os.path.expanduser('~/.local/state')
d = json.load(open(os.path.join(state, 'aisbx', 'proofs', keys.pop() + '.json')))
assert all(x['allowed'] == x['must_allow'] for x in d['results']), d
"
for i in 1 2 3 0; do
  check "9: stdout of step $i carries only events" events_ok "$work/9/events$i.ndjson"
done
for i in 1 2 3; do check "9: open step $i is gone" gone "sf-step-test-$$-9open$i"; done
check "9: the closed step is gone" gone "sf-step-test-$$-9closed"
check "9: no open rule is left in the policy" sh -c "! sbx policy ls --json | grep -q '\\*\\*:443'"
fi

if part 10; then
# 10. the concurrency limit. With AISBX_STEP_MAX_CONCURRENT=1 and one step running, the
#     next is refused before anything is created: exit 5, also under --prewarm; doctor names the
#     limit.
mkdir -p "$work/10/ws" "$work/10/hold"
name=sf-step-test-$$-10hold
names="$names $name"
cat > "$work/10/hold.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "workspace": "$work/10/ws", "network": false,
 "work": {"checks": [{"workdir": "", "argv": ["sleep", "300"]}]}, "timeout_seconds": 600}
EOF
AISBX_STEP_MAX_CONCURRENT=1 "$bin" step --spec "$work/10/hold.json" --dir "$work/10/hold" > "$work/10/hold.ndjson" 2> "$work/10/hold.txt" &
pid=$!
wait_for "$work/10/hold.ndjson" '"phase":"refuse","seq":[0-9]*,"status":"ok"' 60
busy=sf-step-test-$$-10busy
names="$names $busy"
sed -e "s/$name/$busy/" -e 's/"sleep", "300"/"true"/' "$work/10/hold.json" > "$work/10/spec.json"
AISBX_STEP_MAX_CONCURRENT=1 "$bin" step --spec "$work/10/spec.json" --dir "$work/10/run" > "$work/10/events.ndjson" 2> "$work/10/stderr.txt"
code=$?
check "10: a step beyond the limit exits 5" [ "$code" -eq 5 ]
check "10: stdout carries only events" events_ok "$work/10/events.ndjson"
check "10: the report says refuse, error_kind concurrency, and nothing was created" \
  json_ok "$work/10/run/report.json" \
  "d['exit'] == 5 and d['phase'] == 'refuse' and d['error_kind'] == 'concurrency' and 'AISBX_STEP_MAX_CONCURRENT' in d['error'] and d['ms']['total'] < 10000"
check "10: no create" sh -c "! grep -q '\"phase\":\"create\"' '$work/10/events.ndjson'"
AISBX_STEP_MAX_CONCURRENT=1 "$bin" step --prewarm --spec "$work/10/spec.json" --dir "$work/10/warm" > /dev/null 2>&1
check "10: --prewarm is refused the same way" [ $? -eq 5 ]
sed 's/"name"/"protocol": 1, "name"/' "$work/10/spec.json" > "$work/10/spec1.json"
AISBX_STEP_MAX_CONCURRENT=1 "$bin" step --spec "$work/10/spec1.json" --dir "$work/10/run1" > /dev/null 2> "$work/10/stderr1.txt"
check "10: a spec with the deprecated protocol 1 keeps exit 3" [ $? -eq 3 ]
AISBX_STEP_MAX_CONCURRENT=1 "$bin" doctor --json > "$work/10/doctor.json"
check "10: doctor names the limit and the running step" \
  json_ok "$work/10/doctor.json" "d['step_concurrency']['max'] == 1 and d['step_concurrency']['running'] >= 1 and d['step_concurrency']['exit'] == 5"
check "10: the refused step does not exist" gone "$busy"
kill -INT "$pid"
wait "$pid"
check "10: the holding step ends (Ctrl-C, exit 130)" [ $? -eq 130 ]
AISBX_STEP_MAX_CONCURRENT=1 "$bin" step --prewarm --spec "$work/10/spec.json" --dir "$work/10/warm" > /dev/null 2>&1
check "10: once it has ended, the next step may run (pre-warm exits 0)" [ $? -eq 0 ]
"$bin" rm "$busy" > /dev/null 2>&1
check "10: the sandboxes are gone" sh -c "! sbx ls --json | grep -q 'sf-step-test-$$-10'"
fi
if part 11; then
# 11. Ctrl-C to the caller's whole process group while the agent's tool runs. The sbx exec of the
#     adapter has a process group of its own, so the pipe stays up: aisbx says `stopping`, the
#     caller's session/cancel reaches the adapter, the prompt ends cancelled, and the caller ends the
#     session in the grace window, without a TERM.
mkdir -p "$work/11/ws" "$work/11/run"
name=sf-step-test-$$-11
names="$names $name"
printf '%s\n' "Run exactly this shell command with the Bash tool in the foreground and wait for it to \
finish: python3 -c 'import time; time.sleep(240)'" > "$work/11/prompt.md"
cat > "$work/11/spec.json" <<EOF
{"name": "$name", "backend": "claude-anthropic", "kits": ["claude-acp"], "workspace": "$work/11/ws",
 "allow_hosts": ["api.anthropic.com"],
 "work": {"agent": {"stop_grace_seconds": 30},
          "after": [{"workdir": "", "argv": ["sh", "-c", "! pgrep -f '[c]laude-agent-acp' && ! pgrep -f '^python3 -c import time'"]}]},
 "timeout_seconds": 400}
EOF
run=$work/11/run
own_group python3 "$work/caller.py" "$bin" "$work/11/spec.json" "$run" "$work/11/events.ndjson" "$work/11/ws" \
  "$work/11/prompt.md" cancel 2> "$work/11/stderr.txt" &
pid=$!
ran=
i=0
while [ "$i" -lt 240 ] && kill -0 "$pid" 2>/dev/null; do
  if sbx exec "$name" pgrep -f '^python3 -c import time' > /dev/null 2>&1; then
    ran=1
    break
  fi
  sleep 1
  i=$((i + 1))
done
[ -n "$ran" ] && ctrl_c "$pid"
wait "$pid"
code=$?
if [ -n "$ran" ]; then
  check "11: the step exits 130 (interrupted)" [ "$code" -eq 130 ]
  check "11: stdout carries only events and envelopes" events_ok "$work/11/events.ndjson"
  check "11: the report is an agent report" report_ok "$run/report.json" agent
  check "11: stopping came first, the cancel reached the adapter, the prompt ended cancelled" \
    python3 -c "
import json
ev = [json.loads(l) for l in open('$work/11/events.ndjson')]
stop = next(i for i, e in enumerate(ev) if e['kind'] == 'stopping')
assert ev[stop]['reason'] == 'interrupt' and ev[stop]['grace_seconds'] == 30, ev[stop]
log = [json.loads(l) for l in open('$run/acp.ndjson')]
cancel = [l for l in log if l['dir'] == 'out' and l['msg'].get('method') == 'session/cancel']
assert len(cancel) == 1, cancel
assert any(e['kind'] == 'acp' and (e['msg'].get('result') or {}).get('stopReason') == 'cancelled' for e in ev[stop:])
"
  check "11: the caller ended the session in the window, without a stop" \
    json_ok "$run/report.json" "d['work']['stopped'] == 'interrupt' and d['work']['acp']['closed_by'] == 'caller'"
  check "11: the adapter and the tool's command were gone when after ran" \
    json_ok "$run/report.json" "d['work']['after'][0]['exit'] == 0"
else
  printf 'skip 11: the agent never ran the command (step exit %s), so nothing was interrupted\n' "$code"
fi
check "11: the sandbox is gone" gone "$name"
fi

if part 12; then
# 12. an agent step over ACP on OpenCode: opencode-acp on opencode-local, one prompt
if "$bin" local ls --json 2>/dev/null | python3 -c "import json, sys; sys.exit(0 if json.load(sys.stdin) else 1)"; then
  mkdir -p "$work/12/ws" "$work/12/run"
  printf 'Reply with the single word pong.\n' > "$work/12/prompt.md"
  name=sf-step-test-$$-12
  names="$names $name"
  # The step's network is closed but for allow_hosts: the engine's host and port.
  engine=$("$bin" local ls --json | python3 -c "import json, sys, urllib.parse; print(urllib.parse.urlsplit(json.load(sys.stdin)[0]['url']).netloc)")
  cat > "$work/12/spec.json" <<EOF
{"name": "$name", "backend": "opencode-local", "kits": ["opencode-acp"], "workspace": "$work/12/ws",
 "allow_hosts": ["$engine"], "work": {"agent": {}}, "timeout_seconds": 400}
EOF
  run=$work/12/run
  python3 "$work/caller.py" "$bin" "$work/12/spec.json" "$run" "$work/12/events.ndjson" "$work/12/ws" "$work/12/prompt.md" \
    2> "$work/12/stderr.txt"
  code=$?
  check "12: the OpenCode session exits 0" [ "$code" -eq 0 ]
  check "12: stdout carries only events and envelopes" events_ok "$work/12/events.ndjson"
  check "12: the report is an agent report" report_ok "$run/report.json" agent
  check "12: opencode acp answered the prompt, the caller closed the session" \
    python3 -c "
import json
d = json.load(open('$run/report.json'))
assert d['ok'] and d['work']['started'] and d['work']['acp']['adapter'] == 'opencode acp' and d['work']['acp']['closed_by'] == 'caller', d['work']
ev = [json.loads(l)['msg'] for l in open('$work/12/events.ndjson') if '\"kind\":\"acp\"' in l]
assert next(m for m in ev if m.get('id') == 0)['result']['protocolVersion'] == 1
assert any(m.get('id') == 2 and 'result' in m for m in ev), [m for m in ev if 'id' in m]
"
  check "12: acp.ndjson holds the wire, both ways" acp_log_ok "$run/acp.ndjson" "$work/12/events.ndjson"
  check "12: the sandbox is gone" gone "$name"
else
  printf 'skip 12: aisbx has no local engine (aisbx local add), so opencode-local cannot run\n'
fi
fi

if part 13; then
# 13. a sandbox without an ACP kit is unchanged: `aisbx up` on claude-anthropic has no aisbx-acp
mkdir -p "$work/13/ws"
name=sf-step-test-$$-13
names="$names $name"
"$bin" up --backend claude-anthropic --skills off --no-mcp --no-host-folders --name "$name" "$work/13/ws" \
  > "$work/13/up.txt" 2>&1
check "13: aisbx up exits 0" [ $? -eq 0 ]
check "13: the sandbox has no ACP launcher and no ACP kit marker" \
  sbx exec "$name" sh -c '[ ! -e /usr/local/bin/aisbx-acp ] && [ -z "${SBX_KIT_CLAUDE_ACP:-}" ]'
"$bin" rm "$name" > /dev/null 2>&1
check "13: the sandbox is gone" gone "$name"
fi

# agent_step <n> <backend> <ACP kit> <allow_hosts JSON list> [extra spec fields]: an agent step
# with one prompt (reply with the first word of data.txt)
agent_step() {
  mkdir -p "$work/$1/ws" "$work/$1/run"
  printf 'hello from the workspace\n' > "$work/$1/ws/data.txt"
  printf 'Read the file data.txt and reply with its first word only.\n' > "$work/$1/prompt.md"
  name=sf-step-test-$$-$1
  names="$names $name"
  cat > "$work/$1/spec.json" <<EOF
{"name": "$name", "backend": "$2", "kits": ["$3"], "workspace": "$work/$1/ws", "allow_hosts": $4,
 ${5:+$5,} "work": {"agent": {"stop_grace_seconds": 10}}, "timeout_seconds": 400}
EOF
}
agent_run() {   # agent_run <n>: the step of agent_step through the caller, with the raw SDK messages
  CALLER_RAW=1 python3 "$work/caller.py" "$bin" "$work/$1/spec.json" "$work/$1/run" "$work/$1/events.ndjson" \
    "$work/$1/ws" "$work/$1/prompt.md" 2> "$work/$1/stderr.txt"
}
answered() {   # answered <n>: the prompt ended its turn, and the answer is the file's first word
  python3 -c "
import json
ev = [json.loads(l)['msg'] for l in open('$work/$1/events.ndjson') if '\"kind\":\"acp\"' in l]
assert any(m.get('id') == 2 and m.get('result', {}).get('stopReason') == 'end_turn' for m in ev), [m for m in ev if 'id' in m and 'method' not in m]
text = ''.join(m['params']['update']['content'].get('text', '') for m in ev if m.get('method') == 'session/update' and m['params']['update'].get('sessionUpdate') == 'agent_message_chunk')
assert 'hello' in text.lower(), text
"
}
agent_ok() {   # agent_ok <n> <exit>: the step exited 0, its report is ok, the caller closed the session
  [ "$2" -eq 0 ] && json_ok "$work/$1/run/report.json" \
    "d['ok'] and d['work']['started'] and d['work']['stopped'] is None and d['work']['acp']['closed_by'] == 'caller'"
}

if part 14; then
# 14. kit build with claude-acp, then an agent step with kits_prebuilt
mkdir -p "$work/14"
"$bin" kit build --kit claude-acp --json > "$work/14/build.json" 2> "$work/14/build.txt"
check "14: kit build exits 0 for claude-acp" [ $? -eq 0 ]
key=$(python3 -c "import json, sys; print(json.load(open(sys.argv[1]))['key'])" "$work/14/build.json" 2>/dev/null)
agent_step 14 claude-anthropic claude-acp '["api.anthropic.com"]' '"kits_prebuilt": true'
agent_run 14
code=$?
check "14: the prebuilt agent step exits 0, ok, closed by the caller" agent_ok 14 "$code"
check "14: stdout carries only events and envelopes" events_ok "$work/14/events.ndjson"
check "14: the report has the kit key" json_ok "$work/14/run/report.json" "d['kit_key'] == '$key'"
check "14: the create built no kit image" \
  sh -c "grep -q 'claude-acp — cached' '$work/14/stderr.txt' && ! grep -qE 'building|— built' '$work/14/stderr.txt'"
check "14: the prompt was answered" answered 14
check "14: system/init says bypassPermissions" sh -c "python3 -c \"
import json, sys
for l in open('$work/14/events.ndjson'):
    m = json.loads(l).get('msg', {})
    if m.get('method') == '_claude/sdkMessage' and m['params']['message'].get('subtype') == 'init':
        sys.exit(m['params']['message'].get('permissionMode') != 'bypassPermissions')
sys.exit(1)
\""
printf 'init claude-anthropic (login): %s\n' "$(init_of "$work/14/events.ndjson" || echo 'no system/init')"
check "14: the sandbox is gone" gone "$name"
fi

if part 15; then
# 15. pre-warm an agent step, then the continued step
agent_step 15 claude-anthropic claude-acp '["api.anthropic.com"]'
"$bin" step --prewarm --spec "$work/15/spec.json" --dir "$work/15/run" > "$work/15/prewarm.ndjson" 2> "$work/15/prewarm-stderr.txt"
code=$?
check "15: the pre-warm exits 0 and leaves prewarmed.json" sh -c "[ $code -eq 0 ] && [ -f '$work/15/run/prewarmed.json' ]"
check "15: the pre-warm started no adapter" sh -c "! grep -qE '\"kind\":\"(acp|stopping|acp_closed)\"' '$work/15/prewarm.ndjson'"
agent_run 15
code=$?
check "15: the continued agent step exits 0, ok, closed by the caller" agent_ok 15 "$code"
check "15: stdout carries only events and envelopes" events_ok "$work/15/events.ndjson"
check "15: the continued step created nothing" sh -c "! grep -q '\"phase\":\"create\"' '$work/15/events.ndjson'"
check "15: the prompt was answered" answered 15
printf 'init claude-anthropic (pre-warmed): %s\n' "$(init_of "$work/15/events.ndjson" || echo 'no system/init')"
check "15: the sandbox is gone" gone "$name"
fi

if part 16; then
# 16. the further backends, one prompt each; a skip line for each the host lacks
netloc() { python3 -c "import sys, urllib.parse; print(urllib.parse.urlsplit(sys.argv[1]).netloc)" "$1"; }
engine_url=$("$bin" local ls --json 2>/dev/null | python3 -c "
import json, sys, urllib.request
for e in json.load(sys.stdin):
    try:
        tags = json.load(urllib.request.urlopen(e['url'] + '/api/tags', timeout=3))
    except Exception:
        tags = {'models': [1]}   # not Ollama: take it that it serves a model
    if tags.get('models'):
        print(e['url'])
        break
")
if [ -n "$engine_url" ]; then
  agent_step 16l claude-local claude-acp "[\"$(netloc "$engine_url")\"]"
  agent_run 16l
  check "16: claude-local: exits 0, ok, closed by the caller" agent_ok 16l $?
  printf 'init claude-local: %s\n' "$(init_of "$work/16l/events.ndjson" || echo 'no system/init')"
  check "16: claude-local: the sandbox is gone" gone "$name"
else
  printf 'skip 16 claude-local: no local engine with a model (aisbx local add; ollama pull)\n'
fi
if [ -n "${STEP_TEST_LITELLM:-}" ]; then
  gateway=$("$bin" litellm ls --json 2>/dev/null | python3 -c "
import json, sys
print(next(c['url'] for c in json.load(sys.stdin) if c['name'] == sys.argv[1]))" "$STEP_TEST_LITELLM")
  for backend in claude-litellm opencode-litellm; do
    kit=claude-acp
    [ "$backend" = opencode-litellm ] && kit=opencode-acp
    agent_step "16$backend" "$backend" "$kit" "[\"$(netloc "$gateway")\"]" "\"litellm\": \"$STEP_TEST_LITELLM\""
    agent_run "16$backend"
    check "16: $backend: exits 0, ok, closed by the caller" agent_ok "16$backend" $?
    check "16: $backend: the prompt was answered" answered "16$backend"
    [ "$kit" = claude-acp ] && printf 'init %s: %s\n' "$backend" "$(init_of "$work/16$backend/events.ndjson" || echo 'no system/init')"
    check "16: $backend: the sandbox is gone" gone "$name"
  done
else
  printf 'skip 16 claude-litellm, opencode-litellm: set STEP_TEST_LITELLM=<connection name>\n'
fi
if [ -n "${STEP_TEST_TOKEN:-}" ]; then
  agent_step 16t claude-token claude-acp '["api.anthropic.com"]' "\"token\": \"$STEP_TEST_TOKEN\""
  agent_run 16t
  check "16: claude-token: exits 0, ok, closed by the caller" agent_ok 16t $?
  check "16: claude-token: the prompt was answered" answered 16t
  printf 'init claude-token: %s\n' "$(init_of "$work/16t/events.ndjson" || echo 'no system/init')"
  check "16: claude-token: the sandbox is gone" gone "$name"
else
  printf 'skip 16 claude-token: set STEP_TEST_TOKEN=<setup token name>\n'
fi
fi

for name in $names; do
  sbx rm --force "$name" >/dev/null 2>&1
done
if [ -n "${STEP_TEST_KEEP:-}" ]; then
  printf 'kept the run directories in %s\n' "$work"   # to take golden fixtures from
else
  rm -rf "$work"
fi
[ "$failures" -eq 0 ]
