# Rust rules for Casca

Date: 2026-12-30. How to use these rules in a review: [README.md](README.md).

## Format

Each rule has:

- **Id**, then a label and a default severity.
  - `[S]`: the rule comes directly from the cited source.
  - `[S+J]`: the source states the principle, and this project chose the concrete form.
  - `[J]`: this project's own judgement. The cited source gives background only.
- One imperative sentence.
- *Why*: one or two lines.
- *Source*: a link. The URLs are listed at the end of the file.

The default severity is a starting point. A reviewer may raise or lower it for a given finding and must say why ([README.md](README.md#severity)).

Topics: [API and types](#api-and-types) · [Errors and panics](#errors-and-panics) · [Async and concurrency](#async-and-concurrency) · [Unsafe and FFI](#unsafe-and-ffi) · [Security and untrusted input](#security-and-untrusted-input) · [Persistence](#persistence) · [Dependencies](#dependencies) · [Testing](#testing) · [Logging and observability](#logging-and-observability) · [Style and docs](#style-and-docs) · [AI-written changes](#ai-written-changes) · [Disagreements between sources](#disagreements-between-sources)

Structure, abstraction and minimal-code rules (`ARCH-*`, `ABS-*`, `MIN-*`) are in [architecture.md](architecture.md). Performance rules (`PERF-*`) are in [performance.md](performance.md).

---

## API and types

**API-1** `[S]` should-fix
A type with an invariant keeps its fields private and offers a constructor that checks the invariant. If the check can fail, the constructor returns `Result`.
*Why:* with public fields, any code can build an invalid value, and every user then has to check it again.
*Source:* [api-future-proofing] (C-STRUCT-PRIVATE), [ms-resilience] (M-STRONG-TYPES-GUARD), [book-ch9]

**API-2** `[S+J]` should-fix
Give ids that could be mixed up their own newtypes, not bare `u64`, `i64` or `String`. Examples: client id, event id, forwarded request id, trace id.
*Why:* `route(caller, provider)` with two `u64` arguments compiles even when the arguments are swapped.
*Source:* [api-type-safety] (C-NEWTYPE)

**API-3** `[S]` should-fix
Express a mode as an enum, not as a `bool` or `Option` argument.
*Why:* `query(&f, None, 10, true)` cannot be read at the call site, and it can be misread.
```rust
// bad
store.query(&filter, after, limit, true)
// good
store.query(&filter, after, limit, Order::Newest)
```
*Source:* [api-type-safety] (C-CUSTOM-TYPE)

**API-4** `[S+J]` must-fix for secret-bearing types, otherwise should-fix
Every public type implements `Debug`. A type that holds a credential or token implements `Debug` by hand and prints a placeholder in place of the secret.
*Why:* a derived `Debug` puts the secret into every log line, panic message and `{:?}` that touches the type.
*Source:* [api-debuggability] (C-DEBUG), [ms-universal] (M-PUBLIC-DEBUG, M-LOG-STRUCTURED redaction)

**API-5** `[S]` should-fix
Each public item is reachable through exactly one path. There are no glob re-exports and no second `pub use` of the same item.
*Why:* with two paths for one item, agents and humans import it inconsistently and search for it in the wrong place.
*Source:* [ms-ai] (M-SINGLE-ITEM-PATH), [ms-resilience] (M-NO-GLOB-REEXPORTS)

**API-6** `[J]` must-fix
A change to the serialized shape of a `casca-proto` type does one of two things. Either it is backward compatible (a new field is `Option` or has `#[serde(default)]`; no field is renamed or removed), or it bumps `PROTOCOL_VERSION`. In both cases it updates `docs/protocol.md` and a round-trip test in the same change.
*Why:* adapters and agents built against an older protocol break silently on a renamed field.
*Source:* project decision; serde behaviour [serde-attrs]

**API-7** `[S]` should-fix
A literal number or string with meaning is a named `const`. A comment next to it says why it has that value and what depends on it.
*Why:* `256` or `500` in a queue or page size cannot be reviewed or tuned unless the reason is written down.
*Source:* [ms-universal] (M-DOCUMENTED-MAGIC)

## Errors and panics

**ERR-1** `[S+J]` should-fix
`casca-proto` and `casca-client` return their own error types, which implement `std::error::Error + Send + Sync + 'static`. `casca-core` may use `anyhow` internally. Any error that a caller branches on, or that maps to an RPC error code, is a typed error. The `casca` CLI binary uses `anyhow`.
*Why:* the people who handle library errors need to match on them. In a binary, errors only need to be reported.
*Source:* [thiserror] ("anyhow ... a convenient single error type to use in application code"), [ms-apps] (M-APP-ERROR), [api-interop] (C-GOOD-ERR)

**ERR-2** `[S]` should-fix
An error type is never `()`. Its `Display` text is lowercase and has no trailing punctuation. A wrapped cause is returned from `source()`, not copied into the message as a string.
*Why:* when the cause is turned into a string, the error chain is lost and tools cannot walk it.
*Source:* [api-interop] (C-GOOD-ERR)

**ERR-3** `[S+J]` should-fix
An I/O or SQLite error that is propagated out of a function gets context naming the operation and the path or id involved, using `.context()`, `.with_context()` or an error variant with fields.
*Why:* a bare "No such file or directory" from a daemon log cannot be traced to a cause.
*Source:* [anyhow]

**ERR-4** `[S]` should-fix
Log or print an `anyhow::Error` with `{:#}` (one line) or `{:?}` (with causes), not `{}`.
*Why:* `{}` prints only the outermost context and drops every cause.
*Source:* [anyhow-error] (Display representations)

**ERR-5** `[S+J]` should-fix
Every `let _ = <Result>`, `.ok()` on a `Result`, or `if let Ok(..)` that drops the error does one of two things. Either a comment on that line says why the failure is harmless, or the error is logged once with context.
*Why:* errors that disappear silently are the most common cause of "it just stopped working" in a long-running daemon.
```rust
// ok: the receiver is gone only when the connection closed; nothing to do
let _ = out.send(line).await;
```
*Source:* [ms-universal] (lint list: `unused_result_ok`, `map_err_ignore`); comment form is project judgement

**ERR-6** `[S]` must-fix
Panic only on a broken internal invariant, meaning a bug. Never panic on anything caused by input, peers, I/O, the filesystem, the database or the environment, and never panic inside `Drop`.
*Why:* malformed input from a peer must not stop a daemon that other processes depend on.
*Source:* [book-ch9], [ms-correctness] (M-PANIC-IS-STOP, M-PANIC-ON-BUG), [anssi] (LANG-LIMIT-PANIC, LANG-DROP-NO-PANIC)

**ERR-7** `[S+J]` must-fix outside tests
Non-test code does not call `unwrap()`. `expect("...")` is allowed only for an invariant, and its message states that invariant. Tests may use `unwrap()`.
*Why:* the `expect` message records why the author believed the call cannot fail, so a reviewer can check that belief.
```rust
// bad
self.state.lock().unwrap()
// good
self.state.lock().expect("state mutex poisoned: a task panicked while holding it")
```
*Source:* [ms-correctness] (M-PANIC-MESSAGE), [book-ch9]. Disagreement: [burntsushi-unwrap]; see [Disagreements](#disagreements-between-sources).

**ERR-8** `[S+J]` must-fix
A panic in any daemon task stops the daemon. The proposed setting is `panic = "abort"` in the dev and release profiles (see [lints.md](lints.md#profile-settings)). Until that setting is in place, a `JoinHandle` or `JoinSet` result for which `is_panic()` is true triggers shutdown, and a task that may panic is never detached.
*Why:* Tokio catches panics in spawned tasks. The rest of the daemon then keeps running with shared state that the panicking task left half-updated.
*Source:* [tokio-joinhandle], [ms-correctness] (M-PANIC-IS-STOP, M-PANIC-CONTINUATION), [cargo-profiles]

**ERR-9** `[S]` must-fix for values from input, otherwise should-fix
Arithmetic on sizes, counts, offsets or values derived from input uses `checked_*`, `saturating_*` or `wrapping_*`, chosen on purpose. A narrowing or sign-changing conversion uses `try_from`, not `as`.
*Why:* overflow checks are off in release builds, so `as` and `+` silently produce wrong numbers there.
*Source:* [anssi] (LANG-ARITH), [cargo-profiles] (overflow-checks default false in release)

## Async and concurrency

**ASYNC-1** `[S]` must-fix
Code on a Tokio worker thread makes no blocking call: no `std::fs`, no `std::thread::sleep`, no blocking `rusqlite` call (see DB-1), no `std::sync::mpsc::recv`, no blocking subprocess wait, and no stretch of CPU work over about 100 µs between `.await` points. Bounded blocking work goes in `spawn_blocking`. Long-lived or unbounded blocking work gets a dedicated `std::thread`. Exception: one-time startup and shutdown code that runs before the accept loop starts or after it ends, marked with a comment.
*Why:* one blocked worker thread stalls every task scheduled on it. Tasks spawned with `spawn_blocking` cannot be aborted, and they delay runtime shutdown.
*Source:* [ryhl-blocking], [tokio-spawn-blocking], [tokio-task]

**ASYNC-2** `[S]` must-fix
Do not hold a `std::sync::MutexGuard`, `RwLock` guard or `RefCell` borrow across `.await`. Lock only inside non-async functions, or inside a block that ends before the next `.await`.
*Why:* a guard held across an await can deadlock against another task on the same thread. Some mutex crates have `Send` guards, so the compiler does not catch it.
*Source:* [tokio-shared-state]; lint `clippy::await_holding_lock`

**ASYNC-3** `[S]` should-fix
Use `std::sync::Mutex` for short critical sections. Use `tokio::sync::Mutex` only where the guard must live across `.await`, with a comment saying why.
*Why:* the async mutex is slower and is needed only for that one case.
*Source:* [tokio-shared-state]

**ASYNC-4** `[J]` must-fix
Where code can hold two locks at once, for example `Shared::state` and the store connection, a comment on the owning struct gives the lock order. Every code path takes the locks in that order.
*Why:* lock-order inversions deadlock rarely and in a way that cannot be reproduced. Reading the code is the only practical way to check for them.
*Source:* project judgement

**ASYNC-5** `[S+J]` must-fix on paths fed by peers, otherwise should-fix
Every channel and queue is bounded, and its capacity is a named constant (API-7). An unbounded channel is allowed only when the sender is synchronous code that cannot await and the volume is bounded by construction. A comment must say what bounds it.
*Why:* "Unbounded queues will eventually fill up all available memory and cause the system to fail in unpredictable ways."
*Source:* [tokio-channels-tutorial], [tokio-mpsc]. Sources differ on this; see [Disagreements](#disagreements-between-sources).

**ASYNC-6** `[J]` must-fix
A connection's read loop never awaits space in another client's queue. Sends to another client use `try_send`, and the code states the full-queue policy (drop and log, or disconnect the slow client).
*Why:* if a slow or stalled caller makes the provider's connection task wait, one bad client can freeze others.
*Source:* project judgement, from [tokio-channels-tutorial] (bounded concurrency)

**ASYNC-7** `[S]` must-fix
Every future polled by `tokio::select!` inside a loop is cancel-safe, or is created once outside the loop and polled by `&mut`. `read_exact`, `read_to_end`, `write_all`, `Mutex::lock` and `Semaphore::acquire` are not cancel-safe.
*Why:* when another branch wins, the losing future is dropped, along with any partial read or write it held.
*Source:* [tokio-select] (cancellation safety)

**ASYNC-8** `[S+J]` should-fix
Every spawned task has an owner. It is kept in a `JoinSet` or `TaskTracker`, or its `JoinHandle` is awaited. A bare `tokio::spawn` whose handle is dropped needs a comment saying what ends the task.
*Why:* dropping a `JoinHandle` detaches the task, loses its result and panic, and lets it outlive the thing it served.
*Source:* [tokio-joinhandle], [tokio-spawn]

**ASYNC-9** `[S]` should-fix
On shutdown (signal or request), the daemon does these steps in order: stop accepting, cancel the tasks (`CancellationToken` or an equivalent), wait for them with a bounded timeout, write the final event, and remove the socket.
*Why:* when the runtime shuts down, all outstanding tasks are dropped at whatever point they had reached.
*Source:* [tokio-shutdown], [tokio-spawn]

**ASYNC-10** `[J]` must-fix
Every wait on another process has a deadline or is cancelled when that peer's connection closes. This covers routed calls, responses and handshakes. Entries in a pending-call map are removed on timeout.
*Why:* a provider that never answers would otherwise leave entries and waiting callers forever.
*Source:* project judgement

## Unsafe and FFI

**UNSAFE-1** `[S+J]` must-fix
`casca-proto`, `casca-client`, `casca-core` and `casca` contain no `unsafe`: `#![forbid(unsafe_code)]` goes at each crate root. `unsafe` lives only in a dedicated platform crate (for example `casca-macos`). That crate only translates between Rust and the OS API and holds no business logic.
*Why:* this keeps the code that can cause undefined behaviour in one small place that can be audited.
*Source:* [ms-ffi] (M-FFI-TRANSLATES), [ms-correctness] (M-UNSAFE), [anssi] (LANG-UNSAFE, LANG-UNSAFE-ENCP)

**UNSAFE-2** `[S]` must-fix
Every `unsafe` block has a `// SAFETY:` comment that names each precondition of the operation and says why it holds at that point. Every `unsafe fn` and `unsafe trait` has a `# Safety` doc section listing what the caller must uphold. A change anywhere in a module that contains `unsafe` requires re-reading every `SAFETY:` comment in that module.
*Why:* an `unsafe` block can depend on invariants that other code in the same module maintains. Safe code can therefore break it.
*Source:* [std-safety-comments], [ms-correctness] (M-UNSOUND: soundness boundary is the module), [chromium-unsafe]

**UNSAFE-3** `[S+J]` should-fix
Each `unsafe` block holds one unsafe operation. Unsafe operations inside an `unsafe fn` still go in an explicit `unsafe {}` block.
*Why:* when a `SAFETY:` comment covers several operations, it is usually wrong about at least one of them.
*Source:* lint `clippy::multiple_unsafe_ops_per_block`; [edition-unsafe-op] (`unsafe_op_in_unsafe_fn`, warn by default in edition 2024)

**UNSAFE-4** `[S]` must-fix
A safe function that wraps `unsafe` must be sound for every possible input. If it cannot be, mark the function `unsafe` and document its contract. Use `unsafe` only for risk of undefined behaviour, never as a "dangerous operation" marker.
*Why:* unsound safe APIs are never permitted. Undefined behaviour reachable from safe code is a bug in the wrapper.
*Source:* [nomicon-ffi], [ms-correctness] (M-UNSOUND, M-UNSAFE-IMPLIES-UB)

**UNSAFE-5** `[S+J]` must-fix
Do not write `unsafe impl Send` or `unsafe impl Sync` without a `SAFETY:` comment explaining why the wrapped foreign object is thread-safe. Types that wrap AppKit or Accessibility objects documented as main-thread-only must not be `Send`.
*Why:* a wrong `Send` impl compiles cleanly and becomes a data race, or a crash in the OS framework.
*Source:* [anssi] (LANG-SYNC-TRAITS); main-thread rule is project judgement

**UNSAFE-6** `[S]` must-fix
Values received from foreign code whose types have invalid bit patterns are received as raw integers or raw pointers, and checked before conversion. This covers `bool`, enums, `char`, references, `NonNull` and `fn` pointers.
*Why:* an out-of-range value becoming a Rust `enum` or `bool` is immediate undefined behaviour.
*Source:* [anssi] (FFI-CKNONROBUST, FFI-NOENUM, FFI-CK-PTR-VALID)

**UNSAFE-7** `[S]` must-fix
For every pointer that crosses FFI, a comment states who allocates and who frees it, and it is null-checked before use. A foreign resource handed to Rust is wrapped right away in a type whose `Drop` releases it.
*Why:* one language allocating and the other freeing leads to double frees and leaks. `Drop` is the only release that still runs on early return.
*Source:* [anssi] (FFI-MEM-OWNER, FFI-MEM-WRAPPING), [nomicon-ffi]

**UNSAFE-8** `[S]` must-fix
No Rust panic unwinds across an `extern "C"` boundary. A Rust callback called from foreign code catches panics (`catch_unwind`) or runs under `panic = "abort"`. Use `"C-unwind"` only where unwinding is intended.
*Why:* a foreign exception that enters Rust is undefined behaviour, and a Rust panic unwinding into C leaves the C side in an unknown state.
*Source:* [nomicon-ffi], [anssi] (FFI-NOPANIC)

**UNSAFE-9** `[S]` must-fix
A callback registered with an OS API is unregistered before the Rust object it points to is dropped, normally in that object's `Drop`.
*Why:* the OS can call a callback after the Rust object has been freed, which is a use-after-free.
*Source:* [nomicon-ffi] (callbacks)

**UNSAFE-10** `[S+J]` must-fix when unsafe code changes
A change to `unsafe` code includes tests that exercise it. Those tests pass under Miri (`cargo +nightly miri test -p <crate>`) where Miri can run them. FFI paths that Miri cannot run are exercised under AddressSanitizer on macOS (see TEST-8).
*Why:* Miri detects many kinds of undefined behaviour at runtime. It cannot call foreign code, so FFI needs a sanitizer.
*Source:* [miri], [ms-correctness] (M-UNSAFE: "pass Miri"), [sanitizers]

**UNSAFE-11** `[S]` should-fix
Do not use `mem::forget`, `Box::leak`, or a `ManuallyDrop` that is never released, outside a documented FFI hand-off.
*Why:* in an always-on process, leaked memory, locks or file descriptors build up until the process fails.
*Source:* [anssi] (MEM-FORGET, MEM-LEAK, MEM-MANUALLYDROP)

**UNSAFE-12** `[S]` must-fix
`std::env::set_var` and `remove_var` are not called once a second thread exists, which includes after the Tokio runtime starts. Pass configuration explicitly.
*Why:* changing the environment in a multithreaded process is unsound. In edition 2024 these functions are `unsafe` for that reason.
*Source:* [edition-newly-unsafe]

## Security and untrusted input

Untrusted, for this project: anything read from the socket, any terminal output, any file not written by the daemon itself, any network data, any OS event payload, and any output of an agent or subprocess.

**SEC-1** `[S]` must-fix
Every read from an untrusted stream has a maximum size. Line-delimited JSON is read with a length cap, for example `LinesCodec::new_with_max_length` or a manual cap on `read_until`. A frame over the cap is rejected and the connection is closed.
*Why:* `AsyncBufReadExt::lines` has no length limit, so a peer that sends bytes without a newline can grow memory without bound.
*Source:* [tokio-util-lines], [tokio-lines]

**SEC-2** `[S+J]` must-fix
Every collection that grows because of peer input has a named cap. This covers connections, pending calls per client, subscriptions per connection, capabilities and methods per `hello`, string field lengths, payload bytes, and result rows (`LIMIT`). A numeric limit sent by a peer is clamped to the cap.
*Why:* each of these is a memory-exhaustion path that one misbehaving local process can trigger.
*Source:* [openssf-ai] ("checked for expected format and length"); specific caps are project judgement

**SEC-3** `[S+J]` should-fix
Untrusted input is decoded into typed structs at the boundary and validated there (lengths, allowed characters for names and `kind`). Core logic does not dig through `serde_json::Value`. Do not disable `serde_json`'s recursion limit.
*Why:* if validation is spread through the code, it gets missed. Turning the depth limit off allows a stack overflow.
*Source:* [openssf-ai], [serde-json-de] (`disable_recursion_limit` warning)

**SEC-4** `[J]` must-fix
At startup, the daemon checks that its home directory is owned by the current user and has no group or other permission bits, whether the directory is created or already exists. The socket and the database files (`.db`, `-wal`, `-shm`) are mode 0600. Accepted connections are checked with `peer_cred()`, and a connection whose peer uid differs from the daemon's uid is refused.
*Why:* the socket gives full control of the operator. File modes are the only barrier between it and other local users.
*Source:* project judgement; [tokio-unixstream] (`peer_cred`), [sqlite-wal] (WAL files are part of the database)

**SEC-5** `[S]` must-fix
SQL takes values only through bound parameters. `format!` into SQL is allowed only for fragments that are compile-time constants, or that are chosen from an enum (column lists, `ASC`/`DESC`).
*Why:* parameter binding removes SQL injection by construction.
*Source:* [openssf-ai] ("use parameterized queries")

**SEC-6** `[S+J]` must-fix
Credentials are held in a dedicated type. That type has no `Display`, a redacting `Debug` (API-4), and zeroes its memory on drop (for example `zeroize`). Credentials never appear in logs, the event log, RPC error messages, test fixtures or source.
*Why:* the event log is persistent and readable by every client. A secret written there once stays there.
*Source:* [openssf-ai] (no secrets in code), [ms-universal] (M-LOG-STRUCTURED redaction), [zeroize] (its limits: copies made by moves and reallocation are not cleared)

**SEC-7** `[J]` should-fix
An RPC error message sent to a peer for an internal failure is a fixed text plus a code. The detail (paths, SQL errors, OS errors) goes to the local log.
*Why:* error text reaches every client and may later reach network peers.
*Source:* project judgement

**SEC-8** `[J]` must-fix
Text from untrusted sources is written to a terminal by the CLI only after its control characters (including ESC) are escaped or removed.
*Why:* terminal escape sequences in an event summary can rewrite the user's screen or clipboard.
*Source:* project judgement

**SEC-9** `[J]` must-fix
Subprocesses are started with `std::process::Command` (or the Tokio equivalent) and an argument vector, never with `sh -c` and an interpolated string. The program path is resolved explicitly, and every child is awaited or killed. Keep `clippy::zombie_processes` at its default level.
*Why:* this rules out shell injection, and stops worker agents from becoming orphaned.
*Source:* project judgement

**SEC-10** `[J]` must-fix
For every message that answers or acts for another party, the core checks that the sender is the expected party. A response is accepted only from the provider it was forwarded to. Namespaces reserved by the core (`event.`, built-ins) cannot be registered by a client.
*Why:* without this check, any local client can forge another client's responses or take over core methods.
*Source:* project judgement

## Persistence

**DB-1** `[S+J]` must-fix
`rusqlite` calls do not run on Tokio worker threads. Either one dedicated thread owns the `Connection` and takes requests over a bounded channel, or each call runs in `spawn_blocking`.
*Why:* `rusqlite` is a blocking library (ASYNC-1), and `Connection` is `Send` but `!Sync`. The default busy timeout of 5000 ms can block a worker for 5 s.
*Source:* [ryhl-blocking] ("blocking database library" → `spawn_blocking`), [rusqlite-conn]

**DB-2** `[S]` must-fix
Writes that must succeed or fail together run in one transaction. When more than one connection can write, a transaction that reads and then writes begins `IMMEDIATE` (`TransactionBehavior::Immediate`).
*Why:* a `DEFERRED` transaction that upgrades from read to write can fail with `SQLITE_BUSY` partway through.
*Source:* [sqlite-transaction], [rusqlite-tx] (transactions roll back on drop by default)

**DB-3** `[S+J]` should-fix
On open, the connection sets every pragma it relies on and checks the returned value: `journal_mode=WAL`, `synchronous`, `foreign_keys` if foreign keys are used, and `busy_timeout`. A comment records the durability choice for `synchronous`.
*Why:* SQLite's defaults may change. With `synchronous=NORMAL` in WAL mode, the last transactions can roll back after a power loss; that is acceptable only if someone decided it.
*Source:* [sqlite-pragma], [sqlite-wal]

**DB-4** `[J]` must-fix
Schema changes are numbered migrations, tracked with `PRAGMA user_version`, applied in a transaction at open. Each one has a test that upgrades a database created at the previous version.
*Why:* `CREATE TABLE IF NOT EXISTS` cannot change an existing table, so the first schema change would otherwise corrupt or strand old databases.
*Source:* project judgement; [sqlite-pragma] (`user_version`)

**DB-5** `[J]` must-fix
The event log is append-only. `UPDATE` or `DELETE` on `events` or `blobs` appears only in a named retention or compaction function that has its own tests.
*Why:* other components treat event ids and contents as permanent.
*Source:* project decision

**DB-7** `[S]` must-fix
A query that the log serves often has a test that runs `EXPLAIN QUERY PLAN` on it and asserts both that it searches an index and that the plan has no `USE TEMP B-TREE` (no sort of the matching rows).
*Why:* an index search that then sorts every match by id costs memory and time in proportion to the matches, which an index search alone does not show (owner decision, second review).
*Source:* project decision by the owner

**DB-6** `[S]` should-fix
A statement or read transaction is not kept open beyond one request. Subscriptions and catch-up read in pages and release the statement between pages.
*Why:* while a reader stays open, a checkpoint cannot complete and the WAL file grows without bound.
*Source:* [sqlite-wal] (checkpoint starvation)

## Dependencies

**DEP-1** `[S+J]` must-fix
`Cargo.lock` is committed. CI and release builds use `--locked`.
*Why:* builds stay reproducible, and a dependency update shows up as a reviewable diff.
*Source:* [anssi] (DENV-CARGO-LOCK), [cargo-faq]

**DEP-2** `[S]` must-fix
A PR that adds a direct dependency states five things: what it is used for, why `std` or an existing dependency is not enough, that the crate exists on crates.io under exactly that name, its maintenance status, and how many crates it adds to `Cargo.lock`.
*Why:* AI agents propose crates that do not exist or have look-alike names ("slopsquatting"). ANSSI requires that each direct dependency is validated and that the validation is recorded.
*Source:* [openssf-ai], [anssi] (LIBS-VETTING-DIRECT)

**DEP-3** `[S]` must-fix
`cargo deny check` passes: advisories (RustSec), bans (including duplicate versions), licenses, and sources (crates.io only). An ignored advisory has its RUSTSEC id, a reason and a review date.
*Why:* it catches known-vulnerable, yanked, unmaintained or wrongly licensed crates, as well as git sources, mechanically.
*Source:* [cargo-deny], [cargo-audit], [anssi] (LIBS-AUDIT)

**DEP-4** `[S+J]` should-fix
Dependencies are declared once in `[workspace.dependencies]` and inherited with `workspace = true`. Versions are not wildcards. Features the code does not use are turned off (`default-features = false`).
*Why:* one place to review versions, and fewer features means less code compiled and less to audit.
*Source:* [ms-project] (M-CARGO-WORKSPACE), [cargo-deps-inherit]

**DEP-5** `[S+J]` should-fix
A new dependency with a `build.rs`, a proc-macro, `unsafe`, or a native library, or one that parses untrusted input, gets its source read. The review is recorded, for example as a `cargo vet` audit at `safe-to-deploy`.
*Why:* build scripts and proc-macros run arbitrary code on the developer machine at build time, and parsers face the attacker.
*Source:* [cargo-vet], [cargo-vet-criteria], [chromium-unsafe] (cargo vet policy)

## Testing

**TEST-1** `[S+J]` must-fix
A bug fix includes a test that fails without the fix. A behaviour change includes a test of the new behaviour.
*Why:* without such a test, the reviewer cannot tell whether the change does what the PR description says.
*Source:* [rustc-llm-review] (ask the author to add or justify tests)

**TEST-2** `[S]` should-fix
Tests check behaviour or properties. They do not restate constants or mirror the implementation's branches.
*Why:* a tautological test passes whatever the code does. Agents often write tests of this kind.
*Source:* [ms-ai] (M-TAUTOLOGICAL-TESTS)

**TEST-3** `[S+J]` should-fix
Tests of a crate's public API live in `tests/`. Daemon behaviour is tested end to end: a real socket in a temporary directory and a real SQLite file. No test touches the real home directory, the network, or the wall clock for assertions.
*Why:* these tests exercise what users depend on, and they stay deterministic.
*Source:* [ms-resilience] (M-INTEGRATION-TESTS)

**TEST-4** `[S+J]` must-fix
Every await on a peer in a test is wrapped in `tokio::time::timeout`. Tests do not synchronize with `sleep`: they wait for an observable event, under a timeout. Logic that depends on time uses `#[tokio::test(start_paused = true)]`.
*Why:* a hang should fail one test quickly, not stall CI. Sleep-based tests are flaky.
*Source:* [tokio-test-attr] (`start_paused`); timeout rule is project judgement

**TEST-5** `[S+J]` should-fix
Code whose correctness depends on how tasks interleave (routing, pending-call cleanup, subscribe/replay seams) has at least one test with `flavor = "multi_thread"`.
*Why:* the default `#[tokio::test]` runtime is single-threaded, which hides races.
*Source:* [tokio-test-attr]

**TEST-6** `[S+J]` must-fix when a parser changes
Every parser or decoder of untrusted input has a `cargo fuzz` target. Today that is `Message::parse` and params decoding; later, terminal output and network formats. A change to such code includes a fuzz run of at least 5 minutes without a crash, and every crash found becomes a regression test.
*Why:* fuzzing finds the panics and runaway allocations that hand-written tests miss.
*Source:* [rust-fuzz]; duration is project judgement

**TEST-7** `[S]` should-fix
Use property tests (`proptest`) for invariants over many inputs: protocol encode/decode round-trip, query paging covering every row exactly once, summary compaction length. Commit `proptest-regressions/`.
*Why:* proptest shrinks a failing input to a minimal case, and the committed regressions replay in CI.
*Source:* [proptest-intro], [proptest-persistence]

**TEST-8** `[S]` should-fix
Error paths have tests: malformed and oversize input, a peer disconnecting mid-call, a full queue, a database error. A change to `unsafe` or FFI code is also run under AddressSanitizer (`RUSTFLAGS=-Zsanitizer=address cargo +nightly test -Zbuild-std --target aarch64-apple-darwin`). ThreadSanitizer is used for any change to concurrency primitives.
*Why:* error paths are where a long-running daemon leaks resources or hangs. ASan and TSan support both Apple Darwin targets.
*Source:* [sanitizers]; error-path list is project judgement

## Logging and observability

**LOG-1** `[S]` should-fix
Daemon and library code logs through `tracing`. `println!`, `eprintln!` and `dbg!` appear only in the CLI's user-facing output code.
*Why:* printing directly bypasses levels, filtering and structure, and a detached daemon may have no stderr at all.
*Source:* [ms-resilience] (M-LOG-NOT-PRINT)

**LOG-2** `[S]` should-fix
Log events use named fields and a constant message, not interpolated strings.
```rust
// bad
eprintln!("casca: accept failed: {e}");
// good
tracing::warn!(error = %e, "accept failed");
```
*Why:* structured fields can be filtered and counted. Interpolated text cannot.
*Source:* [ms-universal] (M-LOG-STRUCTURED)

**LOG-3** `[S]` must-fix
Logs contain no secrets and no full payloads from untrusted sources. `#[tracing::instrument]` on a function with a secret-bearing or large argument uses `skip(...)` or `skip_all`.
*Why:* `#[instrument]` records every argument by default.
*Source:* [tracing-instrument], [ms-universal] (M-LOG-STRUCTURED redaction)

**LOG-4** `[J]` should-fix
A new failure path produces a problem entry (`debug.problems`) or an error event that says what was attempted, for whom (client, method) and in which trace.
*Why:* a failure that leaves no record in the event log can only be found by reproducing it.
*Source:* project decision by the owner

**LOG-5** `[J]` should-fix
A new feature says how it is debugged: which events, problems or `debug.*` results show what it did and why it failed, in its docs or [docs/debugging.md](../debugging.md).
*Why:* the agents that use and change Casca read its state through these results, not through a debugger.
*Source:* project decision by the owner

**LOG-6** `[J]` must-fix
Every result offered to agents (`debug.*`, and any new method meant for them) is bounded by named constants, listed in docs/protocol.md, with a test that the bounds hold. The bounds cap bytes as well as counts: a count of entries whose fields have no length cap is not a bound (owner decision, second review).
*Why:* an unbounded result can exhaust the caller's context or the daemon's memory.
*Source:* project decision by the owner

**LOG-8** `[S+J]` must-fix
The daemon never sends a line longer than the cap its clients read with (`MAX_LINE_BYTES`). Every outgoing line passes one check; a response that would be longer is replaced by an error for the same id, and anything else is dropped and logged. Peer-supplied names (methods, ids, trace ids, kinds) are validated at the edge as `Name`s.
*Why:* a client that receives an over-long line closes the connection, so one large field breaks every later call on it ("connection closed" from `casca problems` with 400 kB trace ids).
*Source:* project decision by the owner, second review

**LOG-7** `[J]` should-fix
Integration tests print diagnostics when they fail: the daemon's problems and the last events of the relevant trace, on a failed assertion and on a timeout.
*Why:* a test that fails with only "assertion failed" has to be rerun by hand before anyone knows why.
*Source:* project decision by the owner

## Style and docs

**DOC-1** `[S]` must-fix
`cargo fmt --all --check` passes.
*Why:* formatting is mechanical, so a diff should contain only meaningful changes.
*Source:* [style-guide], [anssi] (DENV-FORMAT)

**DOC-2** `[S]` must-fix
`cargo clippy --workspace --all-targets -- -D warnings` passes with the lints in [lints.md](lints.md). A local lint override uses `#[expect(lint, reason = "...")]`, not `#[allow]`.
*Why:* `#[expect]` warns once the override is no longer needed, so stale overrides do not pile up.
*Source:* [ms-universal] (M-STATIC-VERIFICATION, M-LINT-OVERRIDE-EXPECT), [anssi] (DENV-LINTER)

**DOC-3** `[S]` should-fix
Every public item has a doc comment whose first sentence fits on one line. A public function that can fail, panic or is `unsafe` has an `# Errors`, `# Panics` or `# Safety` section.
*Why:* the docs are the contract that reviewers and callers check against.
*Source:* [api-documentation] (C-FAILURE), [ms-docs] (M-FIRST-DOC-SENTENCE)

**DOC-4** `[S]` should-fix
Comments state what is true and why (invariants, reasons). They do not narrate the change ("now uses X", "fixed bug", "as discussed").
*Why:* narration goes stale immediately. Agents produce a lot of it.
*Source:* [ms-ai] (M-NO-META-DESIGN-DOCUMENTATION)

**DOC-5** `[S]` should-fix
The workspace uses edition 2024 (`edition = "2024"` in `[workspace.package]`).
*Why:* edition 2024 makes `set_var` unsafe and warns on unsafe operations without a block, among other things. This repository is on 2021 today.
*Source:* [ms-project] (M-LATEST-EDITION), [edition-unsafe-op], [edition-newly-unsafe]

**DOC-6** `[S]` must-fix
Output of `cargo clippy --fix`, `cargo fix` or any other automatic rewrite is reviewed line by line, like hand-written code.
*Why:* automatic fixes are not guaranteed to preserve behaviour.
*Source:* [anssi] (DENV-AUTOFIX)

## AI-written changes

**AI-1** `[S]` must-fix
The reviewer checks every claim in the PR description against the diff ("adds tests for X", "handles Y"). A claim the diff does not support is a finding.
*Why:* descriptions that do not match the code are a known pattern in LLM-written changes.
*Source:* [rustc-llm-review]

**AI-2** `[S]` must-fix
The agent that wrote a change is not its only reviewer. LLM review is advisory, and a human makes the merge decision. A change that touches `unsafe`, `SAFETY:` comments, file permissions, peer checks (SEC-4, SEC-10) or credential handling needs the human reviewer's explicit approval.
*Why:* models tend to approve output like their own. These areas are where wrong code does not look wrong.
*Source:* [rustc-llm-review], [rust-forge-llm]

**AI-3** `[S]` must-fix (applies to reviewers)
A reviewer reports only findings they have verified, either by tracing the code path or by reproducing the problem. A suspicion is labelled as one.
*Why:* unverified findings waste the author's time and teach reviewers to ignore review.
*Source:* [rust-forge-llm] (reviewers "personally verify any bug they report")

**AI-4** `[J]` must-fix
The following are each a finding unless the PR justifies them:

- a deleted or weakened test or assertion;
- a new `#[ignore]`;
- a new `#[allow]` or `#[expect]`;
- a new `let _ =`, `.ok()` or `unwrap_or_default()` that hides an error;
- edits to files outside the stated task.

*Why:* when an agent cannot make a check pass, it tends to silence the check.
*Source:* project judgement

## Disagreements between sources

| Topic | Disagreement | Choice for Casca | Reason |
|---|---|---|---|
| `unwrap` / `expect` | BurntSushi: banning `unwrap` is not worth it, since indexing and arithmetic panic too ([burntsushi-unwrap]). Microsoft: use `expect` with a reason ([ms-correctness]). ANSSI: limit panicking functions ([anssi]). | Ban `unwrap` outside tests with a lint. `expect` with an invariant message is allowed (ERR-7). | Reviewers here are mostly agents. A lint is a mechanical check, and the message makes the claim reviewable. Indexing and arithmetic on input are covered separately (ERR-9, `indexing_slicing` in lints.md). |
| Unbounded channels | The Tokio mpsc docs recommend an unbounded Tokio channel for sync-to-async messaging ([tokio-mpsc]). The Tokio tutorial says unbounded queues "will eventually fill up all available memory" ([tokio-channels-tutorial]). | Bounded by default. Unbounded only from sync code with volume bounded by construction, with a comment (ASYNC-5). | Peers are untrusted and the process runs indefinitely. |
| `anyhow` in libraries | thiserror and Microsoft present `anyhow` as the application choice. `casca-core` is a library, but only the CLI uses it. | `anyhow` is allowed inside `casca-core`. Typed errors are required where callers branch or map to RPC codes (ERR-1). | Avoids error-enum boilerplate for plumbing that only gets logged. |
| `panic = "abort"` | The Perf Book: abort only if you do not need unwinding. Microsoft: a panic means stop the program, and `catch_unwind` is a last resort. Tokio catches task panics by default. | Abort in dev and release (ERR-8). Tests still unwind, because Cargo ignores `panic` for tests. | A daemon that keeps running after a task panic holds state no one can trust. launchd can restart it. |
| Whole `clippy::pedantic` | Microsoft enables all of `pedantic` at warn. The Clippy docs advise cherry-picking and expect generous `#[allow]`. | Cherry-pick (lints.md). | Many `#[expect]` overrides would hide the few that matter. |
| `target-cpu` | Microsoft (M-TARGET-CPU): applications target the highest CPU the deployment environment guarantees. The Perf Book: `native` only if you do not care about compatibility. | See PERF-H5 in [performance.md](performance.md). | |

## Sources

Read in full or in the relevant section, unless marked *(summary only)*.

[api-future-proofing]: https://rust-lang.github.io/api-guidelines/future-proofing.html
[api-type-safety]: https://rust-lang.github.io/api-guidelines/type-safety.html
[api-debuggability]: https://rust-lang.github.io/api-guidelines/debuggability.html
[api-interop]: https://rust-lang.github.io/api-guidelines/interoperability.html#c-good-err
[api-documentation]: https://rust-lang.github.io/api-guidelines/documentation.html
[api-checklist]: https://rust-lang.github.io/api-guidelines/checklist.html
[style-guide]: https://doc.rust-lang.org/nightly/style-guide/
[book-ch9]: https://doc.rust-lang.org/book/ch09-03-to-panic-or-not-to-panic.html
[anyhow]: https://docs.rs/anyhow/latest/anyhow/
[anyhow-error]: https://docs.rs/anyhow/latest/anyhow/struct.Error.html
[thiserror]: https://docs.rs/thiserror/latest/thiserror/
[burntsushi-unwrap]: https://burntsushi.net/unwrap/
[ms-universal]: https://microsoft.github.io/rust-guidelines/guidelines/universal/index.html
[ms-correctness]: https://microsoft.github.io/rust-guidelines/guidelines/correctness/index.html
[ms-resilience]: https://microsoft.github.io/rust-guidelines/guidelines/libs/resilience/index.html
[ms-ffi]: https://microsoft.github.io/rust-guidelines/guidelines/ffi/index.html
[ms-apps]: https://microsoft.github.io/rust-guidelines/guidelines/apps/index.html
[ms-ai]: https://microsoft.github.io/rust-guidelines/guidelines/ai/index.html
[ms-project]: https://microsoft.github.io/rust-guidelines/guidelines/checklist/index.html
[ms-docs]: https://microsoft.github.io/rust-guidelines/guidelines/checklist/index.html
[anssi]: https://anssi-fr.github.io/rust-guide/checklist.html
[tokio-shared-state]: https://tokio.rs/tokio/tutorial/shared-state
[tokio-channels-tutorial]: https://tokio.rs/tokio/tutorial/channels
[tokio-mpsc]: https://docs.rs/tokio/latest/tokio/sync/mpsc/index.html
[tokio-select]: https://docs.rs/tokio/latest/tokio/macro.select.html
[tokio-shutdown]: https://tokio.rs/tokio/topics/shutdown
[tokio-spawn]: https://docs.rs/tokio/latest/tokio/task/fn.spawn.html
[tokio-joinhandle]: https://docs.rs/tokio/latest/tokio/task/struct.JoinHandle.html
[tokio-spawn-blocking]: https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html
[tokio-task]: https://docs.rs/tokio/latest/tokio/task/index.html
[tokio-lines]: https://docs.rs/tokio/latest/tokio/io/struct.Lines.html
[tokio-util-lines]: https://docs.rs/tokio-util/latest/tokio_util/codec/struct.LinesCodec.html
[tokio-unixstream]: https://docs.rs/tokio/latest/tokio/net/struct.UnixStream.html
[tokio-test-attr]: https://docs.rs/tokio/latest/tokio/attr.test.html
[ryhl-blocking]: https://ryhl.io/blog/async-what-is-blocking/
[std-safety-comments]: https://std-dev-guide.rust-lang.org/policy/safety-comments.html
[nomicon-ffi]: https://doc.rust-lang.org/nomicon/ffi.html
[miri]: https://github.com/rust-lang/miri
[sanitizers]: https://doc.rust-lang.org/beta/unstable-book/compiler-flags/sanitizer.html
[chromium-unsafe]: https://chromium.googlesource.com/chromium/src/+/127.0.6533.99/docs/rust-unsafe.md
[edition-unsafe-op]: https://doc.rust-lang.org/edition-guide/rust-2024/unsafe-op-in-unsafe-fn.html
[edition-newly-unsafe]: https://doc.rust-lang.org/edition-guide/rust-2024/newly-unsafe-functions.html
[serde-attrs]: https://serde.rs/attributes.html
[serde-json-de]: https://docs.rs/serde_json/latest/serde_json/de/struct.Deserializer.html
[zeroize]: https://docs.rs/zeroize/latest/zeroize/
[openssf-ai]: https://best.openssf.org/Security-Focused-Guide-for-AI-Code-Assistant-Instructions
[sqlite-wal]: https://www.sqlite.org/wal.html
[sqlite-pragma]: https://www.sqlite.org/pragma.html
[sqlite-transaction]: https://www.sqlite.org/lang_transaction.html
[rusqlite-conn]: https://docs.rs/rusqlite/latest/rusqlite/struct.Connection.html
[rusqlite-tx]: https://docs.rs/rusqlite/latest/rusqlite/struct.Transaction.html
[cargo-faq]: https://doc.rust-lang.org/cargo/faq.html
[cargo-profiles]: https://doc.rust-lang.org/cargo/reference/profiles.html
[cargo-deps-inherit]: https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#inheriting-a-dependency-from-a-workspace
[cargo-deny]: https://embarkstudios.github.io/cargo-deny/checks/index.html
[cargo-audit]: https://github.com/rustsec/rustsec/blob/main/cargo-audit/README.md
[cargo-vet]: https://mozilla.github.io/cargo-vet/
[cargo-vet-criteria]: https://mozilla.github.io/cargo-vet/built-in-criteria.html
[rust-fuzz]: https://rust-fuzz.github.io/book/cargo-fuzz/tutorial.html
[proptest-intro]: https://proptest-rs.github.io/proptest/intro.html
[proptest-persistence]: https://proptest-rs.github.io/proptest/proptest/failure-persistence.html
[tracing-instrument]: https://docs.rs/tracing/latest/tracing/attr.instrument.html
[rustc-llm-review]: https://rustc-dev-guide.rust-lang.org/llm-guidance/reviewing.html
[rust-forge-llm]: https://forge.rust-lang.org/policies/llm-usage.html

Not read directly: [serde-attrs] (cited only for the standard `#[serde(default)]` behaviour). For API-1, API-2, API-3 and DOC-3, only the API Guidelines checklist was read, not the individual guideline pages.
