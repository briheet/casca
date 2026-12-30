# Every command used to build, check and run Casca. The tools come from the
# Nix flake only: run `nix develop -c just <recipe>`, or let direnv load the
# shell (`direnv allow`, once) and run `just <recipe>`.

# List the recipes
default: _shell
    @just --list

# Refuse to run with tools from outside the flake's dev shell.
_shell:
    @test -n "${CASCA_DEV_SHELL:-}" || { echo "not in the dev shell: run 'nix develop -c just <recipe>' or 'direnv allow'" >&2; exit 1; }

# Build every crate and target
build: _shell
    cargo build --workspace --all-targets --locked

# Run all tests
test: _shell
    cargo test --workspace --locked

# Format the code
fmt: _shell
    cargo fmt --all

# Check that the code is formatted (DOC-1)
fmt-check: _shell
    cargo fmt --all --check

# Run the lints of docs/code-review/lints.md; warnings fail (DOC-2)
clippy: _shell
    cargo clippy --workspace --all-targets --locked -- -D warnings

# Build the API docs; broken doc links fail (DOC-3)
doc: _shell
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked

# Check dependencies: advisories, bans, licenses, sources (DEP-3; needs network)
deny: _shell
    cargo deny check

# Print the code a reviewer reads by hand: `unsafe` and risky patterns
scan: _shell
    scripts/scan.sh

# Run the benchmarks: the codec, and event-log writes per second (PERF-H1)
bench: _shell
    cargo bench -p casca-proto --bench codec --locked
    cargo bench -p casca-core --bench event_log --locked

# Everything a reviewer runs on every change (docs/code-review/README.md)
check: fmt-check clippy test doc deny scan

# Run the daemon in the foreground; arguments are passed on, e.g. `just daemon --home /tmp/x`
daemon *args: _shell
    cargo run --locked --quiet --bin casca -- daemon {{args}}

# Follow the event log of a running daemon; arguments are passed on
tail *args: _shell
    cargo run --locked --quiet --bin casca -- tail {{args}}

# A daemon to try things by hand, with debug logging, in a throwaway home:
# $CASCA_DEV_HOME, default target/dev-home (never ~/.casca)
dev-daemon: _shell
    CASCA_LOG=debug cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" daemon

# What went wrong in the dev daemon; arguments are passed on, e.g. `just problems --since 10m`
problems *args: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" problems {{args}}

# One trace of the dev daemon as a tree
trace id: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" trace {{id}}

# The node tree of the dev daemon's plugins; arguments are passed on, e.g. `just tree demo/w1`
tree *args: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" tree {{args}}

# Run the in-memory demo plugin against the dev daemon (docs/plugins.md)
demo-plugin: _shell
    cargo run --locked --quiet -p casca-plugin --example demo -- "${CASCA_DEV_HOME:-target/dev-home}/casca.sock"

# Run the scripted example agent against the dev daemon; it needs a
# manifest `agent.example` in $CASCA_DEV_HOME/manifests (see `dev-agent-manifest`)
example-agent: _shell
    cargo run --locked --quiet -p casca-plugin --example agent -- "${CASCA_DEV_HOME:-target/dev-home}/casca.sock"

# Write the dev daemon's manifest for the example agent (owns `demo`); restart the daemon or `casca call manifest.reload` after
dev-agent-manifest: _shell
    mkdir -p "${CASCA_DEV_HOME:-target/dev-home}/manifests"
    echo '{"name": "agent.example", "kind": "agent", "role": "scripted example agent", "owns": ["demo"]}' > "${CASCA_DEV_HOME:-target/dev-home}/manifests/agent.example.json"

# The dev daemon's agents
agents: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" agents

# The dev daemon's tasks; arguments are passed on, e.g. `just tasks --all`
tasks *args: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" tasks {{args}}

# Ask an agent of the dev daemon and follow the task, e.g. `just ask agent.example question`
ask *args: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" ask {{args}}

# Answer a task's open question, e.g. `just answer 3 yes`
answer task *words: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" answer {{task}} {{words}}

# Cancel a task of the dev daemon
cancel task: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" cancel {{task}}

# Calls the dev daemon holds for approval
approvals: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" approvals

# Let a held call go on
approve-call id: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" approve {{id}}

# Fail a held call (`deny` is the dependency check)
deny-call id: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" deny {{id}}

# Check the dev daemon's home, socket and database
doctor: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" doctor

# Live test of the real binary in a throwaway home directory (never ~/.casca);
# an argument names the home to use, e.g. `just smoke /tmp/x/home`
smoke *home: _shell
    cargo build --locked --bin casca --example demo --example agent
    scripts/smoke.sh target/debug/casca target/debug/examples/demo target/debug/examples/agent {{home}}
