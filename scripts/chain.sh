#!/usr/bin/env bash
# The real chain, end to end, on real programs, touching nothing of the person's:
# a private tmux server (its own -L name, -f /dev/null) with one client on a fresh pty and one
# pane running the flake's `nu` with a throwaway config that loads plugins/shell/hooks/casca.nu;
# the tmux and shell plugins against a throwaway casca home; the demo plugin as the terminal
# (it mounts the tmux client's tty; no real Ghostty window is opened); the scripted example
# agent connected as `agent.tmux`, so the tmux plugin's own manifests decide who owns `tmux`.
#
# Usage: chain.sh <casca> <casca-tmux> <casca-shell> <demo> <agent> [dir]. Everything lives in
# [dir] (default: a new short dir in /tmp) and is killed on exit, also on failure.
set -euo pipefail

bin=$1
tmux_plugin=$2
shell_plugin=$3
demo=$4
agent=$5
root=${6:-$(mktemp -d /tmp/casca-chain.XXXXXX)}
repo=$(cd "$(dirname "$0")/.." && pwd)
home=$root/h
server=casca-chain-$$
unset CASCA_HOME TMUX TMUX_PANE
rm -rf "$root"
mkdir -p "$root/nu" "$root/nuhome"
pids=()

casca() { "$bin" --home "$home" "$@"; }
fail() {
    echo "FAIL: $*" >&2
    echo "--- casca tree:" >&2
    casca tree >&2 2>&1 || true
    exit 1
}
expect() { # expect <description> <text> <pattern>
    grep -Eq -- "$3" <<<"$2" || fail "$1: expected /$3/ in: $2"
    echo "ok: $1"
}
until_ok() { # until_ok <description> <command...>: retry for up to 20 s
    local what=$1
    shift
    for _ in $(seq 400); do
        "$@" >/dev/null 2>&1 && return
        sleep 0.05
    done
    fail "timed out: $what"
}
cleanup() {
    for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
    tmux -L "$server" kill-server 2>/dev/null || true
    # tmux leaves the socket file of a killed server; this one is ours alone.
    rm -f "${TMUX_TMPDIR:-/tmp}/tmux-$(id -u)/$server"
    for pid in "${pids[@]}"; do wait "$pid" 2>/dev/null || true; done
}
trap cleanup EXIT

# The casca home, with the plugins' own manifests.
mkdir -p "$home/manifests"
cp "$repo"/plugins/tmux/manifests/*.json "$repo"/plugins/shell/manifests/*.json "$home/manifests/"
chmod 700 "$home"
"$bin" --home "$home" daemon 2>>"$root/daemon.log" &
pids+=($!)
until_ok "the daemon answers" casca status

"$shell_plugin" --home "$home" 2>>"$root/shell.log" &
pids+=($!)
until_ok "the shell plugin's spool" test -d "$home/shell"

# The private tmux server, its pane running nu with the hook.
cat >"$root/nu/config.nu" <<EOF
\$env.config.show_banner = false
use '$repo/plugins/shell/hooks/casca.nu'
EOF
: >"$root/nu/env.nu"
nu_cmd="env HOME='$root/nuhome' XDG_CONFIG_HOME='$root/nuhome/config' CASCA_HOME='$home' $(command -v nu) --no-history --config '$root/nu/config.nu' --env-config '$root/nu/env.nu'"
tmux -L "$server" -f /dev/null new-session -d -s chain -x 120 -y 30 -c "$root/nuhome" "$nu_cmd"
# One client on a pty of its own. `script` needs its input to be a pipe (not a fifo or a
# socket); a `sleep` holds the pipe open and writes nothing.
exec 3< <(exec sleep 100000)
pids+=($!)
TERM=xterm-256color script -q /dev/null tmux -N -L "$server" attach -t chain <&3 >"$root/client.out" 2>&1 &
pids+=($!)
exec 3<&-
until_ok "a tmux client" sh -c "tmux -L '$server' list-clients -F '#{client_tty}' | grep -q ."
client_tty=$(tmux -L "$server" list-clients -F '#{client_tty}' | head -1)
pane_tty=$(tmux -L "$server" list-panes -t chain -F '#{pane_tty}' | head -1)
echo "ok: private tmux server $server, client $client_tty, pane $pane_tty"

"$tmux_plugin" --home "$home" -L "$server" 2>>"$root/tmux.log" &
pids+=($!)
"$demo" "$home/casca.sock" "tty:$client_tty" 2>>"$root/demo.log" &
pids+=($!)
"$agent" "$home/casca.sock" agent.tmux 2>>"$root/agent.log" &
pids+=($!)

# Wait for the whole chain: a shell session under the pane, the pane under the terminal.
# The shell may publish before tmux: until the pane exists its session is a root, so wait
# for it to be nested, not only present.
until_ok "the shell session nested in the tree" sh -c "'$bin' --home '$home' tree | grep -q '^  *shell/session-'"
until_ok "the example agent" sh -c "'$bin' --home '$home' tree | grep -q '^agent.tmux/self'"
tree=$(casca tree)
echo "--- casca tree"
echo "$tree"
echo "---"
# Each line's depth (two spaces per level) and kind, in tree order.
chain=$(awk '/^ *demo\/|^ *tmux\/|^ *shell\// { match($0, /^ */); split(substr($0, RLENGTH + 1), f, " "); print RLENGTH / 2, f[2] }' <<<"$tree" | tr '\n' ' ')
expect "terminal > tmux client > session > window > pane > shell, as one tree" "$chain" \
    '^0 window 1 terminal 2 client 3 session 4 window 5 pane 6 shell $'
expect "the terminal mounts the tmux client's tty" "$tree" "^  demo/t1 terminal .* mount tty:$client_tty\$"
expect "the pane mounts its own tty" "$tree" "^          tmux/[^ ]+ pane .* mount tty:$pane_tty\$"
pane=$(awk '$2 == "pane" { print $1; exit }' <<<"$tree")
session=$(awk '$2 == "shell" { print $1; exit }' <<<"$tree")

# A command typed into the pane through the tmux plugin is seen by the shell plugin.
casca call terminal.send_text "{\"node\":\"$pane\",\"text\":\"^false\"}" >/dev/null
casca call terminal.send_keys "{\"node\":\"$pane\",\"keys\":[\"enter\"]}" >/dev/null
until_ok "the command in the shell's history" sh -c "'$bin' --home '$home' call terminal.commands '{\"node\":\"$session\"}' | grep -q '\"exit_code\": 1'"
listed=$(casca call terminal.commands "{\"node\":\"$session\"}")
echo "$listed"
expect "terminal.commands on the shell node has the command" "$listed" '"command": "\^false"'
expect "with its exit code" "$listed" '"exit_code": 1'

# A request in words about the pane goes to the agent the manifests make owner of `tmux`.
asked=$(casca ask "$pane" what runs here)
echo "$asked"
expect "agent.ask about the pane goes to the tmux plugin's owner" "$asked" '^task/[0-9]+ agent\.tmux pending'
expect "and is answered" "$asked" '^done: echo: what runs here$'

echo "chain test passed (dir: $root)"
