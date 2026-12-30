//! Key names as casca callers write them (`enter`, `ctrl-c`, `alt-shift-x`,
//! `f5`, `minus`; requests2.md T6) to tmux's (`Enter`, `C-c`, `M-S-x`,
//! `F5`, `-`). Anything else is refused, so nothing but a key reaches
//! `send-keys`. Must not know about panes.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Key(String);

impl Key {
    pub(crate) fn parse(name: &str) -> Result<Key, String> {
        let refuse =
            || format!("{name:?} is not a key: use names like enter, ctrl-c, alt-x, f5, up, minus");
        let mut parts: Vec<&str> = name.split('-').collect();
        let base = parts.pop().filter(|b| !b.is_empty()).ok_or_else(refuse)?;
        let mut key = String::new();
        for modifier in parts {
            key.push_str(match modifier {
                "ctrl" => "C-",
                "alt" | "meta" => "M-",
                "shift" => "S-",
                _ => return Err(refuse()),
            });
        }
        let named = match base {
            "enter" | "return" => "Enter",
            "tab" => "Tab",
            "escape" | "esc" => "Escape",
            "space" => "Space",
            "backspace" => "BSpace",
            "delete" => "DC",
            "insert" => "IC",
            "home" => "Home",
            "end" => "End",
            "pageup" => "PPage",
            "pagedown" => "NPage",
            "up" => "Up",
            "down" => "Down",
            "left" => "Left",
            "right" => "Right",
            "minus" => "-",
            _ => "",
        };
        if !named.is_empty() {
            key.push_str(named);
        } else if let Some(n) = base.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
            if !(1..=12).contains(&n) {
                return Err(refuse());
            }
            key.push_str(&format!("F{n}"));
        } else if base.len() == 1
            && base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
        {
            key.push_str(base);
        } else {
            return Err(refuse());
        }
        Ok(Key(key))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_to_tmux_keys_and_others_are_refused() {
        for (name, tmux) in [
            ("enter", "Enter"),
            ("ctrl-c", "C-c"),
            ("alt-shift-x", "M-S-x"),
            ("f5", "F5"),
            ("pagedown", "NPage"),
            ("minus", "-"),
            ("ctrl-minus", "C--"),
            ("a", "a"),
        ] {
            assert_eq!(Key::parse(name).map(|k| k.0), Ok(tmux.to_owned()), "{name}");
        }
        for bad in [
            "",
            "ctrl-",
            "hyper-a",
            "f13",
            "ls",
            "-",
            "Enter;kill-server",
            "kill-server",
        ] {
            assert!(Key::parse(bad).is_err(), "{bad}");
        }
    }
}
