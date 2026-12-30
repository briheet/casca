# casca-tmux

Publishes one tmux server's sessions, windows and panes to casca (docs/plugins.md) and serves
`gui@1` and `terminal@1` on them. `casca-tmux --home <casca home> [-L <tmux socket name>]`.

## What it does to the person's tmux

- It connects with one control-mode client: `tmux -N [-L name] -C attach-session -f
  ignore-size,no-output,no-detach-on-destroy`. `-N` means it never starts a server (a plain
  `attach` would start one, reading the user's configuration). It changes no option, binding or
  window size; tests check size, layout, options, key bindings and buffers before and after.
- **Known side effect:** the control client is attached to one session, so tmux counts it in
  that session's `session_attached` (and lists it in `list-clients` with `client_control_mode`
  1). tmux 3.8 has no way for a control client to observe a server without being attached to a
  session (manual, CONTROL MODE, `%exit`: "not attached to any session"). The plugin's own tree
  leaves control clients out. Hooks such as `client-attached` in the user's configuration may
  run for it (not tested).
- `send_text` uses a buffer of its own (`casca-paste-<pid>-<n>`), deleted by the paste.
