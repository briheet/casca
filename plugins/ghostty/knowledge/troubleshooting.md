# Troubleshooting (Ghostty 1.4, macOS)
symptom | likely cause | what to do | tag
---|---|---|---
call fails -32006 NO_NODE | the window, tab or terminal closed, or the plugin restarted | node.tree, find by kind and label, never retry the old id | casca docs
call fails -32601 | method not declared on that node | read the node's interfaces; pick a node that declares it | casca docs
call fails -32002 | Ghostty plugin disconnected | report cannot_reach; do not retry in a loop | casca docs
tree is stale by a moment | Ghostty has no events; the plugin polls | wait one poll or ask again; do not assume an action failed | [test]
error -1743 / "not authorized to send Apple events" | macOS Automation (TCC) permission denied for the process that scripts Ghostty | stop; report which process needs System Settings > Privacy & Security > Automation > Ghostty; never work around | [doc] TCC; error text not seen in the test
a permission dialog appeared | first scripting of Ghostty by a process outside Ghostty's own process tree | the person decides; report and wait | [doc]; no dialog appeared in the test because the caller ran inside Ghostty [test]
everything AppleScript fails, Ghostty running | `macos-applescript = false` | report it; the person may change config | [doc]
working directory empty | shell has not reported it (no OSC 7: integration off, `zsh -f`, a program running) | say "unknown", do not guess home | [test]
pid looks wrong | it is the foreground process (tmux client, a proxy, a running program), not the shell | use the mounted participant for process questions | [test]
text appeared but did not run | send_text is a paste | send_keys ["enter"] after it | [test]
TUI app inserted pasted text / entered insert mode | bracketed paste into vim etc. | use send_keys for each key; escape first | [test]
paste blocked by a dialog | clipboard-paste-protection with newline in text | send text without newline, then enter as a key | [doc] (not tested)
action returned false | unknown action string, or nothing to act on | check actions.md spelling and arguments | [test]
close took a few seconds to end the program | SIGHUP delivery after close | wait, then check the tree | [test]
a window jumped in front of the person | gui.focus or a new window | say so in the result; avoid focus unless asked | [test]
`ghostty +new-window` fails | not supported on macOS | use terminal.open | [test]
the person's clipboard changed | a `:copy` or copy_* action ran | never use those; report the incident | [test]
