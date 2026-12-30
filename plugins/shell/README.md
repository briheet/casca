# casca-shell

The participant that knows what ran in each shell. One node per live shell session
(`shell/session-<pid>`, kind `shell`, label like `nu in /work: cargo test (exit 101)`),
attached by `tty:<the shell's tty>`, so a terminal or multiplexer pane that mounts that key
shows it; with nothing mounting it, it is listed at the top. It knows nothing about Ghostty
or tmux.

It serves `terminal.commands` (newest first, the running command first; `failed`,
`since_ms`, `limit` at most 50). `open`, `send_text`, `send_keys`, `output` and `search` are
not offered: a shell hook sees command text, not output. Each finished command is one
`shell.command` event in the casca log (payload: node, shell, pid, tty, command, directory,
exit code, duration, start). A failed command is a plain event, never a casca problem.

## Enable it in Nushell

Add one line to your `config.nu` (`$nu.config-path`), with the real path:

```nu
use /path/to/casca/plugins/shell/hooks/casca.nu
```

To remove it, delete that line and start a new shell. The hook appends to
`$env.config.hooks.pre_execution` and `pre_prompt` and replaces nothing. A command typed with
a leading space is not reported. Commands are cut to 4096 characters.

Its manifest (`manifests/shell.json`) grants it `<home>/shell` (the spool) and `pgrep`; under
the runtime's sandbox that is all it gets. Run the plugin with `casca-shell` (`--home`, or `CASCA_HOME`; default `~/.casca`; the socket is
`<home>/casca.sock` unless `--socket` or `CASCA_SOCKET`).

## The report channel

Measured, not guessed (Nushell 0.117, Apple Silicon, in a real interactive shell, average of
200 calls): appending one line to a file costs 14 µs (`pre_execution`) and 59 µs
(`pre_prompt`) per command with casca running; without casca each hook checks one path,
8.8 µs and 10 µs. Spawning even `/usr/bin/true` from a hook costs about 760 µs, so a CLI per
command was rejected. Nushell has no Unix-socket built-in.

So the channel is a spool directory, `<casca home>/shell/`. The plugin creates it once the
daemon has accepted it, and removes it when it stops; its existence is the hooks' sign that
casca runs. Each shell appends to `<pid>.jsonl`, one JSON object per line:

```json
{"v":1,"event":"session","shell":"nu","pid":4242,"tty":"/dev/ttys003","directory":"/work","at_ms":1798639095840}
{"v":1,"event":"start","shell":"nu","pid":4242,"tty":"/dev/ttys003","command":"cargo test","directory":"/work","at_ms":1798639099851}
{"v":1,"event":"end","shell":"nu","pid":4242,"tty":"/dev/ttys003","exit":101,"duration_ms":2500,"at_ms":1798639102351}
```

`shell` is lowercase letters and digits; `tty` is empty or a `/dev/` path; `at_ms` is Unix
milliseconds. An `end` with no `start` before it (the first prompt, an opted-out command) is
ignored. Unknown fields are ignored; another `v` is refused. A line whose `pid` is not its
file's is dropped.

Other shells need only a new hook file in `hooks/` that writes these lines: zsh (`preexec`,
`precmd`, `$?`, `$EPOCHREALTIME`), bash (a `DEBUG` trap or `PS0`, `PROMPT_COMMAND`), fish
(`fish_preexec`, `fish_postexec`, `$status`, `$CMD_DURATION`). None is written yet.

## Bounds

- Per session `MAX_COMMANDS_PER_SESSION` (1000), overall `MAX_COMMANDS` (10 000), at most
  `MAX_SESSIONS` (64) live sessions (`src/history.rs`).
- The spool is read every 100 ms, at most 64 KiB per file per read, lines up to 16 KiB, at
  most 256 files; a file read to its end past 1 MiB is removed and the hook starts a new one
  (`src/spool.rs`). A line appended in the instant between that read and the removal is lost.
- Every second `pgrep -l -x <shell>` (2 s timeout; `pgrep` because the setuid `/bin/ps` cannot
  run in the sandbox) checks the sessions' shells. A session
  goes, with its file, when its pid is gone or runs another command name.

## Known limits

- If casca is killed without stopping the plugin, the spool directory stays and the hooks keep
  appending small lines until the plugin next starts; it then reads them (sessions survive a
  plugin restart) and removes the files of shells that have exited.
- Nushell has no exit hook, so a session ends when the liveness check notices, within about a
  second.
- `knowledge/index.md` and `agent/profile.md` (referenced from `plugin.json`) are not written yet.
