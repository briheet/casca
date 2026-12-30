#!/usr/bin/env bash
# Live smoke test: runs the real binary against a throwaway home directory.
# Usage: smoke.sh <casca binary> <demo plugin binary> <example agent binary> <ghostty plugin binary>
# <shell plugin binary> <model agent binary> [home]. Exits non-zero on the first failed expectation. Never uses ~/.casca:
# every command gets an explicit --home. The Ghostty plugin runs with --fake: the smoke test never
# touches Ghostty. The shell plugin gets report lines written by this script, never a real shell.
set -euo pipefail

bin=$1
demo=$2
agent=$3
ghostty=$4
shell=$5
model=$6
home=${7:-$(mktemp -d)/casca-home}
unset CASCA_HOME
rm -rf "$home"
daemon_pid=
plugin_pid=
agent_pid=
ghostty_pid=
shell_pid=
standin_pid=
model_pid=

casca() { "$bin" --home "$home" "$@"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
expect() { # expect <description> <text> <pattern>
    grep -Eq -- "$3" <<<"$2" || fail "$1: expected /$3/ in: $2"
    echo "ok: $1"
}
# GNU stat first: BSD stat rejects `-c` without printing anything.
mode() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }
cleanup() {
    if [ -n "$plugin_pid" ]; then kill "$plugin_pid" 2>/dev/null || true; fi
    if [ -n "$agent_pid" ]; then kill "$agent_pid" 2>/dev/null || true; fi
    if [ -n "$ghostty_pid" ]; then kill "$ghostty_pid" 2>/dev/null || true; fi
    if [ -n "$shell_pid" ]; then kill "$shell_pid" 2>/dev/null || true; fi
    if [ -n "$standin_pid" ]; then kill "$standin_pid" 2>/dev/null || true; fi
    if [ -n "$model_pid" ]; then kill "$model_pid" 2>/dev/null || true; fi
    if [ -n "$daemon_pid" ]; then kill -9 "$daemon_pid" 2>/dev/null || true; fi
}
trap cleanup EXIT

start_daemon() {
    # Run the binary directly so that `$!` is its pid, not a wrapper shell's.
    "$bin" --home "$home" daemon 2>>"$home.log" &
    daemon_pid=$!
    # Answering, not just the socket file: a killed daemon leaves a stale one.
    for _ in $(seq 100); do
        casca status >/dev/null 2>&1 && return
        sleep 0.05
    done
    fail "daemon did not answer on its socket"
}

# Stop with the given signal; expect exit 0, the socket removed, and
# `core.stopped` as the last event.
stop_daemon() {
    kill "-$1" "$daemon_pid"
    wait "$daemon_pid" || fail "daemon exited non-zero on SIG$1"
    daemon_pid=
    [ ! -e "$home/casca.sock" ] || fail "socket left behind after SIG$1"
    echo "ok: SIG$1 stops the daemon and removes the socket"
}

start_daemon
expect "home is 0700" "$(mode "$home")" '^700$'
expect "socket is 0600" "$(mode "$home/casca.sock")" '^600$'
expect "status" "$(casca status)" 'protocol'
expect "database is 0600" "$(mode "$home/casca.db")" '^600$'
expect "write-ahead log is 0600" "$(mode "$home/casca.db-wal")" '^600$'

second=$(casca daemon 2>&1) && fail "a second daemon started"
expect "second daemon refused" "$second" 'already running'

emitted=$(casca emit smoke.test hello world)
id=${emitted%% *}
expect "emit prints id and trace" "$emitted" '^[0-9]+ [0-9a-f]{12}$'
expect "show" "$(casca show "$id")" 'smoke\.test'
expect "call built-in" "$(casca call event.query '{"filter":{"kind_prefix":"smoke."}}')" 'hello world'
missing=$(casca call window.list 2>&1) && fail "call without a provider succeeded"
expect "call without provider" "$missing" 'no provider'
invalid=$(casca emit 'bad kind' 2>&1) && fail "an invalid kind was accepted"
expect "invalid kind refused" "$invalid" 'names must be 1-128 characters'

