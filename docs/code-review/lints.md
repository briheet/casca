# Proposed lint, format and profile configuration

Date: 2026-12-30. The workspace `Cargo.toml` lints and profiles and `clippy.toml` are in use; there is no `rustfmt.toml`. An earlier version of this line said nothing was applied, which was false. Whether every entry below matches those files was not re-checked in the second review.

Lint names and default levels were checked against the local toolchain (`rustc 1.99.1`, `clippy-driver -W help`) on 2026-12-30.

## How it is wired

The root `Cargo.toml` gets a `[workspace.lints]` table, and each member opts in:

```toml
# crates/*/Cargo.toml
[lints]
workspace = true
```

- Cargo applies these lints only to workspace packages, not to dependencies ([cargo-manifest-lints]). `[workspace.lints]` requires Cargo 1.74 or later ([cargo-workspaces]).
- **Unverified:** I believe a member with `workspace = true` cannot add its own entries to `[lints]` as well. I did not find this stated in the Cargo pages I read. Per-crate stricter settings therefore go in crate-root attributes, for example `#![forbid(unsafe_code)]` in `lib.rs` and `main.rs` (UNSAFE-1).
- `priority = -1` on a group lets single lints listed after it override it ([cargo-manifest-lints]).
- CI runs `cargo clippy --workspace --all-targets -- -D warnings`. Every `warn` below therefore fails CI. `warn` is used rather than `deny` so that local builds still finish while work is in progress.

## `[workspace.lints]`

```toml
[workspace.lints.rust]
# UNSAFE-1. Core crates also put #![forbid(unsafe_code)] at the crate root.
# The platform FFI crate overrides locally with #![expect(unsafe_code, reason = "...")].
unsafe_code = "deny"
# UNSAFE-3. Already warn-by-default in edition 2024; deny makes it a hard error.
unsafe_op_in_unsafe_fn = "deny"
# API-4. Every type has Debug, so it can be logged and asserted on.
missing_debug_implementations = "warn"
# ARCH-11. Catches `pub` items that are not reachable from outside the crate.
unreachable_pub = "warn"
# DOC-3. Public items are documented.
missing_docs = "warn"
# Security: no identifiers that look like other identifiers (homoglyph attacks).
non_ascii_idents = "deny"
# Microsoft M-STATIC-VERIFICATION list; each catches redundant or misleading code.
redundant_lifetimes = "warn"
unused_lifetimes = "warn"
trivial_numeric_casts = "warn"
ambiguous_negative_literals = "warn"
# Idiom group (includes elided_lifetimes_in_paths).
rust_2018_idioms = { level = "warn", priority = -1 }

[workspace.lints.clippy]
# Base: correctness (deny by default), suspicious, style, complexity, perf.
all = { level = "warn", priority = -1 }

# --- errors and panics (ERR-*) ---
unwrap_used = "warn"                     # ERR-7; tests allowed via clippy.toml
get_unwrap = "warn"                      # ERR-7; `.get(i).unwrap()` hides an index panic
panic = "warn"                           # ERR-6; panic! outside tests needs #[expect] + reason
todo = "deny"                            # unfinished code does not merge
unimplemented = "deny"                   # same
dbg_macro = "deny"                       # leftover debugging
unused_result_ok = "warn"                # ERR-5; `.ok()` that drops an error
map_err_ignore = "warn"                  # ERR-5; `map_err(|_| ..)` drops the cause
cast_possible_truncation = "warn"        # ERR-9; `as` that can cut bits
cast_possible_wrap = "warn"              # ERR-9
cast_sign_loss = "warn"                  # ERR-9
checked_conversions = "warn"             # ERR-9; manual range checks -> try_from
indexing_slicing = "warn"                # ERR-9/SEC-1; parsers must not panic on input
string_slice = "warn"                    # byte-index slicing of &str panics off a char boundary
exit = "warn"                            # only main decides the exit code (ARCH-10)

# --- async (ASYNC-*) ---
# await_holding_lock and let_underscore_future are warn by default via `all`.
unused_async = "warn"                    # async fn with no await: misleading, adds a state machine
large_futures = "warn"                   # PERF-H11

# --- unsafe and FFI (UNSAFE-*) ---
undocumented_unsafe_blocks = "deny"      # UNSAFE-2
multiple_unsafe_ops_per_block = "deny"   # UNSAFE-3
unnecessary_safety_comment = "warn"      # SAFETY: comments only where there is unsafe
unnecessary_safety_doc = "warn"
mem_forget = "deny"                      # UNSAFE-11
ptr_as_ptr = "warn"                      # pointer casts via .cast(), which keeps mutability
borrow_as_ptr = "warn"                   # &x as *const _ -> &raw const x
cast_ptr_alignment = "warn"              # casting to a more-aligned pointer type

# --- logging (LOG-1) ---
print_stdout = "warn"                    # the CLI renderer module overrides with #[expect]
print_stderr = "warn"

# --- docs and overrides (DOC-*) ---
missing_errors_doc = "warn"              # DOC-3
missing_panics_doc = "warn"              # DOC-3
allow_attributes = "warn"                # DOC-2: use #[expect] instead of #[allow]
allow_attributes_without_reason = "deny" # DOC-2: every override says why

# --- structure (ARCH-*) ---
mod_module_files = "warn"                # ARCH-9: foo.rs + foo/, not foo/mod.rs
```

