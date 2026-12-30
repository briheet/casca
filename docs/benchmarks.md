# Benchmarks

Date: 2026-12-30. The numbers behind the `Hot path:` modules (PERF-H1, PERF-H12), and their
history. "Measured" means measured by the agent that wrote the row, on the machine below;
"reported" means taken from an earlier handover and not re-measured unless a row says so.

## How to run

- Everything: `nix develop -c just bench`.
- The codec alone: `nix develop -c cargo bench -p casca-proto --bench codec --locked`; one
  case of it: append its name, for example `-- decode/trace`.
- The event log alone: `nix develop -c cargo bench -p casca-core --bench event_log --locked`.
- The per-event cost breakdown (a test that prints, not a check):
  `nix develop -c cargo test --release -p casca-core --lib breakdown -- --ignored --nocapture`.

## What each benchmark measures

| Benchmark | Measures | Does not measure |
|---|---|---|
| `codec` `decode/trace`, `encode/trace` | parsing and encoding every message of `crates/proto/benches/fixtures/trace.jsonl` | the socket. The fixture is composed by hand to have the message shapes of an adapter, an agent and the CLI; it is not recorded from a real session |
| `codec` `event_fanout/8` | encoding one event once and handing the line to 8 subscribers | the service path: it models what the event service does, it does not call it |
| `event_log` `emit emitters=N` | events per second with N clients on the real socket, the daemon in its own process (see "Method"), each emitting one event at a time and waiting for its id, against a file-backed database; 12,800 events per round, median of 3 rounds | events that share a trace (each emit starts a new trace, so it writes no rollup row: see the breakdown), payloads, subscribers, routed calls |
| `event_log` `no_storage emitters=1` | one client's calls that the core answers without storage: the floor under the emit numbers | anything in `log` or `store` |
| `breakdown` (test) | µs per event: a commit on the calling thread, the same with rollup rows, the hop to the storage thread plus commit, and the hop alone | the socket, JSON and the runtime's task wake-ups (the difference to `no_storage` is all of these together; it does not separate them) |

## Method

- **Reference, from 2026-12-30 (second review):** the bench binary starts itself again as the
  daemon process (`--daemon <home>`); the clients run in the parent process on their own
  runtime. This matches deployment, where the daemon and its clients are separate processes.
- **Before (all earlier rows):** the daemon and the clients ran as tasks on one tokio runtime
  in one process. Round trips then needed no cross-process wake-up, which inflated
  `no_storage` (about 173,000 in-process against about 81,000 across processes) and the
  1-emitter rate. Rows made this way are marked "old method"; they are not comparable with
  the reference.

## Measurement conditions

- Machine: Mac17,6, Apple M5 Max, 18 cores. macOS 27.2.1.
- Toolchain: rustc 1.99.1 (58cf8f9c3 2026-10-13) from the Nix flake.
- Profile: `bench`, which inherits `release`: thin LTO, `codegen-units = 1`, `panic = "abort"`,
  overflow checks on.
- SQLite 3.54.1 (bundled by libsqlite3-sys 0.39.1), `journal_mode = WAL`,
  `synchronous = NORMAL`.
- Other programs were running; nothing was pinned. Run-to-run spread of the event-log medians
  was about ±5% (1 emitter) and ±10% (64 emitters).

Numbers from different machines are not comparable. Compare only rows measured on the same
machine in the same session.

## History: codec

Newest first. Times per iteration.

| Date | Change | decode/trace | encode/trace | event_fanout/8 | Source |
|---|---|---|---|---|---|
| 2026-12-30 | pass 5 (codec unchanged) | 11.93 µs | 3.41 µs | 0.30 µs | measured |
| before 2026-12-30 | pass 2, after | 11.87 µs | 3.36 µs | 0.31 µs | reported |
| before 2026-12-30 | pass 2, before | 11.56 µs | 13.05 µs | 6.57 µs | reported |

## History: event log

Newest first. Events per second, median of 3 rounds.

