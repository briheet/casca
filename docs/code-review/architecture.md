# Architecture, abstraction and minimal-code rules

Date: 2026-12-30. The rule format and labels are the same as in [rust-guidelines.md](rust-guidelines.md#format): `[S]` comes from the source, `[S+J]` takes a source principle in a form this project chose, and `[J]` is project judgement.

These rules let a reviewer check structure: where code lives, what each part may know, and whether an abstraction pays for itself. Line-level rules are in [rust-guidelines.md](rust-guidelines.md). Performance rules are in [performance.md](performance.md).

## Project decisions

The project owner took these decisions. The rules below enforce them. Where a source disagrees with one, the disagreement is stated in [Conflicts with sources](#conflicts-with-sources).

1. **Crates:** `casca-proto` holds the wire contract only. `casca-client` is the async client library. `casca-plugin` is the plugin kit (docs/plugins.md). `casca-core` is the daemon library. `casca` is the CLI binary.
2. **Dependency direction:** `proto <- client <- cli`, `proto <- client <- plugin` and `proto <- core <- cli`. `core` uses `client` and `plugin` only as dev-dependencies, for tests.
3. **One concern per module, findable by file name.** `main.rs` only parses arguments and dispatches. CLI argument structs, command implementations and rendering are in separate modules. Wire types are separate from framing, and wire types are grouped per method namespace.
4. **Traits mark real seams only:**
   - `Method` ties a protocol method's name to its params type and its result type.
   - `Store` (a concrete type, not a trait) is storage; there is no `EventStore` trait.
   - `Service` is an in-process provider of one method namespace. Future notification, terminal and knowledge components plug in here.
   - `Plugin`, and one trait per standard interface (`Gui`, `Terminal`), in `casca-plugin`: what a plugin author implements. Each has implementations outside this repository (one plugin per app; docs/plugins.md).

   Stream handling is generic over `AsyncRead + AsyncWrite`, not tied to Unix sockets.
5. **A trait needs a plausible second implementation or a testing benefit.** No speculative traits, no "Manager" types, no builders for their own sake.
6. **Module comments and size:** each module has a `//!` comment that says what it owns and what it must not know about. A file past roughly 250 lines is checked for holding two concerns.
7. **Minimal code versus structure.** Structure may add files, but it should not add logic. An abstraction must remove more code or risk than it adds.

---

## Crate boundaries and dependency direction

**ARCH-1** `[J]` must-fix
The crate dependency graph follows decision 2. `casca-proto` depends on no workspace crate. `casca-client` and `casca-core` do not depend on each other in `[dependencies]`. Only `casca` depends on both.
*Check:* read the `[dependencies]` of each `crates/*/Cargo.toml`, or run `cargo tree -p <crate> -e normal --depth 1`.
*Why:* if the dependency direction holds, the wire contract can change without the daemon pulling in client code, and the other way round.
*Source:* project decision; [matklad-workspaces] (flat `crates/`, folder name = crate name)

**ARCH-2** `[S+J]` must-fix
`casca-proto` contains types, constants and pure functions only. It does no I/O and has no `tokio`, no `async`, no `std::fs`, no `std::net` and no global state. Its normal dependencies are `serde` and `serde_json`, or a stated replacement.
*Why:* adapters in any process, and later in other languages, depend on this crate. It must be the contract and nothing else.
*Source:* project decision; [ms-interop] (M-IMPL-IO, "sans IO")

**ARCH-3** `[J]` should-fix
In `casca-proto`, wire types live in one module per method namespace (for example `hello`, `event`, `status`). Framing lives in its own module: turning a byte line into a `Message` and back. Framing does not name any method-specific type, and no namespace module parses lines.
*Why:* adding a method then touches one namespace module, and changing the framing touches one file.
*Source:* project decision

**ARCH-4** `[S+J]` should-fix
Code that talks to OS platform APIs (AppKit, Accessibility) lives in its own crate. That crate translates between OS types and Rust types and holds no business logic. `casca-core` sees the platform only through a `Service` or a plain Rust interface.
*Why:* `unsafe` stays in one crate (UNSAFE-1), and core logic can be tested without the OS.
*Source:* [ms-ffi] (M-FFI-TRANSLATES)

**ARCH-5** `[S]` should-fix
Public APIs of `casca-client` and `casca-core` take and return `std` or workspace types where they can. A third-party type in a public signature (a `tokio` channel, a `rusqlite` type, an `anyhow::Error` in a library) needs a stated reason.
*Why:* a leaked type turns that dependency's semver into this crate's API, and callers become coupled to an internal choice.
*Source:* [ms-interop] (M-DONT-LEAK-TYPES)

## Modules and files

**ARCH-6** `[S+J]` should-fix
Each module is named after the one concern it owns, and the concern can be stated in one sentence. No module is named `utils`, `helpers`, `common`, `misc`, `types`, `traits` or `errors`.
*Check:* a reviewer who knows only the concern ("where is the pending-call table?") can find it from the file list alone.
*Why:* catch-all modules collect unrelated code and hide where things are.
*Source:* [ms-ux] (M-BALANCED-MODULES: "Modules named `traits` and `errors` don't help anyone"), [matklad-workspaces] (catch-all `utils`)

**ARCH-7** `[J]` should-fix
Every module file starts with a `//!` comment that states what the module owns and what it must not know about.
```rust
//! Pending routed calls: forward ids, deadlines, cleanup on disconnect.
//! Does not know about sockets, framing or the event store.
```
*Why:* the "must not know" line is a boundary a reviewer can check by reading the module's `use` lines.
*Source:* project decision; [matklad-architecture] (invariants are often "expressed as an absence of something")

**ARCH-8** `[J]` should-fix
A file longer than about 250 lines is checked for two concerns. If its `//!` comment needs "and" to describe the file, or two groups of items share no types, split it. A long file with one concern is not a finding.
*Why:* this is the project's trigger for checking structure. The line count is a prompt to look, not a limit.
*Source:* project decision

**ARCH-9** `[S]` should-fix
A module with children uses `foo.rs` plus `foo/child.rs`, not `foo/mod.rs`. The workspace uses one style throughout.
*Why:* the Book calls `mod.rs` the older style, and many open files named `mod.rs` are hard to tell apart.
*Source:* [book-modules]; lint `clippy::mod_module_files` (see [lints.md](lints.md))

**ARCH-10** `[S+J]` should-fix
`main.rs` only does these things: parse arguments, set up configuration and logging, call one function per subcommand, and turn the returned error into an exit code. Argument structs, command implementations and output rendering are separate modules. A command returns data, and a renderer formats it.
*Why:* `main` cannot be unit-tested. Keeping commands separate from rendering lets tests check the data and not the printed text.
*Source:* [book-ch12] (separation of concerns for binary projects); split into three modules is project decision

**ARCH-11** `[S+J]` should-fix
Items are private by default. Use `pub(crate)` for sharing within a crate. Use `pub` only for items another crate uses, and list every addition to or removal from a crate's `pub` surface in the PR description.
*Check:* the `unreachable_pub` lint ([lints.md](lints.md)).
*Why:* each `pub` item is a promise to other crates, and a reviewer must see each new one.
*Source:* [api-future-proofing] (C-STRUCT-PRIVATE); [ms-ai] (M-SINGLE-ITEM-PATH)

## Seams and I/O

**ARCH-12** `[S+J]` must-fix
Connection handling (framing, reading, writing, dispatch) is generic over `AsyncRead + AsyncWrite + Unpin + Send` or takes split halves of that kind. Only the bind/accept module names `UnixListener` or `UnixStream`. At least one test drives a connection over `tokio::io::duplex`.
*Why:* the same code then serves a socket, a pipe or a test buffer, and it can be tested without the filesystem.
*Source:* project decision; [ms-interop] (M-IMPL-IO), [ms-resilience] (M-MOCKABLE-SYSCALLS)

**ARCH-13** `[S+J]` should-fix
Decisions that need no I/O are plain functions or methods on data, with no `async`, no channels and no locks inside, so they can be unit-tested without a runtime. This covers which provider serves a method, whether a sender is allowed, and what to do on disconnect.
*Why:* routing and policy are where the bugs are. Unit-testing them is cheap only when they are separate from the tasks that run them.
*Source:* [ms-interop] (M-IMPL-IO, "sans IO"); scope is project judgement

**ARCH-14** `[S]` should-fix
Shared mutable state lives in a struct that has the lock as a private field. The struct exposes non-async methods that lock, act and unlock. No guard, `Arc<Mutex<_>>` or `&mut` to the inner state leaves the struct.
*Why:* lock scope is then visible in one place, and ASYNC-2 holds by construction.
*Source:* [tokio-shared-state] ("wrap it in a struct, and lock the mutex only inside non-async methods")

**ARCH-15** `[S]` should-fix
Public APIs do not expose `Arc<T>`, `Box<T>`, `Rc<T>` or `RefCell<T>` unless shared ownership is the point of the API. A shareable service is a cheap-`Clone` handle around a private `Arc<Inner>`.
*Why:* wrappers in signatures make the caller deal with an ownership decision that belongs inside the type.
*Source:* [ms-ux] (M-AVOID-WRAPPERS, M-SERVICES-CLONE)

**ARCH-16** `[S+J]` should-fix
Behaviour lives on the type it belongs to; a free function needs a stated reason for having no owner; conversions and formatting use standard traits; every item in a file matches the module's stated ownership. An associated function that takes no `self` and does not construct or name `Self` counts as a free function (owner decision, second review).
*Why:* a reader can then see from the types and their `impl` blocks what each piece of behaviour belongs to. A file of free functions does not say that.
*Source:* project decision by the owner

## Traits and abstractions

**ABS-1** `[J]` must-fix
A new trait is one of the listed seams (`Method`, `Service`, `Spec`, the `casca-plugin` traits), or its doc comment names one of three things: the second implementation, which exists or is planned in `docs/`; the test it makes possible that a concrete type would not allow; or, for a private trait, the contract that several types in the same crate share (for example the CLI's `Run`, one per command; owner decision, second review).
*Why:* this is decision 5 in a form a reviewer can check. A trait with one implementation and no named reason is indirection with no benefit.
*Source:* project decision; [ms-ux] (M-DI-HIERARCHY)

**ABS-2** `[S]` should-fix
Use the simplest form that works: a concrete type, then a generic parameter, then `dyn Trait`. Use `dyn` only where implementations are chosen at runtime, such as a registry of `Service`s, and hide it behind a named type rather than exposing `Arc<dyn Service>` in signatures. A trait used as `dyn` must be dyn-compatible.
*Why:* each step up costs readability, and `dyn` also costs inlining (see PERF-6).
*Source:* [ms-ux] (M-DI-HIERARCHY), [api-flexibility] (C-OBJECT), [book-trait-objects]

**ABS-3** `[S+J]` should-fix
Each protocol method is one type that implements `Method`, with its name as an associated `const` and its params and result as associated types. The method-name string literal appears exactly once in the workspace.
*Check:* `rg '"event\.query"'` finds one hit.
*Why:* name, params and result cannot drift apart, and client and core cannot disagree on a type.
*Source:* project decision; [api-type-safety] (C-NEWTYPE, static distinctions)

**ABS-4** `[S]` should-fix
A trait holds only the methods that every implementation needs. It has no default method that panics, returns `unimplemented!()` or does nothing for some implementations. A trait not meant to be implemented outside its crate is sealed.
*Why:* a method that some implementations cannot honour is a lie in the contract.
*Source:* [ms-ux] (M-DI-HIERARCHY: "narrow traits"), [api-future-proofing] (C-SEALED)

**ABS-5** `[S]` should-fix
Trait bounds go on `impl` blocks and functions, not on `struct` definitions, unless the struct's fields need them.
*Why:* bounds on a struct are repeated at every use and spread through the code.
*Source:* [api-future-proofing] (C-STRUCT-BOUNDS)

**ABS-6** `[S+J]` should-fix
No type is named `*Manager`, `*Helper`, `*Util`, `*Factory` or `*Processor`. A builder exists only when a type has four or more independent optional settings.
*Why:* these names say nothing about what the type owns. Builders for two fields add a type and a method per field and give nothing back.
*Source:* [ms-universal] (M-WEASEL-WORDS), [ms-ux] (M-INIT-BUILDER: "4 or more arbitrary initialization permutations")

### How to judge an abstraction in review

Use these when a change adds a trait, a generic parameter, a wrapper type, a new module layer or a new crate. Each rule is a question with a yes/no answer. Two or more "no" answers make a should-fix finding: remove the abstraction or justify it in its doc comment.

**ABS-7** `[J]` Does it remove duplication that exists now (at least two real call sites), or isolate a decision that is expected to change? If so, which decision?

**ABS-8** `[J]` Can the author name the second implementation, or the test that needs the seam? (ABS-1)

**ABS-9** `[S+J]` Does it hide the type it wraps? It does not if callers still reach through it (`.inner()`, `Deref` to the wrapped type, re-exported fields), or if its signatures expose the wrapped type. Then it adds a layer without hiding anything.
*Source:* [api-future-proofing] (C-NEWTYPE-HIDE), [api-predictability] (C-DEREF: only smart pointers implement `Deref`)

**ABS-10** `[J]` After the change, is the code at the call sites shorter or easier to check? Count the lines of logic, not the lines of files.

## Minimal code

**MIN-1** `[J]` should-fix
No function, method or type only forwards to another one without adding a check, a conversion, an invariant or a name that callers use. Allowed exceptions: trait impls at a listed seam, and newtypes under API-1 or API-2.
*Why:* a forwarding layer adds a place to read and keep in sync, and gives nothing back.

**MIN-2** `[J]` should-fix
No parameter, configuration option, feature flag, generic parameter or enum variant exists without a current caller that uses it.
*Why:* speculative options are untested paths. They are cheap to add later and expensive to remove.

**MIN-3** `[S+J]` should-fix
Dead code is deleted, not commented out and not hidden by `#[allow(dead_code)]`. A `pub` item that no other crate in the workspace uses, and that is not part of `casca-client`'s or `casca-proto`'s intended API, is made private or removed.
*Check:* `rg 'allow\(dead_code\)'`, and `rg '<item name>'` across `crates/` for each new `pub` item.
*Why:* the `dead_code` lint cannot see cross-crate use of `pub` items, so a reviewer has to look.
*Source:* rustc `dead_code` (warn by default)

**MIN-4** `[J]` should-fix
Do not add a dependency for something `std` provides or that takes about 50 lines or less to write. Examples: `std::sync::LazyLock` or `OnceLock` in place of `lazy_static` or `once_cell`, and `Iterator` methods in place of `itertools` for a single call.
*Why:* each crate is code to audit (DEP-2, DEP-5) and a supply-chain entry point.
*Source:* [openssf-ai] (independently check new dependencies); threshold is project judgement

**MIN-5** `[J]` must-fix for wire or validation logic, otherwise should-fix
The same logic is not written twice. Shared wire logic (framing, message parsing, error codes) lives in `casca-proto` and is used by both client and core. Shared validation lives next to the type it validates.
*Why:* two copies of framing or validation drift apart, and the client and daemon then disagree about what is valid.

## Conflict: less code versus structure

The tension:

- The modularity rules (ARCH-3, ARCH-6, ARCH-8, ARCH-10, ARCH-12) add files and sometimes traits.
- The minimal-code rules (MIN-1, MIN-2, ABS-7 to ABS-10) remove layers.

Tie-break (decision 7):

1. **Splitting a file into modules is allowed when it moves code and adds no logic.** A split that needs new glue code (re-export shims, forwarding functions, conversion types between the halves) suggests the boundary is in the wrong place.
2. **An abstraction must remove more code or risk than it adds.** "Risk" counts: a seam that makes the routing logic testable (ARCH-13), or that keeps `unsafe` out of core (ARCH-4), pays for itself even if it adds lines.
3. If neither 1 nor 2 can be shown, the simpler form wins.

## Conflicts with sources

| Project decision | Source position | How this file resolves it |
|---|---|---|
| A trait for `EventStore` justified by a testing benefit (decision 5) | Microsoft M-DI-HIERARCHY: if the only other implementation is a test double, use an enum with a mock variant, not a trait. | The project decision stands. ABS-1 requires the doc comment to name the second implementation or the test. If the only alternative is an in-memory SQLite database, the same concrete type covers it. In that case the trait needs another reason (for example a planned retention or remote backend). **Owner should confirm.** |
| A trait named `Service` (decision 4) | Microsoft M-WEASEL-WORDS lists `Service` as a weasel word. | ABS-6 exempts the listed seam names. The conflict is noted here. A more specific name (for example `Provider`, which matches the protocol's "provider" term) would satisfy both. **Owner should decide.** |
| Four fixed crates (decision 1) | Microsoft M-SMALLER-CRATES: "if in doubt, split the crate". | The four crates are the current shape. New crates are allowed for independent units (the platform FFI crate in ARCH-4). Splitting `casca-core` further is not required by this guide. |
| Generic over Tokio's `AsyncRead + AsyncWrite` (decision 4) | Microsoft M-IMPL-IO: async code that must work across runtimes should use the `futures` I/O traits. | No conflict in practice. Casca is Tokio-only, so the Tokio traits are correct. |
| `main.rs` only parses and dispatches (decision 3) | The Book also allows "setting up any other configuration" and handling the error in `main`. | ARCH-10 allows those too. |

## Sources

[matklad-workspaces]: https://matklad.github.io/2021/08/22/large-rust-workspaces.html
[matklad-architecture]: https://matklad.github.io/2021/02/06/ARCHITECTURE.md.html
[book-modules]: https://doc.rust-lang.org/book/ch07-05-separating-modules-into-different-files.html
[book-ch12]: https://doc.rust-lang.org/book/ch12-03-improving-error-handling-and-modularity.html
[book-trait-objects]: https://doc.rust-lang.org/book/ch18-02-trait-objects.html
[ms-universal]: https://microsoft.github.io/rust-guidelines/guidelines/universal/index.html
[ms-ux]: https://microsoft.github.io/rust-guidelines/guidelines/libs/ux/index.html
[ms-interop]: https://microsoft.github.io/rust-guidelines/guidelines/libs/interop/index.html
[ms-resilience]: https://microsoft.github.io/rust-guidelines/guidelines/libs/resilience/index.html
[ms-ffi]: https://microsoft.github.io/rust-guidelines/guidelines/ffi/index.html
[ms-ai]: https://microsoft.github.io/rust-guidelines/guidelines/ai/index.html
[api-future-proofing]: https://rust-lang.github.io/api-guidelines/future-proofing.html
[api-flexibility]: https://rust-lang.github.io/api-guidelines/flexibility.html
[api-type-safety]: https://rust-lang.github.io/api-guidelines/type-safety.html
[api-predictability]: https://rust-lang.github.io/api-guidelines/predictability.html
[tokio-shared-state]: https://tokio.rs/tokio/tutorial/shared-state
[openssf-ai]: https://best.openssf.org/Security-Focused-Guide-for-AI-Code-Assistant-Instructions

The API Guidelines items (C-SEALED, C-STRUCT-BOUNDS, C-NEWTYPE-HIDE, C-DEREF, C-OBJECT) were read on the checklist page only, not on their individual pages.
