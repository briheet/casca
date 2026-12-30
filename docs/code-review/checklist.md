# Review checklist

Walk through it top to bottom. Each line is a yes/no question, and a "no" is a finding under the listed rule ids. Severity and report format are in [README.md](README.md). Skip a section that the diff does not touch, and say so in the review.

Rule files: [rust-guidelines.md](rust-guidelines.md) · [architecture.md](architecture.md) · [performance.md](performance.md) · [lints.md](lints.md)

## 0. Before reading the code

- [ ] Required commands were run and pass: fmt, clippy, test, doc, deny. *(DOC-1, DOC-2, DEP-3, README)*
- [ ] The PR description matches the diff. Every claim is checked. *(AI-1)*
- [ ] No deleted or weakened tests, new `#[ignore]`, new `#[allow]`/`#[expect]`, or edits outside the task without a reason. *(AI-4, DOC-6)*
- [ ] If the change touches unsafe, permissions, peer checks or credentials, the human reviewer is asked. *(AI-2)*

## 1. Structure

- [ ] Crate dependencies follow `proto <- client <- cli`, `proto <- core <- cli`. Core uses client only in dev-dependencies. *(ARCH-1)*
- [ ] `casca-proto` has no I/O, `tokio` or `async`. Wire types are per namespace, and framing is in its own module. *(ARCH-2, ARCH-3)*
- [ ] Each new or changed module has a `//!` stating what it owns and what it must not know. Its `use` lines respect that. *(ARCH-6, ARCH-7)*
- [ ] Files over about 250 lines hold one concern. No `utils`, `common` or `types` modules. `foo.rs`, not `foo/mod.rs`. *(ARCH-8, ARCH-6, ARCH-9)*
- [ ] `main.rs` only parses and dispatches. Args, commands and rendering are separate. *(ARCH-10)*
- [ ] Behaviour is a method on the type it belongs to. Each free function, including an associated fn without `self`, states why it has no owner. Conversions and formatting use standard traits. *(ARCH-16)*
- [ ] New `pub` items are listed in the PR and needed by another crate. *(ARCH-11, API-5, MIN-3)*
- [ ] Connection code is generic over `AsyncRead + AsyncWrite`. Decisions are plain functions. Locks stay inside their struct. *(ARCH-12, ARCH-13, ARCH-14)*
- [ ] Each new trait is a listed seam or names its second implementation, its test, or (private) the contract its implementors share. Concrete, then generic, then `dyn`. *(ABS-1, ABS-2, ABS-4)*
- [ ] Each new abstraction passes ABS-7 to ABS-10: it removes duplication or isolates a decision, has a second use, hides what it wraps, and leaves call sites simpler.
- [ ] No forwarding-only wrappers, speculative options, dead code, duplicated logic, or dependency for a small `std` task. *(MIN-1 to MIN-5, ABS-6)*

## 2. Types and errors

- [ ] Types with invariants have private fields and checking constructors. Ids are newtypes. Modes are enums. *(API-1, API-2, API-3)*
- [ ] Wire-type changes are backward compatible or bump `PROTOCOL_VERSION`, and update `docs/protocol.md` and a round-trip test. *(API-6)*
- [ ] Library errors are typed. Messages are lowercase, with `source()` kept. I/O errors carry context. `{:#}` is used when logging anyhow errors. *(ERR-1 to ERR-4)*
- [ ] Every dropped `Result` has a comment or a log line. *(ERR-5)*
- [ ] No panic on input, I/O or peer behaviour. No `unwrap()` outside tests. `expect` states the invariant. *(ERR-6, ERR-7)*
- [ ] A task panic stops the daemon: `panic = "abort"`, or the handle is checked. *(ERR-8)*
- [ ] Arithmetic and casts on sizes or input are checked, and `try_from` is used for narrowing. *(ERR-9)*

## 3. Async and concurrency

- [ ] No blocking call on a runtime thread, including `rusqlite`, `std::fs` and `thread::sleep`. *(ASYNC-1, DB-1)*
- [ ] No guard or borrow is held across `.await`. Lock order is documented where two locks meet. *(ASYNC-2, ASYNC-3, ASYNC-4)*
- [ ] Every channel is bounded with a named capacity. No await on another client's queue from a read loop. *(ASYNC-5, ASYNC-6)*
- [ ] `select!` branches in loops are cancel-safe. *(ASYNC-7)*
- [ ] Every spawned task has an owner. Shutdown cancels and waits with a timeout. *(ASYNC-8, ASYNC-9)*
- [ ] Every wait on a peer has a deadline, and pending entries are cleaned up. *(ASYNC-10)*

## 4. Security and untrusted input

- [ ] Every read from a peer has a size cap. Every peer-driven collection has a cap, and peer limits are clamped. *(SEC-1, SEC-2)*
- [ ] Input is decoded into typed structs and validated at the boundary. *(SEC-3)*
- [ ] Home directory, socket and DB file modes are checked, and the peer uid is checked. *(SEC-4)*
- [ ] SQL uses bound parameters only. *(SEC-5)*
- [ ] No secrets in logs, the event log, errors, fixtures or source. Secret types redact and zeroize. *(SEC-6, API-4, LOG-3)*
- [ ] Internal error details are not sent to peers. Terminal output is escaped. *(SEC-7, SEC-8)*
- [ ] Subprocesses use argument vectors and are awaited. Senders are checked before their message is acted on. *(SEC-9, SEC-10)*

