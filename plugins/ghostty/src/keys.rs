//! Key names as callers give them (`enter`, `ctrl-c`, `cmd-shift-t`) and
//! as Ghostty's `send key` takes them: a key and comma-separated modifiers.
//! Must not know how keys are sent.

/// Most keys one `send_keys` call may send.
pub const MAX_KEYS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub key: String,
    pub modifiers: String,
}

impl Key {
    /// `<modifier>-...-<key>`; `minus` is the `-` key.
    pub fn parse(name: &str) -> Result<Key, String> {
        let mut parts: Vec<&str> = name.split('-').collect();
        let key = parts.pop().filter(|k| !k.is_empty());
        let Some(key) = key else {
            return Err(format!("key `{name}` names no key"));
        };
        let mut modifiers = Vec::new();
        for part in parts {
            let modifier = match part {
                "ctrl" | "control" => "control",
                "shift" => "shift",
                "alt" | "opt" | "option" => "option",
                "cmd" | "command" | "super" => "command",
                other => return Err(format!("key `{name}`: unknown modifier `{other}`")),
            };
            modifiers.push(modifier);
        }
        let key = if key == "minus" { "-" } else { key };
        Ok(Key {
            key: key.into(),
            modifiers: modifiers.join(","),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_parse_into_key_and_modifiers() {
        let key = |s| Key::parse(s).map(|k| (k.key, k.modifiers));
        assert_eq!(key("enter"), Ok(("enter".into(), String::new())));
        assert_eq!(key("ctrl-c"), Ok(("c".into(), "control".into())));
        assert_eq!(key("cmd-shift-t"), Ok(("t".into(), "command,shift".into())));
        assert_eq!(key("ctrl-minus"), Ok(("-".into(), "control".into())));
        assert!(key("hyper-x").is_err());
        assert!(key("ctrl-").is_err());
    }
}
