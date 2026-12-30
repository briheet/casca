# Debugging Casca

How to find out what went wrong, in the order that usually finds it fastest. The methods
behind each command and their caps are in [protocol.md](protocol.md#debug-methods-debug).

## Order of investigation

1. `casca doctor`: home, socket, database, schema, protocol and build, each with a fix.
   It works without a running daemon.
2. `casca problems [--since 10m]`: what failed, most recent first, one line per distinct
   problem with its count and the trace and event it last happened in.
3. `casca trace <id or prefix>`: the trace of a problem as a tree, with its status
   (`running`, `ok`, `failed`), duration and first error.
4. `casca show <event id>` (`event.get`) or `debug.payload`: one event and its payload.
   `show` prints at most 4096 bytes of payload with a marker; `--full` prints all of it.
   `debug.payload` takes a JSON pointer and cuts long payloads with a marker.
5. `casca search <words>`: the newest events whose kind, actor or summary has the words.
6. For plugins: `casca tree` (the merged node tree) and `casca tail --kind node.` (tree
   changes); node calls fail and trace like any routed call. See [plugins.md](plugins.md).
7. For agents and tasks: `casca tasks` (open tasks, their state, budget, usage, outlook and
   open question), then `casca trace <trace>` of the task: every step from `task.created` to
   `task.result` is in it, with who took it. `casca agents` shows which manifests loaded and
   which agents are connected; a held call shows as `approval.requested` in its trace and in
   `approval.list`.
8. The daemon's stderr (`CASCA_LOG=debug` for more), then `casca tail`.

Agents use the same views through `debug.*` calls; with `"format": "text"` they get the
lines the CLI prints.

## Worked example

A real run on 2026-12-30 in a throwaway home (`just dev-daemon`, then the CLI against it).
An agent starts a task and calls `window.list`, but no window adapter is connected:

```
$ casca emit task.start "tidy the desktop"
2 e07e05df0979
$ casca call window.list '{"_meta":{"trace_id":"e07e05df0979","parent_id":2}}'
casca: calling window.list: error -32001: no provider for capability `window` (window.list for casca#3, trace e07e05df0979)
```

The error already names the call, the caller and the trace. Then:

```
$ casca problems
last seen (UTC)      count kind                trace        event summary
2026-12-30 10:23:24     1 call.failed         e07e05df0979     4 window.list for casca#3 -> none: no provider for capability `window` (-32001)
$ casca trace e07e05
trace e07e05df0979 failed 3 events 28ms from 2026-12-30 10:23:24 first error #4
+0ms #2 casca#1 task.start tidy the desktop
  +27ms #3 casca#3 rpc.call window.list -> none +51B
    +28ms #4 core rpc.result window.list error 0ms: no provider for capability `window` +63B
```

(Recorded before the second review. Trace lines now also show each event's UTC time and the
first 6 characters of its trace id, as `casca tail` does; the header says `UTC`.)

`-> none` on the `rpc.call` says no provider was found; `casca status` lists who is connected
and what they provide. The fix is to start the adapter. The daemon was then killed with
`kill -9` and started again; the next `casca problems` showed:

```
2026-12-30 10:23:25     1 shutdown.unclean    2b562e22577a     5 previous run (started at event #1: casca 0.1.0 rev unknown (rustc 1.99.1 (58cf8f9c3 2026-10-13)) protocol 1 pid 54417) ended without core.stopped
```

## Problem kinds

| Kind | Meaning | Look at |
|---|---|---|
| `call.failed` | a routed call ended with an error | its trace; the provider's events |
| `call.timeout` | a provider did not answer within 30 s | the provider: is it stuck? |
| `call.orphaned` | a provider answered after the caller disconnected; the trace is failed | the caller |
| `call.abandoned` | a call was still open when the previous run ended without `core.stopped` | its trace |
| `peer.malformed` | a client sent a line that is not a JSON-RPC message | that client |
| `client.dropped` | the core closed a client that did not read, or sent a line over 1 MiB | that client |
| `peer.refused` | a connection was refused: other uid, 256 connections, no credentials | the summary |
| `capability.rejected` | a `hello` claimed a capability another client holds | `casca status` |
| `provider.lost` | a provider disconnected with calls pending | the provider's stderr |
| `subscriber.lag` | a subscriber fell behind the live stream (no events are lost) | that subscriber |
| `subscriber.stuck` | a subscriber's stream stayed full for 10 s (reported once per subscription) | that subscriber |
| `storage.error` | the event log could not write | stderr, `casca doctor` |
| `shutdown.unclean` | the previous run ended without `core.stopped` | crash file, stderr |
| `panic` | the previous run panicked | the archived crash file |
| `log.error` | the daemon logged an error | the `log.error` event |
| `call.denied` | an `outward` call was denied, or nobody decided within 10 min | its trace: `approval.requested`, then the `rpc.result` |
| `task.failed` | a task ended `failed`/`cannot_reach`: the agent refused, failed, or disconnected (the summary has its last progress) | the task's trace; the agent's stderr |
| `task.out_of_budget` | a task passed its deadline or tokens | the trace: the last `task.progress` |
| `task.outlook_missing` | a quarter of a task's budget passed with no outlook | the agent |
| `manifest.rejected` | a manifest file was not loaded; the summary names the file and why | `<home>/manifests/` |
| `participant.rejected` | a `hello` used a manifest's name with the wrong kind, or twice | the summary |
| `agent.failed` | the runtime reported a participant that did not start, exited unasked, or hit a limit | the runtime's events in that trace; `<home>/runtime/sandbox/<name>/nono.err` |
| `sandbox.denied` | the sandbox refused a participant an access, as nono reported after the run | the `runtime.denied` event; the participant's `policy.json` |
| `plugin.unavailable` | a plugin said its app cannot be reached | the plugin's stderr; the app |

A repeat of the same kind and subject raises the count of one entry.

## Sandbox denials

A participant the runtime starts runs in nono with only what its manifest's `permissions`
allow ([plugins.md](plugins.md), "Permissions"). When it fails in a way that looks like a
missing access:

1. `casca problems`: `sandbox.denied` names the participant and what nono reported refused;
   `agent.failed` says it exited and how.
2. `<home>/runtime/sandbox/<name>/policy.json`: the policy it ran under (also in the
   `runtime.started` event, with `launcher`: `nono` or `direct`).
3. `<home>/runtime/sandbox/<name>/nono.err`: nono's standard error for the last run; its audit
   record is under `nono/state/nono/audit/` in the same directory.
4. Refused file accesses are not reliably reported by nono 0.84: no `sandbox.denied` does not
   prove nothing was refused. Compare what the participant opens with the policy.
5. Known limits: a port in `network` is refused at manifest load (ports are not enforced);
   setuid programs such as `/bin/ps` cannot run confined (`pgrep` can); Ghostty's plugin needs
   `unconfined` and a runtime started with `--allow-unconfined`.

## Model failures

A model-backed agent (`casca-agent`) reports a failed session as `task.failed`; the summary
starts with the reason:

| Summary starts with | Meaning |
|---|---|
| `the model did not start: no credential: CLAUDE_CODE_OAUTH_TOKEN is not set` | Claude Code was given no token; casca never signs in and grants no keychain |
| `the model did not start: codex is not signed in` | no `CODEX_API_KEY` and no sign-in in the agent's own `CODEX_HOME` |
| `the model did not start: cannot run ...` | the CLI is not on the sandboxed `PATH` (`exec` in the manifest) |
| an API error name (for example `no_credential`) | what the CLI reported from the API |
| `the model session ended without finishing` | the CLI exited without a result |
| `the cap of 40 tool calls per task is reached` | the bridge stopped the model |

The usage in `task.progress` and `task.result` shows `?` for numbers the CLI did not report.
The CLI's own files are in `<home>/state/<name>/` (`claude/`, `codex/`, `tmp/`). No real model
run has been made yet, so the real CLIs' messages for these cases are not all confirmed.

## Files and logs

All in the home (`--home`, `CASCA_HOME`, default `~/.casca`):

- `casca.db`: the event log (SQLite, WAL), with the problem list, trace rollups and word index.
- `crash.txt`: written by the panic hook (message, location, backtrace) before the process
  ends. The next start records it as a `core.crashed` event with a `panic` problem and moves it
  to `crash-<unix ms>.txt`; the newest 5 archived files are kept, older ones are deleted.
  The backtrace is captured with `Backtrace::force_capture`; whether it has function names and
  lines depends on the build's debug info (open: not verified for release builds on macOS,
  where it may show addresses only).
- The daemon logs to stderr only; where that goes is up to whoever started it. Warnings and
  errors are also copied into the event log as `log.warn` and `log.error` events (at most 20
  per second each, so warnings cannot use up the errors' budget), so `casca tail --kind log.`
  shows them without stderr.

## Environment variables

| Variable | Effect |
|---|---|
| `CASCA_HOME` | the home directory, as `--home` |
| `CASCA_LOG` | stderr log filter, default `info`: a level (`debug`) or `target=level` pairs (`info,casca_core=debug`) |
| `CLAUDE_CODE_OAUTH_TOKEN`, `CODEX_API_KEY` | the credential a model-backed agent passes to its CLI; read by `casca-agent` only |
| `CASCA_CLAUDE` | the Claude Code CLI `casca-agent` runs, default `claude` on `PATH` |
| `CASCA_DEV_HOME` | home of the `just dev-daemon`, `problems`, `trace` and `doctor` recipes; default `target/dev-home` |
| `RUST_BACKTRACE` | not needed for the crash file, whose backtrace is captured regardless (see above for its limits) |

## In tests

The integration tests in `crates/core/tests/bus.rs` print the daemon's problems, the trace of
the newest one and the last 30 events when an assertion fails or a test times out.
