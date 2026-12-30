# Code review in Casca

Date: 2026-12-30. Applies to every change to `crates/`, whether an AI agent or a human wrote it.

## Files

| File | Contents |
|---|---|
| [checklist.md](checklist.md) | One-page walk-through for a review. Each line points to rule ids. |
| [rust-guidelines.md](rust-guidelines.md) | Line-level rules: API, errors, async, unsafe/FFI, security, persistence, dependencies, testing, logging, docs, AI-written changes. Also the disagreements between sources. |
| [architecture.md](architecture.md) | Structure rules: crate boundaries, modules, seams, traits, how to judge an abstraction, minimal code. Includes the project's architecture decisions. |
| [performance.md](performance.md) | Performance rules: a baseline for all code, plus stricter rules for marked hot paths. |
| [lints.md](lints.md) | Proposed `[workspace.lints]`, `clippy.toml` and profile settings. Not applied yet. |

Rule labels: `[S]` comes from the source, `[S+J]` takes a source principle in a form this project chose, and `[J]` is this project's judgement. Each rule cites its source.

## Who reviews

- The agent that wrote a change does not review it alone (AI-2). Another agent reviews it, and the human makes the merge decision.
- A change that touches any of the following needs explicit approval from the human reviewer:
  - `unsafe` code or `// SAFETY:` comments;
  - file or socket permissions;
  - peer checks (SEC-4, SEC-10);
  - credentials;
  - `Cargo.lock` changes that add crates.

## What the reviewer runs

Run these before reading the diff. Mechanical checks come first and judgement second, as the [rustc-dev-guide LLM review guidance](https://rustc-dev-guide.rust-lang.org/llm-guidance/reviewing.html) recommends for deterministic tools. A failing command is a must-fix finding. Record the exact command and its result in the review.

**Every change:**

```sh
just check        # all of the below, in this order
just fmt-check    # DOC-1
just clippy       # DOC-2 (with lints.md applied)
just test         # TEST-*, DEP-1 (runs with --locked)
just doc          # DOC-3 (broken doc links)
just deny         # DEP-3 (advisories, bans, licenses, sources)
just scan         # UNSAFE-1: unsafe only in the platform crate; then the patterns to read
```

The tools come from the Nix flake: run the recipes as `nix develop -c just <recipe>`, or inside the dev shell.

The second search of `just scan` (`unwrap()`, `unbounded_channel`, `.lines()`, `eprintln!`, `println!`, `let _ =`, `.ok()` outside tests) is a prompt for reading, not a verdict. Each hit is checked against ERR-5, ERR-7, ASYNC-5, SEC-1 and LOG-1.

**Only when the change touches these areas:**

| Change touches | Also run |
|---|---|
| `unsafe` or FFI | `cargo +nightly miri test -p <crate>` (UNSAFE-10); ASan run per TEST-8 |
| a parser of untrusted input | `cargo +nightly fuzz run <target> -- -max_total_time=300` (TEST-6) |
| `Cargo.toml` / `Cargo.lock` | `cargo tree -p <crate> -e normal --depth 1` (ARCH-1); read the lockfile diff (DEP-2, DEP-5) |
| a hot-path module | `just bench` before and after (PERF-H1); check the new row in [docs/benchmarks.md](../benchmarks.md) (PERF-H12) |
| concurrency primitives | ThreadSanitizer per TEST-8 |

`cargo deny` comes with the flake. `cargo fuzz`, Miri and the sanitizers need a nightly toolchain, which the flake does not provide.

## Severity

| Level | Definition | Effect on merge |
|---|---|---|
| **must-fix** | Any of: undefined behaviour or unsoundness; a security weakness; data loss or corruption; a panic, hang, deadlock or unbounded resource use reachable from untrusted input or a misbehaving peer; a wire-protocol break; a failing required command; a broken dependency-direction rule (ARCH-1, ARCH-2). | Blocks merge. |
| **should-fix** | A rule violation that does not meet the must-fix definition, for example a missing test for a non-critical path, a missing doc section, a structural rule, or waste on a non-hot path. | Fixed before merge, unless the author gives a reason in the PR and the human reviewer accepts it. The reason is recorded. |
| **nit** | A small improvement that no rule requires, such as wording in a comment or a clearer name. | Never blocks. The author may ignore it. |

Each rule has a default severity. A reviewer may raise or lower it for one finding, and states why, for example "should-fix raised to must-fix: this path is reachable from the socket". Taste is not a finding at any level. If a reviewer cannot point to a rule or explain what breaks, it is at most a nit.

## How to report a finding

One finding per entry, in this form:

```
[must-fix] crates/core/src/server.rs:243  SEC-1
What breaks: `lines.next_line()` has no length cap. A peer that sends bytes without '\n'
grows the read buffer until the daemon runs out of memory.
Evidence: tokio::io::Lines has no maximum line length (docs.rs); traced from `connection()`.
Fix: read with `read_until` into a reused buffer capped at MAX_FRAME_BYTES, or use
LinesCodec::new_with_max_length; close the connection on overflow.
```

Each entry has:

1. **Severity**, from the table above.
2. **Location**: `path:line`, relative to the repository root. For a structural finding, give the module or file.
3. **Rule id**, for example `ASYNC-6`. If no rule fits but something breaks, write `no-rule` and explain. Repeated `no-rule` findings are a signal to add a rule.
4. **What breaks**: the concrete failure, with the input or sequence of events that causes it. "Not idiomatic" is not a failure.
5. **Evidence**: how the reviewer verified it, either a traced code path or a reproduction. An unverified suspicion is labelled `suspicion:` and cannot be must-fix (AI-3).
6. **Suggested fix**, in one to three lines. Where the fix is not obvious, a code sketch.

The review ends with:

- the list of commands run and their results;
- the count of findings per severity;
- one line saying whether the PR description matches the diff (AI-1).

## Maintaining these rules

- A new rule needs: an id in the next free number of its topic, one imperative sentence, the reason, the source, and the `[S]`/`[S+J]`/`[J]` label.
- Ids are never reused. A removed rule keeps its id, marked `removed`.
- If a rule produces repeated false positives, or no reviewer can check it, change it or remove it. Do not ignore it.
