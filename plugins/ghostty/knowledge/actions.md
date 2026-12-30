# Ghostty 1.4 keybind actions
Through the plugin, gui.invoke runs only: scroll_to_top scroll_to_bottom scroll_page_up scroll_page_down clear_screen toggle_fullscreen toggle_split_zoom equalize_splits reset_font_size. The rest is reference, to explain Ghostty.
Source: `ghostty +list-actions --docs` of Ghostty 1.4.0 and https://ghostty.org/docs/config/keybind/reference [doc], unless tagged [test].
Form: `name` or `name:argument`. The action runs on the terminal named in the call; "current" in Ghostty's wording means that terminal.
Class: safe = act inside the app on a node this task opened, or a visual change; approve = needs approval on the person's nodes; never = forbidden.

name | what [doc] | args [doc] | class
---|---|---|---
ignore | ignore the key combination | - | n/a (keybind only)
unbind | remove a binding | - | n/a (keybind only)
csi | send a CSI sequence | sequence without `ESC [`, e.g. `csi:0m` | approve
esc | send an ESC sequence | sequence | approve
text | send text (Zig string literal syntax; not validated, errors only in logs) | text | approve
cursor_key | send data depending on cursor key mode | - | approve
reset | reset the terminal | - | approve
copy_to_clipboard | copy selection | plain, vt, html, mixed (default) | never
paste_from_clipboard | paste the clipboard | - | never
paste_from_selection | paste the selection clipboard | - | never
copy_url_to_clipboard | copy URL under cursor | - | never
copy_title_to_clipboard | copy terminal title | - | never
increase_font_size / decrease_font_size | change font size by points | number | safe
reset_font_size | back to configured size | - | safe
set_font_size | set size in points | number, e.g. `set_font_size:13` (returned true [test]) | safe
search | start a search for text | text | safe
search_selection | search for the selection | - | safe
navigate_search | move through results | direction | safe
start_search / end_search | open / close search UI | - | safe
clear_screen | clear screen and all scrollback | - | approve (destroys what the person sees)
select_all | select all on screen | - | safe
scroll_to_top / scroll_to_bottom | scroll viewport | - | safe (scroll_to_bottom returned true [test])
scroll_to_selection | scroll to selection | - | safe
scroll_to_row | scroll to absolute row | row, 0 = first | safe
scroll_page_up / scroll_page_down | one page | - | safe
scroll_page_fractional | fraction of a page | e.g. 0.5, -0.5 | safe
scroll_page_lines | lines | e.g. 3, -10 | safe
adjust_selection | move selection edge | direction or position | safe
jump_to_prompt | viewport by N prompts; needs shell integration | integer, negative = up | safe
write_scrollback_file | write history above the visible screen to a temp file | copy, paste, open | `:paste` approve; `:copy` never; `:open` never
write_screen_file | write the screen to a temp file | copy, paste, open | same as above
write_selection_file | write selection to a temp file; nothing if no selection | copy, paste, open | same as above
new_window / new_tab | open | - | safe (prefer terminal.open: returns the node)
previous_tab / next_tab / last_tab | switch tab | - | approve on the person's window
goto_tab | tab by index from 1; too high = last | index | approve on the person's window
move_tab | relative offset, wraps | e.g. 1, -1 | approve
move_tab_to_new_window | move tab out | - | approve
toggle_tab_overview | tab overview | - | approve
prompt_surface_title / prompt_tab_title / prompt_window_title | pop-up to rename | - | approve (opens a dialog)
set_surface_title / set_tab_title / set_window_title | set title; empty clears override | text | safe on own nodes
new_split | new split | right, down, left, up, auto | safe (prefer terminal.open place split)
goto_split | focus split | right, down, left, up, previous, next | approve on the person's window
goto_window | previous / next window | previous, next | approve
toggle_split_zoom | zoom split | - | approve
toggle_readonly | no input reaches the PTY; selection and scroll still work | - | approve
resize_split | resize by pixels | `direction,amount`, e.g. `up,10` | approve on the person's window
equalize_splits | equal sizes | - | approve on the person's window
reset_window_size | default size | - | approve
inspector | terminal inspector | toggle, show, hide | approve
show_gtk_inspector | GTK only | - | n/a on macOS
show_on_screen_keyboard | on-screen keyboard | - | n/a
open_config | open config in an editor | - | approve
reload_config | reload configuration | - | approve
close_surface | close the surface | - | approve unless own node
close_tab | close tabs; may confirm per confirm-close-surface | this (default), other, right | approve unless own; `other`/`right` always approve
close_window | close window and contents | - | approve unless own
close_all_windows | close all | - | never
toggle_maximize / toggle_fullscreen | window state | - | approve
toggle_window_decorations | titlebar etc. | - | approve
toggle_window_float_on_top | always on top | - | approve
toggle_secure_input | macOS secure input | - | never
toggle_mouse_reporting | mouse reporting | - | approve
toggle_command_palette | command palette | - | approve
toggle_quick_terminal | quick terminal | - | approve
toggle_visibility | show or hide all windows | - | never
toggle_background_opacity | opacity | - | approve
check_for_updates | updates | - | never
undo / redo | undo last undoable action | - | approve
end_key_sequence | flush key sequence | - | n/a
activate_key_table / activate_key_table_once | key tables | name | n/a
deactivate_key_table / deactivate_all_key_tables | key tables | - | n/a
quit | quit Ghostty | - | never
crash | crash a thread (debugging) | thread | never

Notes:
- An unknown action string returns false, not an error [test].
- gui.invoke with an action that needs a selection or prompt marks does nothing useful without them [doc].
- gui.invoke passes only the fixed list above to Ghostty, unchanged; other strings are refused (-32602).