Not enabled, with the reason:

| Lint or group | Reason |
|---|---|
| `clippy::pedantic` (whole group) | The Clippy docs advise cherry-picking and warn to "expect to also use `#[allow]` attributes generously" ([clippy-lints]). Microsoft enables the whole group. This proposal cherry-picks; see rust-guidelines.md Disagreements. |
| `clippy::restriction` (whole group) | "It is **not** recommended to enable the whole group" ([clippy-lints]). |
| `clippy::expect_used` | `expect` with an invariant message is allowed (ERR-7). |
| `clippy::arithmetic_side_effects` | Too noisy workspace-wide. Proposed instead as `#![warn(clippy::arithmetic_side_effects)]` at the top of parser and codec modules only (ERR-9). |
| `clippy::let_underscore_must_use` | It would flag every `let _ = tx.send(..)`. ERR-5 asks for a comment instead, which a lint cannot check. |
| `clippy::as_conversions` | The three `cast_*` lints above cover the dangerous cases with less noise. |
| `unused_results` (rustc) | Flags every unused non-`must_use` value. Too noisy. |
| nursery lints | "buggy or need more work" ([clippy-lints]). |

## `clippy.toml`

```toml
# Tests may unwrap, index, print and panic (ERR-7 applies to non-test code).
allow-unwrap-in-tests = true
allow-indexing-slicing-in-tests = true
allow-print-in-tests = true
allow-panic-in-tests = true
# dbg! stays denied in tests (allow-dbg-in-tests defaults to false).

disallowed-methods = [
  { path = "std::env::set_var", reason = "UNSAFE-12: unsound once threads exist" },
  { path = "std::env::remove_var", reason = "UNSAFE-12" },
  { path = "tokio::sync::mpsc::unbounded_channel", reason = "ASYNC-5: use a bounded channel; #[expect] with the bound if truly needed" },
  { path = "tokio::io::AsyncBufReadExt::lines", reason = "SEC-1: no length cap; use a capped reader" },
  { path = "std::thread::sleep", reason = "ASYNC-1: blocks a worker in async code; #[expect] on dedicated threads" },
]
```

- **Unverified:** that `disallowed-methods` matches a trait method path such as `AsyncBufReadExt::lines`. Check the first time it is run.
- The option names and defaults above come from [clippy-config].

## rustfmt

- **No `rustfmt.toml` is proposed.** The Style Guide defines the default style that rustfmt uses (100-character lines, 4-space indent) ([style-guide]). Any non-default setting is taste, and this guide excludes taste.
- **Observation:** the current sources have 63 lines over 100 characters; the longest is 136. Either `cargo fmt` has not been run, or the author is using a wider width. Running `cargo fmt` once will reformat those lines. If the owner wants a wider width, the only setting needed is `max_width = <n>`. That is the owner's choice and has no technical justification here.

## Profile settings

Proposed for the root `Cargo.toml`. These are not lints, but ERR-8 and PERF-11 depend on them.

```toml
[profile.dev]
panic = "abort"            # ERR-8: a task panic stops the daemon. Tests still unwind (Cargo ignores `panic` for tests).

[profile.release]
panic = "abort"            # ERR-8
overflow-checks = true     # ERR-9 backstop: an overflow panics (then aborts) instead of producing a wrong value
lto = "thin"               # PERF-11: usually faster and smaller, at some build-time cost
codegen-units = 1          # PERF-11: same trade-off
debug = "line-tables-only" # line numbers in backtraces and profiles at small cost (PERF-H1)
```

- `overflow-checks = true` in release is project judgement. It favours reliability over speed. If a hot-path benchmark shows a measurable cost, that hot path uses explicit `wrapping_*` or `checked_*` arithmetic. The checks are not turned off globally. ANSSI forbids turning these checks off in development profiles, and turning them on in release is consistent with that ([anssi] DENV-CARGO-OPTS).
- `panic = "abort"`: Cargo ignores this setting for tests, benchmarks, build scripts and proc macros ([cargo-profiles]).
- LTO and `codegen-units` values are from the Perf Book ([perf-build]). The gain was not measured for Casca. Measure it before adopting (PERF-11).
- Not proposed: `target-cpu` (PERF-H5) and a global allocator (PERF-11). Both need a benchmark first.

## Commands this configuration supports

See [README.md](README.md#what-the-reviewer-runs).

[cargo-manifest-lints]: https://doc.rust-lang.org/cargo/reference/manifest.html#the-lints-section
[cargo-workspaces]: https://doc.rust-lang.org/cargo/reference/workspaces.html
[cargo-profiles]: https://doc.rust-lang.org/cargo/reference/profiles.html
[clippy-lints]: https://doc.rust-lang.org/clippy/lints.html
[clippy-config]: https://doc.rust-lang.org/clippy/lint_configuration.html
[style-guide]: https://doc.rust-lang.org/nightly/style-guide/
[perf-build]: https://nnethercote.github.io/perf-book/build-configuration.html
[anssi]: https://anssi-fr.github.io/rust-guide/checklist.html