# The failed call above is a problem, and its trace renders.
expect "failed call names the call, caller and trace" "$missing" 'window\.list for casca#[0-9]+, trace [0-9a-f]{12}'
problems=$(casca problems)
expect "failed call is a problem" "$problems" 'call\.failed .*window\.list for casca#[0-9]+ -> none: no provider'
trace=$(awk '/call\.failed/ { print $5; exit }' <<<"$problems")
rendered=$(casca trace "${trace:0:6}")
expect "trace renders with its status" "$rendered" "^trace $trace failed 2 events"
expect "trace shows the call" "$rendered" 'rpc\.call window\.list -> none'
expect "trace shows the result under the call" "$rendered" '^  \+[0-9]+ms +[0-9]+ [0-9:.]+ [0-9a-f]{6} core rpc\.result window\.list error'
expect "search finds events by word" "$(casca search smoke hello)" 'smoke\.test hello world'
big=$(casca emit smoke.big --payload "{\"blob\":\"$(head -c 500000 /dev/zero | tr '\0' x)\"}")
shown=$(casca show "${big%% *}")
[ "${#shown}" -lt 5000 ] || fail "show printed ${#shown} bytes of a 500 kB payload"
expect "show bounds a large payload" "$shown" 'truncated: .* --full for all'
[ "$(casca show --full "${big%% *}" | wc -c)" -gt 500000 ] || fail "show --full did not print the whole payload"
echo "ok: show --full prints the whole payload"
doctor=$(casca doctor) || fail "doctor failed with a healthy daemon: $doctor"
expect "doctor passes every check" "$doctor" 'PASS build'

# SEC-8: control characters from the log never reach the terminal raw.
casca call event.emit "{\"kind\":\"smoke.esc\",\"payload\":{\"text\":\"a\\u001b[2Jb\"}}" >/dev/null
"$bin" --home "$home" tail -n 50 >"$home.tail" &
tail_pid=$!
sleep 0.3
casca emit smoke.live while tailing >/dev/null
sleep 0.3
kill "$tail_pid"
wait "$tail_pid" 2>/dev/null || true
expect "tail replays" "$(cat "$home.tail")" 'core\.started'
expect "tail follows live events" "$(cat "$home.tail")" 'smoke\.live'
expect "no client left connected" "$(casca status)" 'clients 1$'
if casca show "$((id + 1))" | LC_ALL=C grep -q $'\x1b'; then fail "raw ESC in show output"; fi
echo "ok: no raw escape characters in output"

# A plugin's nodes appear in the tree, and a call addressed to a node reaches it.
"$demo" "$home/casca.sock" &
plugin_pid=$!
for _ in $(seq 100); do
    casca tree | grep -q 'demo/t1' && break
    sleep 0.05
done
tree=$(casca tree)
expect "tree shows the plugin's nodes" "$tree" '^demo/w1 window "Demo" \[\]$'
expect "tree shows the terminal under its window" "$tree" '^  demo/t1 terminal "demo shell" \[terminal@1\] mount tty:demo1$'
casca call terminal.send_text '{"node":"demo/t1","text":"ls -la"}' >/dev/null
expect "a node call reaches its plugin" "$(casca call terminal.commands '{"node":"demo/t1"}')" '"command": "ls -la"'
unknown=$(casca call terminal.send_text '{"node":"demo/t9","text":"x"}' 2>&1) && fail "a call to an unknown node succeeded"
expect "unknown node is refused" "$unknown" 'no node demo/t9; list the tree again'
undeclared=$(casca call terminal.search '{"node":"demo/t1","text":"x"}' 2>&1) && fail "an undeclared method was served"
expect "undeclared method is refused" "$undeclared" 'does not support terminal\.search'

