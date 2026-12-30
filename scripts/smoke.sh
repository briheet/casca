#!/usr/bin/env bash
# Live smoke test: runs the real binary against a throwaway home directory.
# Usage: smoke.sh <casca binary> [home]. Exits non-zero on the first failed
# expectation. Never uses ~/.casca: every command gets an explicit --home.
set -euo pipefail

bin=$1
home=${2:-$(mktemp -d)/casca-home}
unset CASCA_HOME
rm -rf "$home"
daemon_pid=

casca() { "$bin" --home "$home" "$@"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
expect() { # expect <description> <text> <pattern>
    grep -Eq -- "$3" <<<"$2" || fail "$1: expected /$3/ in: $2"
    echo "ok: $1"
}
# GNU stat first: BSD stat rejects `-c` without printing anything.
mode() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }
cleanup() { if [ -n "$daemon_pid" ]; then kill -9 "$daemon_pid" 2>/dev/null || true; fi; }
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

stop_daemon INT
chmod 755 "$home"
open_home=$(casca daemon 2>&1) && fail "the daemon started in a home open to other users"
expect "home open to others is refused" "$open_home" 'lets other users in'
chmod 700 "$home"
start_daemon
last=$(casca call event.query '{"last":true,"limit":2}')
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
