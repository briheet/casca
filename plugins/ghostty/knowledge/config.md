# Ghostty 1.4 configuration, the parts this agent needs
Source: `ghostty +explain-config <key>` and `+show-config --default` of 1.4.0; https://ghostty.org/docs/config/reference [doc].
The agent reads configuration only. Changing it is the person's decision (ask; reload_config needs approval).
1.4 has 211 options; look options (font-*, theme, palette, background*, window-* sizing, macos-icon*, gtk-*) are not listed here.

key | default (1.4.0) | meaning [doc]
---|---|---
macos-applescript | true | false disables all AppleScript commands and object lookup
macos-shortcuts | ask | whether Shortcuts may control Ghostty (new terminals, send text, run keybind actions)
confirm-close-surface | true | confirm before closing; `always` even at a prompt; false never. AppleScript close did not confirm [test]
quit-after-last-window-closed | (platform default) | quit when last window closes
command | (SHELL, then passwd entry) | command to run, may contain args; owner's machine sets it explicitly
initial-command | - | like command, first surface only
working-directory | - | directory for the first window; *-inherit-working-directory takes precedence
window-inherit-working-directory, tab-inherit-working-directory, split-inherit-working-directory | true | new surface inherits the focused one's directory
wait-after-command | false | keep the terminal open after the command exits until a key is pressed
shell-integration | detect | auto-inject by command basename; `none` disables
shell-integration-features | cursor,no-sudo,title,no-ssh-env,no-ssh-terminfo,path | comma list; `no-` prefix disables
clipboard-read | ask | OSC 52 reads by programs
clipboard-write | allow | OSC 52 writes by programs
clipboard-write-limit-bytes | 64 MiB (1.4) | cap on OSC 5522/52 writes
clipboard-paste-protection | true | confirm pastes that look unsafe (newlines); can block send_text with newlines behind a dialog (inference, not tested)
copy-on-select | (platform default) | selection copies to clipboard: then select_all touches the clipboard, treat as forbidden if set (inference)
notify-on-command-finish | never | never, unfocused, always (needs shell integration)
notify-on-command-finish-action, notify-on-command-finish-after | - | what and after how long
desktop-notifications | true | programs may post notifications (OSC 9, OSC 777)
bell-features | - | what a bell does
scrollback-limit-lines | unlimited | lines kept, excluding the active screen; an estimate (pages)
scrollback-limit-bytes | 50000000 | bytes, including the active screen
scrollback-compression | - | 1.4: compress scrollback
title-report | false | CSI 21 t title query; security risk
vt-xt-checksum-report | false | DECRQCRA; would let programs read the screen cell by cell
vt-window-resize-allowed | false | programs may resize the window (CSI 8 t)
macos-auto-secure-input | true | secure input at password prompts; key events from scripts may be affected (not tested)
macos-option-as-alt | - | how Option is sent; 1.4 send key respects it [doc]
keybind | many | `trigger=action`; list with `ghostty +list-keybinds`
key-remap | - | remap modifiers

Read the person's effective values with `ghostty +show-config` (the plugin exposes no x-ghostty methods; this needs the shell).