# An agent with a manifest that owns `demo`: asks, a question back, cancel, an outward call held.
wait_for() { # wait_for <file> <pattern>
    for _ in $(seq 100); do
        grep -Eq -- "$2" "$1" 2>/dev/null && return
        sleep 0.05
    done
    fail "no /$2/ in $1: $(cat "$1")"
}
mkdir -p "$home/manifests"
echo '{"name": "agent.example", "kind": "agent", "role": "scripted example agent", "owns": ["demo"]}' >"$home/manifests/agent.example.json"
casca call manifest.reload >/dev/null
"$agent" "$home/casca.sock" &
agent_pid=$!
for _ in $(seq 100); do
    casca tree | grep -q 'agent.example/self' && break
    sleep 0.05
done
expect "agents lists the agent, what it owns and its connection" "$(casca agents)" '^agent\.example agent owns demo agent\.example#[0-9]+ 0 open "scripted example agent"$'
answered=$(casca ask demo/t1 hello there)
expect "an ask about a node goes to its owner's agent" "$answered" '^task/[0-9]+ agent\.example pending trace [0-9a-f]{12}$'
expect "ask prints the result" "$answered" '^done: echo: hello there$'
expect "ask prints the evidence" "$answered" '^  evidence: node agent\.example/self$'
casca ask agent.example question >"$home.ask" 2>&1 &
ask_pid=$!
wait_for "$home.ask" 'answer with: casca answer task/[0-9]+'
expect "ask shows the question" "$(cat "$home.ask")" '^question 1: which one\? \[a \| b\]$'
expect "answer" "$(casca answer "$(awk 'NR==1 {print $1}' "$home.ask")" b)" '^task/[0-9]+ (working|done)$'
wait "$ask_pid" || fail "ask of a question failed: $(cat "$home.ask")"
expect "the answer reaches the agent" "$(cat "$home.ask")" '^done: answered: b$'
long=$(casca ask --detach agent.example long)
expect "ask --detach returns at once" "$long" '^task/[0-9]+ agent\.example pending'
expect "cancel" "$(casca cancel "${long%% *}" --reason smoke)" "^${long%% *} cancelled$"
casca ask agent.example send >"$home.send" 2>&1 &
send_pid=$!
for _ in $(seq 100); do
    casca approvals | grep -q '^approval' && break
    sleep 0.05
done
held=$(casca approvals)
expect "an outward call is held" "$held" '^approval [0-9]+: x-example\.send on agent\.example/self \(outward\) by agent\.example#[0-9]+ for casca#[0-9]+'
held_id=$(awk '/^approval/ {sub(":", "", $2); print $2; exit}' <<<"$held")
expect "approve" "$(casca approve "$held_id")" "^approval $held_id allowed$"
wait "$send_pid" || fail "ask of an outward call failed: $(cat "$home.send")"
expect "the approved call went on" "$(cat "$home.send")" '^done: sent after approval$'
tasks=$(casca tasks --all)
expect "tasks lists the cancelled task" "$tasks" '^task/[0-9]+ cancelled agent\.example for casca#[0-9]+ .*"long"$'
expect "tasks lists the done ones" "$tasks" '^task/[0-9]+ done agent\.example for casca#[0-9]+ .*"send"$'
kill "$agent_pid"
wait "$agent_pid" 2>/dev/null || true
agent_pid=

# The Ghostty plugin on its in-memory Ghostty: tree, mount keys, open, input, refusals, close.
"$ghostty" --fake "$home/casca.sock" &
ghostty_pid=$!
for _ in $(seq 100); do
    casca tree | grep -q 'ghostty/app' && break
    sleep 0.05
