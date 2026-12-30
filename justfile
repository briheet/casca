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

# Check the dev daemon's home, socket and database
doctor: _shell
    cargo run --locked --quiet --bin casca -- --home "${CASCA_DEV_HOME:-target/dev-home}" doctor

# Live test of the real binary in a throwaway home directory (never ~/.casca)
smoke: _shell
    cargo build --locked --bin casca
    scripts/smoke.sh target/debug/casca