| Date | Change | 1 emitter | 8 emitters | 64 emitters | no_storage | Source |
|---|---|---|---|---|---|---|
| 2026-12-30 | Agent exchange (manifests, tasks, approvals, visibility; `event.emit` reads the caller's standing and refuses core kinds). Before: 25,544 / 101,391 / 193,548 / 81,666 | 26,094, rerun 25,022 | 73,759, rerun 94,357 | 187,096, rerun 196,251 | 86,574, rerun 82,760 | measured, reference method; two other agents were compiling on the machine (load average about 4), so the first 8-emitter figure (−27%) is not attributed to the change: the rerun is −7%, near the stated spread |
| 2026-12-30 | plugins step 1, after: node registry and node routing (forwarded calls only; not on the emit path) (one run) | 25,572 | 102,061 | 197,723 | 80,043 | measured |
| 2026-12-30 | plugins step 1, before (one run) | 26,378 | 101,938 | 194,055 | 84,022 | measured |
| 2026-12-30 | second review, after: actor name cached in the registry, no broadcast clone when nobody subscribes (one run) | 24,610 | 97,997 | 180,371 | 83,011 | measured |
| 2026-12-30 | second review, before those changes, reference method (one run) | 25,808 | 102,052 | 194,897 | 80,642 | measured |
| 2026-12-30 | second review, before those changes, old method (one run) | 30,675 | 101,793 | 178,433 | 173,047 | measured, old method |
| 2026-12-30 | pass 5, after debug bookkeeping (final: no rollup row for one-event traces, word index in batches of 4096) | 30,786 | 101,978 | 176,303 | 174,492 | measured |
| 2026-12-30 | pass 5, debug bookkeeping, first version (a rollup row per event, word index in batches of 256); not kept | 25,367 | 64,400 | 100,993 | 172,373 | measured |
| 2026-12-30 | pass 5, after the write-speed recovery (storage thread spins 50 µs before parking; `events` without AUTOINCREMENT) | 31,479 | 105,278 | 185,180 | 181,764 | measured |
| 2026-12-30 | pass 5, baseline before any change, re-measured | 25,756 | 97,227 | 179,909 | 175,834 | measured |
| before 2026-12-30 | after the storage pass | 23,997 | 94,525 | 175,159 | | reported |
| before 2026-12-30 | before the storage pass | 47,358 | 54,784 | 56,040 | | reported |

The re-measured baseline is 7% above the reported 1-emitter figure and 3% above the 8- and
64-emitter figures; the reported rows may come from another machine.

## Per-event breakdown, 1 emitter

Measured 2026-12-30 with the `breakdown` test, µs per event.

| Cost | Baseline | After recovery | After debug bookkeeping |
|---|---|---|---|
| Commit on the calling thread (one event, new trace) | 19.20 | 16.13 | 16.48 |
| Same, all events in one trace (rollup row updated) | | | 16.78 |
| Same, each event in a given random trace (rollup row inserted) | | | 21.82 |
| `EventLog::append`: hop to the storage thread and commit | 25.16 | 18.50 | 18.96-20.93 |
| Storage-thread round trip without SQL | 3.25 | 2.29 | 2.12-2.22 |
| Socket, JSON, client and task wake-ups (`no_storage`, old method; not separated) | 5.7 | 5.5 | 5.7 |
| Whole emit (1 / 1-emitter rate) | 38.8 | 31.8 | 32.5 |

What the commit costs, from raw SQLite runs of one-event transactions (µs): 5.5 with no
secondary index, about 4-5 more per secondary B-tree (`events_kind`, `events_trace`), about
5 more with AUTOINCREMENT (its `sqlite_sequence` page). The remainder of a whole emit, about
6-8 µs, is the event service's own work and the wake-ups of the tasks involved; it was not
broken down further.

## Targets

- 1 emitter: at least 47,000 events/s. **Not met**: 24,610 with the reference method (30,786
  with the old one). The two small changes of the second review made no difference that one
  run per side can show (−5% at 1 emitter, within the spread above). With the reference
  method a call that touches no storage already costs about 12 µs (1 / 83,011), so 47,000
  (21.3 µs per emit) leaves about 9 µs for the hop and the commit, against about 19 µs
  measured. Not done: parsing params once (needs a raw-JSON params type through the
  router); fewer wake-ups per call. The rest of this paragraph is from the old method. Reaching it needs a whole emit of at most
  21.3 µs; with everything else unchanged, a commit of about 6 µs. The costs that remain are the base commit (~5.5 µs), two secondary
  indexes (~9 µs, both used by queries), the hop to the storage thread (~2 µs), the socket
  and JSON with the runtime's wake-ups (~5.7 µs, old method) and the unexplained remainder (~6-8 µs). Dropping `events_kind` measured 35,066 / 119,372 / 202,846; it is
  an owner decision, because kind-prefix queries would then scan. Running SQLite on a runtime
  thread or relaxing `synchronous` is excluded.
- 8 and 64 emitters: not more than a few percent below the post-storage figures (94,525 and
  175,159). Met: 101,978 and 176,303.

## How to add an entry

Every change to a module marked `Hot path:` adds a row to the history of its benchmark, with
numbers from before and after the change measured on the same machine in the same session
(PERF-H12), with the reference method. Add the row at the top; give the date, the change, the numbers, and the source
(measured or reported). If the machine or toolchain differs from the conditions above,
update that section and say so in the row. Do not edit old rows.