done
tree=$(casca tree)
expect "ghostty publishes the app" "$tree" '^ghostty/app app "Ghostty 1\.4\.0" \[terminal@1\]$'
expect "ghostty publishes windows and tabs" "$tree" '^    ghostty/tab-1 tab "zsh" \[gui@1\]$'
expect "ghostty terminals are mounts keyed by tty" "$tree" '^      ghostty/00000000-0000-0000-0000-000000000001 terminal "zsh" \[gui@1 terminal@1\] mount tty:/dev/fake1$'
opened=$(casca call terminal.open '{"node":"ghostty/tab-group-1","place":"tab"}')
expect "ghostty opens a tab" "$opened" '"node": "ghostty/00000000-0000-0000-0000-000000000002"'
new='ghostty/00000000-0000-0000-0000-000000000002'
casca call terminal.send_text "{\"node\":\"$new\",\"text\":\"ls\"}" >/dev/null
casca call terminal.send_keys "{\"node\":\"$new\",\"keys\":[\"enter\"]}" >/dev/null
echo "ok: ghostty takes text and keys on the new terminal"
nooutput=$(casca call terminal.output "{\"node\":\"$new\"}" 2>&1) && fail "ghostty served terminal.output"
expect "ghostty does not offer screen content" "$nooutput" 'does not support terminal\.output'
casca call gui.close "{\"node\":\"$new\"}" >/dev/null
for _ in $(seq 100); do
    casca tree | grep -q "$new" || break
    sleep 0.05
done
if casca tree | grep -q "$new"; then fail "a closed ghostty terminal stayed in the tree"; fi
echo "ok: a closed ghostty terminal leaves the tree"

# The model adapter as the Ghostty agent with the scripted backend (no model, no CLI, no
# network): it reads the tree through its tools and ends done with what it read as evidence.
repo=$(pwd)
printf '%s\n' "{\"name\": \"agent.ghostty\", \"kind\": \"agent\", \"role\": \"knows Ghostty\",
 \"owns\": [\"ghostty\"], \"methods\": [\"gui.*\", \"terminal.open\"],
 \"model\": {\"backend\": \"script\", \"profile\": \"$repo/plugins/ghostty/agent/profile.md\",
           \"knowledge\": \"$repo/plugins/ghostty/knowledge/index.md\"}}" >"$home/manifests/agent.ghostty.json"
casca call manifest.reload >/dev/null
CASCA_SOCKET="$home/casca.sock" CASCA_AGENT=agent.ghostty "$model" --home "$home" 2>>"$home.log" &
model_pid=$!
for _ in $(seq 100); do
    casca agents | grep -Eq '^agent\.ghostty .*#[0-9]+' && break
    sleep 0.05
done
modeled=$(casca ask agent.ghostty what is open)
expect "the model agent ends done" "$modeled" '^done: listed the tree$'
expect "the model agent gives what it read as evidence" "$modeled" '^  evidence: node ghostty/app'
if ls "$home/agents/agent.ghostty" | grep -q '^w'; then fail "a model session directory stayed"; fi
echo "ok: the model agent's session directory is removed"
kill "$model_pid"
wait "$model_pid" 2>/dev/null || true
model_pid=
kill "$ghostty_pid"
wait "$ghostty_pid" 2>/dev/null || true
ghostty_pid=
kill "$plugin_pid"
wait "$plugin_pid" 2>/dev/null || true
plugin_pid=
for _ in $(seq 100); do
    casca tree | grep -q '^demo/' || break
    sleep 0.05
done
# What is left are the tasks the core keeps.
if casca tree | grep -q '^ *demo/'; then fail "the demo plugin's nodes stayed: $(casca tree)"; fi
echo "ok: a plugin's nodes go with it"

# The shell plugin, fed report lines as a shell hook writes them. A `sleep` stands in for the
# shell: the plugin checks that the pid still runs a program of the reported shell's name.
"$shell" --home "$home" &
shell_pid=$!
for _ in $(seq 100); do
    [ -d "$home/shell" ] && break
    sleep 0.05
