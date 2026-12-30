//! The one type for identifiers a peer supplies: client, capability, method
//! and event-kind names, trace ids, payload hashes. Checked when decoded, so
//! nothing longer or stranger than a short ASCII word gets past the edge.
//! Must not know where a name is used.

use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Longest name. Names appear in every event line, so they stay short.
pub const MAX_NAME_BYTES: usize = 128;

/// Non-empty, at most [`MAX_NAME_BYTES`], only ASCII letters, digits, `.`,
/// `_` and `-`: nothing that can break a line, a terminal or a log.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Name(String);

/// A string that is not a [`Name`]. Its message does not repeat the string,
/// which may be huge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidName;

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "names must be 1-{MAX_NAME_BYTES} characters of [A-Za-z0-9._-]"
        )
    }
}

impl std::error::Error for InvalidName {}

impl Name {
    /// Whether `name` would be accepted by [`Name::new`].
    pub fn is_valid(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_NAME_BYTES
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }

    pub fn new(name: impl Into<String>) -> Result<Name, InvalidName> {
        let name = name.into();
        if Self::is_valid(&name) {
            Ok(Name(name))
        } else {
            Err(InvalidName)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for Name {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// Names hash and compare as their text, so maps keyed by `Name` are
/// searched with a `&str`.
impl std::borrow::Borrow<str> for Name {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Name {
    type Error = InvalidName;
    fn try_from(name: String) -> Result<Name, InvalidName> {
        Name::new(name)
    }
}

/// For name literals in code. A string that came from a peer is a `String`
/// and goes through [`TryFrom`] or serde.
impl From<&'static str> for Name {
    fn from(literal: &'static str) -> Name {
        Name::new(literal).expect("a name literal in code is a valid name")
    }
}

impl FromStr for Name {
    type Err = InvalidName;
    fn from_str(name: &str) -> Result<Name, InvalidName> {
        Name::new(name)
    }
}

impl From<Name> for String {
    fn from(name: Name) -> String {
        name.0
    }
}

impl PartialEq<str> for Name {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for Name {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_are_short_ascii_words_checked_when_decoded() {
        assert!(Name::new("window.focused").is_ok() && Name::new("aerospace-adapter_2").is_ok());
        for bad in [
            "",
            "two words",
            "esc\u{1b}[2J",
            "new\nline",
            "ünï",
            &"x".repeat(MAX_NAME_BYTES + 1),
        ] {
            assert_eq!(Name::new(bad), Err(InvalidName), "{bad:?}");
        }
        let huge = json!("y".repeat(400_000));
        let error = serde_json::from_value::<Name>(huge)
            .unwrap_err()
            .to_string();
        assert!(
            error.len() < 200,
            "the error does not echo the input: {} bytes",
            error.len()
        );
        assert_eq!(
            serde_json::to_value(Name::new("a.b").unwrap()).unwrap(),
            json!("a.b")
        );
    }
}
