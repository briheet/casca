# Performance rules

Date: 2026-12-30. The rule format and labels are the same as in [rust-guidelines.md](rust-guidelines.md#format): `[S]` comes from the source, `[S+J]` takes a source principle in a form this project chose, and `[J]` is project judgement.

## Project context

- **Most of the daemon is I/O bound.** It routes messages, appends events and waits on sockets. The rule there is: **do not waste, and measure before optimising.** The baseline rules (PERF-1 to PERF-11) apply to all code.
- **Hot paths** are where hardware-aware code is expected to matter:
  1. audio capture and speech-to-text;
  2. terminal output parsing;
  3. the protocol codec (framing and JSON);
  4. event-log writes.

  Code on these paths follows the baseline rules plus the stricter hot-path rules (PERF-H1 to PERF-H11).
- **Later the project may target GPUs and other accelerators.** PERF-H8 sets the bar for that.
- **A hot-path claim or optimisation needs a benchmark that shows it.** A PR that says "faster", or that makes code harder to read for speed, without numbers, is a should-fix finding.

**Marking a hot path:** the module's `//!` comment contains a line `Hot path: <name>` naming one of the four paths above. The hot-path rules apply to that module and to everything it calls on the per-item path. Only the project owner adds a new hot path.

**Conflict with minimal code and structure** ([architecture.md](architecture.md#conflict-less-code-versus-structure)): an optimisation that adds code must show, in a benchmark, a gain on a hot path. Outside hot paths, the simpler code wins unless the waste is obvious (PERF-2 to PERF-5).

---

## Baseline: all code

**PERF-1** `[S]` should-fix
An optimisation that makes code longer or harder to read includes before and after measurements in the PR: the benchmark, the input, the machine and the numbers. Without them, the simpler version is kept.
*Why:* "Mediocre benchmarking is far better than no benchmarking." Guesses about speed are often wrong. Tiny layout changes alone can shift results.
*Source:* [perf-bench], [ms-perf] (M-HOTPATH)

**PERF-2** `[S]` should-fix
Do not `clone()` to work around the borrow checker where a borrow works. A function that does not keep its argument takes `&str` or `&[T]`, not `String` or `Vec<T>`. Do not build a `String` (`format!`, `to_string`) only to compare it or log it. Pass `tracing` fields instead (LOG-2).
*Why:* every clone of a `String`, `Vec` or `serde_json::Value` is an allocation and a copy, made on every message.
*Source:* [perf-heap]

**PERF-3** `[S]` should-fix
Use `Vec::with_capacity` or `reserve` when the final size is known or bounded. A loop that builds a temporary collection or `String` on each iteration reuses one declared outside the loop and calls `clear()`.
*Why:* repeated growth reallocates, while `clear()` keeps capacity.
*Source:* [perf-heap], [ms-perf] (M-MEM-REUSE)

**PERF-4** `[S+J]` should-fix
Parse or serialize each JSON message once.

- Deserialize straight into the target type with `serde_json::from_str` or `from_slice`. Do not go through a `serde_json::Value` first, except where the shape is unknown.
- Do not convert to `Value` and then to bytes.
- A payload the core only stores or forwards stays unparsed: `Box<RawValue>` or bytes (`serde_json` feature `raw_value`).

*Why:* each pass over JSON allocates a whole tree. Routed calls today are parsed into `Value`, cloned and re-serialized.
*Source:* [serde-rawvalue]; the rest is project judgement

**PERF-5** `[S+J]` should-fix
Socket and file writers write whole frames through a buffer. When several frames are queued, the writer task drains what is ready (`try_recv` in a loop) and writes it in one `write_all` before flushing. Flush errors are handled, not left to `Drop`.
*Why:* one syscall per small frame wastes CPU under load. `BufWriter` ignores flush errors on drop.
*Source:* [perf-io]; draining is [ms-perf] (M-THROUGHPUT, batching)

**PERF-6** `[S]` should-fix
Use static dispatch (concrete types, generics) by default. Use `dyn Trait` only where the implementation is chosen at runtime (ABS-2).
*Why:* dynamic dispatch has a runtime lookup cost and prevents inlining.
*Source:* [book-trait-objects]

**PERF-7** `[S+J]` nit outside hot paths, should-fix inside them
Iterate slices with iterators (`iter`, `chunks_exact`, `zip`), not index loops.
*Why:* iterators avoid per-index bounds checks and the panic paths that come with them. `clippy::needless_range_loop` (warn by default) flags the common case.
*Source:* Clippy lint; reasoning is project judgement (the Perf Book "Iterators" chapter was not read)

**PERF-8** `[S]` should-fix
Do not add `#[inline]` or `#[inline(always)]` without a benchmark that shows a gain. The usual exception, which still needs measuring, is a small non-generic function called across a crate boundary on a hot path.
*Why:* the effects of inlining "can be unpredictable". It increases compile time and can slow code down.
*Source:* [perf-inline]

**PERF-9** `[S+J]` should-fix
Do not spawn a task or create a channel per message, event or line. Use one task per connection or subscription, with work batched inside it.
*Why:* Tokio tasks have "fairly low overhead", which is still not zero. Per-item tasks also make ordering and backpressure (ASYNC-5) harder.
*Source:* [tokio-task], [ms-perf] (M-THROUGHPUT: "avoid ... per-item work where batching is possible")

**PERF-10** `[S]` should-fix
A statement that runs more than once uses `prepare_cached`. Several writes that arrive together go in one transaction.
*Why:* SQLite does many statements per second but far fewer transactions. "Putting multiple operations inside a single transaction can improve performance dramatically."
*Source:* [sqlite-faq] (FAQ 19), [rusqlite-conn] (`prepare_cached`)

**PERF-11** `[S]` should-fix
Release-profile and global-allocator settings come from the proposal in [lints.md](lints.md#profile-settings). A change to them (LTO, `codegen-units`, `opt-level`, `target-cpu`, allocator) includes a benchmark and the build-time cost.
*Why:* each setting trades compile time, binary size or portability for speed, and the gain varies by platform.
*Source:* [perf-build]; [ms-apps] (M-MIMALLOC-APPS claims up to 25%; the Perf Book says results vary by platform)

## Hot paths: stricter rules

**PERF-H1** `[S]` must-fix for hot-path PRs
Each hot-path module has a benchmark in `benches/` (Criterion or Divan) that runs a realistic input fixture committed to the repo, such as recorded terminal output, a real protocol trace or a real audio clip. A PR that changes hot-path code includes before and after numbers from that benchmark. The benchmark matches deployment: a client and the daemon run in separate processes, not as tasks on one runtime (owner decision, second review; docs/benchmarks.md, "Method"). When the reason for a change in the numbers is unclear, it also includes a profile:

- macOS: `samply` or Instruments;
- Linux: `perf`;
- allocations: `dhat-rs`.

*Why:* realistic workloads are what count. Microbenchmarks are useful "only in moderation".
*Source:* [perf-bench], [perf-profiling], [ms-perf] (M-HOTPATH: "identify hot paths and create benchmarks around them")

**PERF-H2** `[S+J]` must-fix
A hot loop does not allocate in steady state. Buffers, scratch vectors and strings are allocated once and reused. A test with a counting global allocator, or a `dhat-rs` heap test, asserts zero allocations per item after warm-up.
*Why:* allocation is the most common avoidable cost on per-byte and per-frame paths, and only a test keeps it from regressing.
*Source:* [perf-heap] (DHAT), [ms-perf] (M-MEM-REUSE); the test is project judgement

**PERF-H3** `[S]` must-fix
The real-time audio callback, meaning the function the OS audio API calls, must not do any of these:

- allocate or free memory;
- lock a mutex;
- do I/O or log;
- make a blocking call;
- do work whose time depends on input.

It moves samples through a preallocated lock-free single-producer single-consumer ring buffer to a normal thread, where speech-to-text runs.
*Why:* real-time audio "waits for nothing". One slow call causes an audible dropout, and a mutex causes priority inversion.
*Source:* [bencina-rt] *(summary and mirror only; the original page did not load)*. RealtimeSanitizer (`#[sanitize(realtime = "nonblocking")]`, nightly-only) can check this ([sanitizers]).

**PERF-H4** `[S+J]` should-fix
Hot per-item data is laid out for the cache:

- Store items in contiguous `Vec` or slices of plain values. Do not use `Vec<Box<T>>`, linked structures, or nested `Arc`s for them.
- When a loop touches one or two fields of many items, use a struct of arrays.
- A hot type's size is pinned with a compile-time assertion, so growth fails the build.
- Atomics or counters written by different threads are padded to separate cache lines with `crossbeam_utils::CachePadded`, which assumes 128-byte lines on x86-64 and aarch64.

*Why:* pointer chasing and false sharing cost more than the arithmetic on hot loops.
*Source:* [ms-perf] (M-AVOID-INDIRECTION), [perf-type-sizes] (static size assertions; box rare large enum variants), [cachepadded]; struct-of-arrays is project judgement

**PERF-H5** `[S+J]` must-fix
Shipped binaries do not use `-C target-cpu=native`. A CPU-specific fast path uses runtime feature detection (`is_aarch64_feature_detected!`, `is_x86_feature_detected!`) and a function with `#[target_feature(enable = "...")]`, with a portable fallback. `target-cpu=native` is allowed only in local benchmark builds, and the PR says so.
*Why:* a binary built for the build machine's CPU may not run on the user's machine. Runtime detection keeps one binary that is fast where it can be.
*Source:* [std-arch], [perf-build] ("only if you do not care about the compatibility"). Microsoft M-TARGET-CPU recommends the highest CPU level "the deployment environment is guaranteed to support" ([ms-apps]). For a personal-machine daemon, that guaranteed level is the target's baseline, so the two positions agree here.

**PERF-H6** `[S+J]` must-fix
SIMD code:

- uses `std::arch` intrinsics (stable), or a crate that builds on them, behind PERF-H5 detection;
- does not use `std::simd` in the default build, because it is nightly-only (`portable_simd`, tracking issue #86656 still open);
- has a scalar fallback, plus a property test (TEST-7) that compares its output with the scalar version on random input;
- lives in a crate allowed to contain `unsafe` (UNSAFE-1) and follows the UNSAFE rules, if it needs `unsafe` (intrinsics and `#[target_feature]` calls).

*Why:* SIMD bugs give wrong answers silently. The scalar comparison is the only cheap oracle.
*Source:* [std-arch], [std-simd], [rust-1-86] (safe `#[target_feature]` functions are stable since 1.86, and calling one from code without the feature still needs `unsafe`). Crates such as `pulp` or `wide` exist. **They were not evaluated for this guide.**

**PERF-H7** `[J]` should-fix
Before writing intrinsics, write the loop plainly over slices (`chunks_exact`, no early exits in the inner loop) and check whether the compiler auto-vectorizes it. Inspect the assembly, for example with `cargo-show-asm` (not evaluated) or Compiler Explorer. Write intrinsics only if that fails and the benchmark shows a gap.
*Why:* auto-vectorized code is safe, portable and shorter.
*Source:* project judgement

**PERF-H8** `[S+J]` must-fix
GPU or accelerator offload needs a benchmark showing that the whole operation is faster than the CPU path at realistic sizes, including transfer, dispatch and synchronization. The data stays on the device across steps, dispatches are batched, and a CPU fallback exists and is tested.
*Why:* fixed transfer and dispatch overhead dominates small or low-arithmetic-intensity work. Published measurements disagree on the crossover point, so it must be measured on the target hardware.
*Source:* [intel-offload] (keep data resident) *(summary only)*; project measurements in search results *(summary only, not authoritative)*

**PERF-H9** `[S+J]` should-fix
The protocol codec reads each frame into a reused buffer with `read_until(b'\n', &mut buf)` under the SEC-1 length cap, not `lines()`. It parses from that buffer without copying the line, and it borrows (`&str`, `Cow`, `RawValue`) where the value does not outlive the frame.
*Why:* `lines()` allocates a new `String` per line. The codec runs for every message in both directions.
*Source:* [perf-heap] (reuse a `String` with `read_line`), [perf-io] (`read_until` avoids UTF-8 validation), [serde-rawvalue]

**PERF-H10** `[S+J]` should-fix
Event-log appends go to the database thread (DB-1). Appends that are queued at the same time are committed in one transaction (group commit), with a maximum batch size and a maximum wait. A test checks that ids and broadcast order are unchanged by batching.
*Why:* commits are the expensive part of SQLite writes. Batching must not break the ordering that subscriptions rely on.
*Source:* [sqlite-faq], [sqlite-wal] (with `synchronous=NORMAL`, only checkpoints sync)

**PERF-H11** `[S]` should-fix
`async fn`s on hot paths keep their future size small. Do not hold large buffers by value across `.await`. Box a rare large state. `clippy::large_futures` is enabled ([lints.md](lints.md)).
*Why:* large futures are copied when moved and increase stack use for each task.
*Source:* [ms-perf] (M-ASYNC-STACK-SIZE)

**PERF-H12** `[J]` must-fix for hot-path PRs
A change to a module marked `Hot path:` is not accepted without a new row in [docs/benchmarks.md](../benchmarks.md): before and after numbers measured on the same machine in the same session, with the date and who measured them.
*Why:* numbers in a PR description are lost after merge; the history shows when a regression came in, and numbers from different machines are not comparable.
*Source:* project decision by the owner

## Stable versus nightly, as of 2026-12-30

| Feature | Status | Source |
|---|---|---|
| `std::arch` intrinsics, `is_x86_feature_detected!`, `is_aarch64_feature_detected!` | Stable | [std-arch] |
| `#[target_feature]` on safe functions | Stable since 1.86 | [rust-1-86] |
| `std::simd` (portable SIMD) | Nightly-only, `portable_simd`. Tracking issue open. Last maintainer status comment seen: March 2025, "still mostly blocked". | [std-simd], [simd-issue] |
| Sanitizers (ASan, TSan, RTSan), `-Zbuild-std` | Nightly-only | [sanitizers] |
| `-Zprint-type-sizes` | Nightly-only | [perf-type-sizes] |
| Miri | Nightly component | [miri] |
| LTO, `codegen-units`, `panic = "abort"`, `target-cpu` | Stable | [perf-build] |

## Sources

[perf-build]: https://nnethercote.github.io/perf-book/build-configuration.html
[perf-heap]: https://nnethercote.github.io/perf-book/heap-allocations.html
[perf-bench]: https://nnethercote.github.io/perf-book/benchmarking.html
[perf-profiling]: https://nnethercote.github.io/perf-book/profiling.html
[perf-inline]: https://nnethercote.github.io/perf-book/inlining.html
[perf-type-sizes]: https://nnethercote.github.io/perf-book/type-sizes.html
[perf-io]: https://nnethercote.github.io/perf-book/io.html
[ms-perf]: https://microsoft.github.io/rust-guidelines/guidelines/performance/index.html
[ms-apps]: https://microsoft.github.io/rust-guidelines/guidelines/apps/index.html
[book-trait-objects]: https://doc.rust-lang.org/book/ch18-02-trait-objects.html
[tokio-task]: https://docs.rs/tokio/latest/tokio/task/index.html
[serde-rawvalue]: https://docs.rs/serde_json/latest/serde_json/value/struct.RawValue.html
[sqlite-faq]: https://www.sqlite.org/faq.html
[sqlite-wal]: https://www.sqlite.org/wal.html
[rusqlite-conn]: https://docs.rs/rusqlite/latest/rusqlite/struct.Connection.html
[std-arch]: https://doc.rust-lang.org/std/arch/index.html
[std-simd]: https://doc.rust-lang.org/std/simd/index.html
[simd-issue]: https://github.com/rust-lang/rust/issues/86656
[rust-1-86]: https://blog.rust-lang.org/2025/04/03/Rust-1.86.0/
[cachepadded]: https://docs.rs/crossbeam-utils/latest/crossbeam_utils/struct.CachePadded.html
[sanitizers]: https://doc.rust-lang.org/beta/unstable-book/compiler-flags/sanitizer.html
[miri]: https://github.com/rust-lang/miri
[bencina-rt]: http://www.rossbencina.com/code/real-time-audio-programming-101-time-waits-for-nothing
[intel-offload]: https://www.intel.com/content/www/us/en/docs/oneapi/programming-guide/2025-0/optimize-offload-performance.html
