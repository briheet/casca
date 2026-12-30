# Ghostty 1.4 automation surfaces (what the plugin uses underneath)
The agent does not call these directly; it calls gui@1 and terminal@1 on nodes (the plugin declares no x-ghostty methods). This file explains the behaviour behind them.

## AppleScript dictionary (Ghostty.sdef, shipped in the app bundle) [doc][test]
Since 1.3 (then a preview; changed in 1.4). Disable with `macos-applescript = false`.
- application: name, frontmost, front window, version; elements windows, terminals
- window: id, name, selected tab; elements tabs, terminals; commands activate window, close window
- tab: id, name, name override (rw, 1.4), index, selected, focused terminal; elements terminals; commands select tab, close tab
- terminal: id, name, name override (rw, 1.4), working directory, pid (1.4), tty (1.4); commands split, focus, close
- surface configuration: font size, initial working directory, command, initial input, wait after command, environment variables
- commands: new window, new tab [in window], split (direction right/left/down/up) [with configuration] -> each returns the new object
- input: input text (a paste), send key (key name, press/release, modifiers shift/control/option/command; 1.4 accepts character keys), send mouse button/position/scroll
- perform action "<keybind action>" on terminal -> boolean. The plugin calls it only for gui.invoke with one of: scroll_to_top scroll_to_bottom scroll_page_up scroll_page_down clear_screen toggle_fullscreen toggle_split_zoom equalize_splits reset_font_size. It never passes other strings through, so never the file, clipboard or paste actions.
- No reading of screen, scrollback or selection text. No events or notifications.

## Measured behaviour, Ghostty 1.4.0 on macOS 27.2, 2026-12-30 [test]
- ids: window `tab-group-<hex>`, tab `tab-<hex>`, terminal UUID; stable across calls.
- pid is the foreground process of the terminal: login shell, then `sleep` while it ran, then the shell again.
- tty matches what the process inside sees, unless a PTY proxy is the command (then the inner shell has another tty).
- working directory stays empty until the shell emits OSC 7 (zsh -f: empty; Nushell: filled).
- input text into vim switched it to insert mode (bracketed paste). Use send key for TUI programs.
- send key "enter" submits; send key "u" with modifiers "control" works.
- new tab in a window: created, not selected.
- close / close tab with `sleep 300` running: closed with no confirmation; sleep exited a few seconds later (SIGHUP).
- A new window appeared on screen and probably took focus.
- Latency, median of 9 one-shot osascript calls: read 4 properties 125 ms, input text 92 ms, send key 83 ms, perform action 88 ms, focus 83 ms, new tab 182 ms, split 105 ms, close about 80-100 ms.
- Latency through one persistent `osascript -l JavaScript` process: about 8.3 ms per Apple Event; a full poll of 5 bulk properties over all terminals 43.5 ms.
- Ghostty launches its command on macOS as `login -flp <user> /bin/bash --noprofile --norc -c exec -l <command>`.

## Reading content: the file actions [doc][test]
- write_screen_file / write_scrollback_file / write_selection_file write `$TMPDIR/<random>/screen.txt|history.txt|selection.txt`.
- scrollback = lines above the visible screen only; screen = what the test showed as the whole buffer (3007 lines incl. history).
- The caller learns the path only by: `:paste` (types the path into the terminal: needs a prompt, is input), `:copy` (clipboard: forbidden), `:open` (opens an editor: forbidden), or scanning `$TMPDIR` for files newer than a marker (racy; plugin-side only).
- Files are not removed when the terminal closes; the plugin must delete them.
- The plugin does not use them. Conclusion: not a content interface for the agent. Content comes from the participant mounted in the terminal.

## App Intents / Shortcuts [doc][test]
Intents in 1.4.0: CloseTerminal, CommandPalette, FocusTerminal, GetTerminalDetails, InputText, KeyEvent, Keybind, MouseButton, MousePos, MouseScroll, NewTerminal (tab, window, split:left/right/up/down), QuickTerminal.
GetTerminalDetails can return title, workingDirectory, allContents, selectedText, visibleText. Gated by `macos-shortcuts` (default `ask`). Needs a Shortcut the person builds; not tested; not used by the plugin.

## CLI on macOS [test]
Helpers only: +version +help +list-fonts +list-keybinds +list-themes +list-colors +list-actions +ssh +ssh-cache +edit-config +show-config +explain-config +validate-config +show-face +crash-report +boo.
`+new-window`: "not supported on this platform". +new-tab and +toggle-quick-terminal are GTK-only [doc].

## Shell integration as seen from Ghostty [doc][test]
- Ghostty injects for bash, elvish, fish, nushell, zsh by the command's basename [doc]. For Nushell it only wraps sudo and ssh; Nushell emits its own marks [test].
- Nushell 0.117 defaults emit OSC 133 A, B, C, D;<exit>, 133;P, OSC 7, OSC 2; no command text [test].
- At a prompt, shell integration lets close skip confirmation [doc].
- Command text, exit code, duration: Nushell hooks (pre_execution: `commandline`; pre_prompt: LAST_EXIT_CODE, CMD_DURATION_MS) [test]. That is the shell participant's business.

## tmux inside Ghostty [test]
Ghostty terminal pid = tmux client, tty = tmux client tty; each tmux pane has its own tty. Ghostty sees one terminal per tmux client; panes are the tmux participant's nodes.