done
[ -d "$home/shell" ] || fail "the shell plugin did not create its spool"
echo "ok: the shell plugin creates its spool once joined"
/bin/sleep 60 &  # the system one: its process is named `sleep` (coreutils is one binary)
standin_pid=$!
s=$standin_pid
line() { echo "{\"v\":1,\"shell\":\"sleep\",\"pid\":$s,\"tty\":\"/dev/smoke1\",$1}"; }
{
    line '"event":"start","command":"make test","directory":"/work","at_ms":1000'
    line '"event":"end","exit":2,"duration_ms":1500,"at_ms":2500'
    line '"event":"start","command":"ls","directory":"/work","at_ms":3000'
    line '"event":"end","exit":0,"duration_ms":4,"at_ms":3004'
} >>"$home/shell/$s.jsonl"
for _ in $(seq 100); do
    casca tree | grep -q "shell/session-$s" && break
    sleep 0.05
done
expect "a shell session is a node attached by its tty" "$(casca tree)" "^shell/session-$s shell \"sleep in /work: ls \(ok\)\" \[terminal@1\]$"
listed=$(casca call terminal.commands "{\"node\":\"shell/session-$s\"}")
expect "commands lists newest first" "$(tr -d ' \n' <<<"$listed")" '"command":"ls".*"command":"maketest"'
failed=$(casca call terminal.commands "{\"node\":\"shell/session-$s\",\"failed\":true}")
expect "commands filters failed ones" "$failed" '"exit_code": 2'
if grep -q '"command": "ls"' <<<"$failed"; then fail "failed filter kept a successful command"; fi
expect "a finished command is an event" "$(casca call event.query '{"filter":{"kind_prefix":"shell."}}')" "shell/session-$s: exit 2 in 1500 ms: make test"
if casca problems | grep -q 'make test'; then fail "a failed command became a problem"; fi
echo "ok: a failed command is not a problem"
nooutput=$(casca call terminal.output "{\"node\":\"shell/session-$s\"}" 2>&1) && fail "the shell plugin served terminal.output"
expect "the shell plugin does not offer output" "$nooutput" 'does not support terminal\.output'
kill "$standin_pid"
wait "$standin_pid" 2>/dev/null || true
standin_pid=
for _ in $(seq 100); do
    casca tree | grep -q "shell/session-$s" || break
    sleep 0.05
done
if casca tree | grep -q "shell/session-$s"; then fail "the session stayed after its shell exited"; fi
echo "ok: a session goes when its shell exits"
kill "$shell_pid"
wait "$shell_pid" 2>/dev/null || true
shell_pid=
[ ! -e "$home/shell" ] || fail "the spool stayed after the shell plugin stopped"
echo "ok: the spool goes with the shell plugin"

stop_daemon INT
chmod 755 "$home"
open_home=$(casca daemon 2>&1) && fail "the daemon started in a home open to other users"
expect "home open to others is refused" "$open_home" 'lets other users in'
chmod 700 "$home"
start_daemon
last=$(casca call event.query '{"last":true,"limit":4}')
expect "core.stopped logged before restart" "$last" 'core\.stopped'
# A daemon killed without its shutdown is reported by the next one.
kill -9 "$daemon_pid"
wait "$daemon_pid" 2>/dev/null || true
daemon_pid=
start_daemon
expect "unclean end is a problem" "$(casca problems --since 1h)" 'shutdown\.unclean +[0-9a-f]{12} +[0-9]+ previous run .* ended without core\.stopped'
stop_daemon TERM
if casca status >/dev/null 2>&1; then fail "status succeeded with no daemon"; fi
echo "ok: status fails with no daemon"
doctor=$(casca doctor) && fail "doctor passed with no daemon"
expect "doctor without a daemon says how to start one" "$doctor" 'fix: +start the daemon'
expect "doctor without a daemon still checks the database" "$doctor" 'PASS integrity'
[ ! -e "$HOME/.casca" ] || echo "note: $HOME/.casca exists (not created or used by this script)"
echo "smoke test passed (home: $home)"
