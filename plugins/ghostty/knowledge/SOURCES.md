# Sources of the Ghostty knowledge pack

Ghostty version: 1.4.0 (stable, Nix build, macOS 27.2, Apple silicon). Pack date: 2026-12-30. Pinned range: >=1.4, <1.5.

## Documentation used [doc]
- https://ghostty.org/docs/features/applescript (read in full)
- https://ghostty.org/docs/install/release-notes/1-4-0 (read in full)
- https://ghostty.org/docs/install/release-notes/1-3-0 (read in full)
- https://ghostty.org/docs/features/shell-integration (read in full)
- https://ghostty.org/docs/config/keybind/reference and https://ghostty.org/docs/config/reference: content taken from the same text shipped in the 1.4.0 binary, via `ghostty +list-actions --docs`, `ghostty +explain-config <key>` and `ghostty +show-config --default` (offline helpers; they do not talk to the running app)
- `Ghostty.app/Contents/Resources/Ghostty.sdef` (scripting dictionary) and `Metadata.appintents/extract.actionsdata` (App Intents) from the 1.4.0 bundle
- https://github.com/ghostty-org/ghostty/issues/12556 (CLI actions on macOS; closed, not planned)

## Measurements used [test]
Hands-on test on 2026-12-30 with a test-only Ghostty window (scripts were kept in the session scratchpad and are not part of this repository): latency of one-shot osascript and of a persistent JXA process, ids and properties, paste vs key semantics, close behaviour, file actions, Nushell marks and hooks, tmux tty relationships, a PTY proxy.

## Regenerating when Ghostty updates
1. Check the version: `ghostty --version`. If outside the pinned range, the plugin's `app.versions` and this pack both need a new version.
2. Re-read: the release notes of every version since 1.4.0; the AppleScript page; the shell integration page.
3. Diff the shipped references against this pack:
   - `sdef "/Applications/<...>/Ghostty.app"` or the bundled Ghostty.sdef -> scripting.md (classes, properties, commands)
   - App Intents `extract.actionsdata` -> scripting.md (intents, TerminalDetail options)
   - `ghostty +list-actions --docs` -> actions.md (new, removed or changed actions and arguments; re-classify safe/approve/never)
   - `ghostty +show-config --default` and `+explain-config` for the keys in config.md -> config.md (defaults, new keys)
   - `ghostty +help` -> scripting.md CLI list
4. Re-measure on a test-only window (never the person's): pid and tty semantics; working directory reporting; input text = paste; send key with characters; close without confirmation; new tab selection; latency (one-shot and persistent); write_*_file paths; whether a content-reading or event API now exists. Any change to these facts changes index.md.
5. Keep index.md under 8 KB and byte-stable within a version (prompt cache); bump the pack only with the plugin version, and have the person approve the new version (docs/plugins.md, Safety).
