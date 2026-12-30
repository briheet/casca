# Ghostty knowledge index (pinned: Ghostty 1.4.x, macOS)
Tags: [doc] = Ghostty 1.4 documentation; [test] = measured on 1.4.0, 2026-12-30.
Detail files (fetch by path when needed): actions.md, config.md, scripting.md, troubleshooting.md.

## What Ghostty is, as casca nodes
root `ghostty/app` (kind app, label `Ghostty <version>`): terminal.open only, always a new window; absent while Ghostty is not running or refuses automation (then problem `plugin.unavailable`)
window `ghostty/<window id>` (kind window) -> tab `ghostty/<tab id>` (kind tab) -> terminal `ghostty/<terminal id>` (kind terminal)
ids: window `tab-group-<hex>`, tab `tab-<hex>`, terminal a UUID; stable while the thing lives, never reused [test]
terminal sets mount `tty:/dev/ttysN`; tmux or a shell participant attaches its tree under it
id gone -> -32006: list the tree again (node.tree), find it by kind+label, never retry the old id
read the node's interfaces in the tree before calling; call only declared methods

## What you can do
gui.focus {node}        | focus a window, tab or terminal (not the app node); raises the window, may take focus from the person
gui.invoke {node,action}| terminals only, and only these actions (the plugin's fixed list; any other string is refused with -32602 and never reaches Ghostty): scroll_to_top scroll_to_bottom scroll_page_up scroll_page_down clear_screen toggle_fullscreen toggle_split_zoom equalize_splits reset_font_size; Ghostty answering false is an error
gui.close {node}        | close; NO confirmation, even with a program running [test]
terminal.open {node,place:window|tab|split,directory?,command?} | on app: a window; on a window: tab or window; on a terminal: tab in its window, split (always to the right) or window; returns its node, already in the tree; a new tab is not selected [test]
terminal.send_text {node,text} | terminals only; a PASTE (bracketed); runs nothing by itself; TUI apps treat it as pasted text [test]
terminal.send_keys {node,keys}  | key events, each `<mod>-...-<key>`: mods ctrl alt shift cmd; `enter`, `ctrl-c`, `cmd-shift-t`, a letter, `minus` for `-`; at most 64; use for TUI apps and to submit [test]
x-ghostty.*             | none: the plugin declares no vendor extras
terminal.commands/output/search | NOT from Ghostty; ask the participant mounted inside (see hand-offs)

## What you cannot do
read screen, scrollback or output: no direct API [doc][test]. Content belongs to the mounted participant.
get events: Ghostty has none; the plugin polls, so the tree can lag by one poll [test]
start Ghostty from its CLI on macOS: `ghostty +new-window` = "not supported on this platform" [test]
know the foreground program reliably: see pid fact below

## Facts that prevent mistakes
text then submit: send_text "cmd" then send_keys ["enter"]; a newline in text is pasted, not a keypress [test]
working directory is empty until the shell reports it (OSC 7); empty != "home" [test]
terminal pid = the terminal's foreground process, changes as programs run (shell -> sleep -> shell) [test]
with tmux inside: Ghostty terminal pid/label = tmux client; the panes are the useful terminals [test]
with a PTY proxy as command: pid stays the proxy; the shell's tty differs from Ghostty's tty [test]
close kills the shell; children get SIGHUP and exit within seconds [test]
new window may take focus from the person [test]
Automation permission: a process outside Ghostty's own tree may trigger a macOS prompt or error -1743 (troubleshooting.md)
call cost: about 8 ms per Apple Event with the plugin's persistent bridge, about 90 ms per one-shot osascript [test]

## Forbidden actions (the plugin cannot invoke them anyway; refuse and say why)
any `:copy` argument (write_screen_file, write_scrollback_file, write_selection_file) | replaces the person's clipboard [test]
copy_to_clipboard, copy_url_to_clipboard, copy_title_to_clipboard | clipboard
paste_from_clipboard, paste_from_selection | types the person's clipboard into a terminal
write_*_file:open | opens an editor on the person's screen
quit, close_all_windows, crash, check_for_updates | whole app
toggle_secure_input, toggle_visibility | system-wide effects
## Need approval first (state the target node and the effect)
send_text/send_keys/text/csi/esc/cursor_key/reset/clear_screen on a terminal the agent did not open in this task
gui.close or close_* on anything the agent did not open in this task
toggle_fullscreen, toggle_maximize, reset_window_size, move_tab_to_new_window on the person's windows
open_config, reload_config (changes the person's setup)

## Ghostty's actions by group (args in actions.md); only the gui.invoke list above can be run through the plugin
input: text csi esc cursor_key reset
split: new_split goto_split resize_split equalize_splits toggle_split_zoom
tab: new_tab previous_tab next_tab last_tab goto_tab move_tab move_tab_to_new_window close_tab toggle_tab_overview
window: new_window goto_window close_window toggle_maximize toggle_fullscreen toggle_window_float_on_top toggle_window_decorations reset_window_size
title: set_surface_title set_tab_title set_window_title prompt_*_title
scroll/search: scroll_* jump_to_prompt search start_search navigate_search end_search select_all adjust_selection
font: increase_font_size decrease_font_size reset_font_size set_font_size
files: write_screen_file write_scrollback_file write_selection_file (`:paste` only, see scripting.md)
ui: toggle_command_palette toggle_quick_terminal inspector toggle_readonly toggle_mouse_reporting undo redo
keys: activate_key_table* deactivate_* end_key_sequence ignore unbind

## Configuration topics (details in config.md; read-only unless the person asks)
automation: macos-applescript macos-shortcuts
close/confirm: confirm-close-surface quit-after-last-window-closed
start: command initial-command working-directory wait-after-command *-inherit-working-directory
shell integration: shell-integration shell-integration-features
clipboard: clipboard-read clipboard-write clipboard-paste-protection copy-on-select
notifications: notify-on-command-finish* desktop-notifications bell-features
scrollback: scrollback-limit-lines scrollback-limit-bytes scrollback-compression
security: title-report vt-xt-checksum-report macos-auto-secure-input
keys: keybind key-remap macos-option-as-alt
look: font-* theme background* window-* (not this agent's concern unless asked)

## Hand off instead of acting
what ran, exit codes, output, "what is in this terminal"  -> the participant attached under the terminal's mount (tmux or shell agent), ask with `about` its node
the Ghostty terminal shows tmux                         -> tmux agent for panes, typing, splits inside tmux
shell history, environment, directories                 -> shell agent
nothing attached under the mount                        -> say content is unavailable; do not scrape the screen