## 5. Unsafe and FFI (only in the platform crate)

- [ ] `unsafe` appears only where UNSAFE-1 allows it. *(UNSAFE-1)*
- [ ] Every block has `// SAFETY:`, and every unsafe fn has `# Safety`. The module's other SAFETY comments were re-read. *(UNSAFE-2, UNSAFE-3)*
- [ ] Safe wrappers are sound for all inputs. No unjustified `Send`/`Sync` impls, and main-thread objects are `!Send`. *(UNSAFE-4, UNSAFE-5)*
- [ ] Foreign values are checked, ownership is documented, resources are wrapped in a `Drop` type, no unwinding crosses FFI, and callbacks are unregistered. *(UNSAFE-6 to UNSAFE-9)*
- [ ] Miri or ASan was run. No `forget`/`leak`. No `set_var` after start. *(UNSAFE-10 to UNSAFE-12)*

## 6. Persistence

- [ ] Related writes share one transaction. `IMMEDIATE` is used where several connections write. Pragmas are set explicitly. *(DB-2, DB-3)*
- [ ] Schema changes are migrations with an upgrade test. There is no `UPDATE`/`DELETE` on the event log. *(DB-4, DB-5)*
- [ ] Frequent queries have a plan test: an index search and no `USE TEMP B-TREE`. *(DB-7)*
- [ ] No long-open statements or read transactions. Statements are cached, and batched writes share a transaction. *(DB-6, PERF-10)*

## 7. Dependencies

- [ ] The lockfile is committed and builds use `--locked`. *(DEP-1)*
- [ ] Each new crate is justified, exists under that exact name, and its lockfile growth is stated. *(DEP-2, MIN-4)*
- [ ] Workspace-inherited, no wildcards, unused features off. Build-script, proc-macro and parser crates were read. *(DEP-4, DEP-5)*

## 8. Tests

- [ ] There is a test that fails without the change. Tests check behaviour, not restated constants. *(TEST-1, TEST-2)*
- [ ] Public API is tested in `tests/` with a real socket and DB in a temp dir. *(TEST-3)*
- [ ] Every peer wait in tests has a timeout, with no sleeps used for sync. Races are tested with `multi_thread`. *(TEST-4, TEST-5)*
- [ ] Parser changes are fuzzed. Invariants have proptests. Error paths are tested. *(TEST-6, TEST-7, TEST-8)*

## 9. Logging and docs

- [ ] Logging uses `tracing` with structured fields. No `println!`/`eprintln!` outside CLI rendering. *(LOG-1, LOG-2)*
- [ ] Public items are documented, with `# Errors`, `# Panics` and `# Safety` sections. Comments say why, not what changed. *(DOC-3, DOC-4)*
- [ ] Named constants carry their reason. *(API-7)*
- [ ] Each new failure path leaves a problem entry or an error event with what, for whom and which trace. *(LOG-4)*
- [ ] Each new feature says how it is debugged. *(LOG-5)*
- [ ] Each result offered to agents has named caps on counts and bytes, listed in docs/protocol.md and tested. *(LOG-6)*
- [ ] No outgoing line can exceed the clients' read cap; peer-supplied names are `Name`s. *(LOG-8)*
- [ ] Integration tests dump problems and the relevant trace on failure or timeout. *(LOG-7)*

## 10. Performance

- [ ] No needless clones or allocations. Sizes are known up front where possible, and buffers are reused. *(PERF-2, PERF-3)*
- [ ] JSON is parsed and serialized once. Pass-through payloads stay raw. *(PERF-4)*
- [ ] Writes are buffered and batched. There is no task or channel per item. *(PERF-5, PERF-9)*
- [ ] No `dyn` without a runtime choice, and no `#[inline]` without a benchmark. *(PERF-6, PERF-8)*
- [ ] Every optimisation and profile change shows numbers. *(PERF-1, PERF-11)*
- [ ] **Hot-path modules only:** there is a benchmark with a real fixture, run with the client in another process, and before/after numbers. *(PERF-H1)*
- [ ] **Hot-path modules only:** docs/benchmarks.md has a new before/after row from the same machine and session. *(PERF-H12)*
- [ ] **Hot-path modules only:** no steady-state allocation. The audio callback is real-time safe. *(PERF-H2, PERF-H3)*
- [ ] **Hot-path modules only:** layout suits the cache, no `target-cpu=native` in shipped builds, and SIMD has a scalar fallback and a comparison test. *(PERF-H4 to PERF-H7)*
- [ ] **Hot-path modules only:** GPU offload is justified end to end. *(PERF-H8)*
- [ ] **Hot-path modules only:** codec, event-log batching and future size follow their rules. *(PERF-H9 to PERF-H11)*

## End of review

- [ ] Commands and results are listed, along with the count of findings per severity and a one-line verdict on the description. *(README)*
