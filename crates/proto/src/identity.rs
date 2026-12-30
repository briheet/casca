//! Who a client is: its kind, its capabilities, and how the core lists it.
//! Must not know how clients are tracked or routed to.

use serde::{Deserialize, Serialize};

use crate::name::Name;

/// On the wire a plain string; values other than the known ones are kept
/// as-is. What a participant may do follows from its kind and, for agents,
/// plugins and the runtime, from its manifest (docs/agents.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ClientKind {
    Adapter,
    Agent,
    Cli,
    Plugin,
    Runtime,
    Other(String),
}

impl ClientKind {
    pub fn as_str(&self) -> &str {
        match self {
            ClientKind::Adapter => "adapter",
            ClientKind::Agent => "agent",
            ClientKind::Cli => "cli",
            ClientKind::Plugin => "plugin",
            ClientKind::Runtime => "runtime",
            ClientKind::Other(other) => other,
        }
    }
}

impl Default for ClientKind {
    fn default() -> Self {
        ClientKind::Other("unknown".into())
    }
}

impl From<String> for ClientKind {
    fn from(kind: String) -> Self {
        match kind.as_str() {
            "adapter" => ClientKind::Adapter,
            "agent" => ClientKind::Agent,
            "cli" => ClientKind::Cli,
            "plugin" => ClientKind::Plugin,
            "runtime" => ClientKind::Runtime,
            _ => ClientKind::Other(kind),
        }
    }
}

impl From<ClientKind> for String {
    fn from(kind: ClientKind) -> Self {
        kind.as_str().to_string()
    }
}

impl std::fmt::Display for ClientKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capability {
    pub name: Name,
    /// Methods served under `<name>.`; empty means "any".
    #[serde(default)]
    pub methods: Vec<Name>,
    /// Event kinds this client may emit (informational).
    #[serde(default)]
    pub events: Vec<Name>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub id: u64,
    pub name: Name,
    pub kind: ClientKind,
    pub version: String,
    pub capabilities: Vec<Capability>,
}

impl ClientInfo {
    /// The name events are attributed to: `<name>#<id>`.
    pub fn actor(&self) -> String {
        format!("{}#{}", self.name, self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kind_is_a_string_on_the_wire_and_tolerates_unknown_values() {
        assert_eq!(
            serde_json::to_value(ClientKind::Adapter).unwrap(),
            json!("adapter")
        );
        assert_eq!(
            serde_json::from_value::<ClientKind>(json!("cli")).unwrap(),
            ClientKind::Cli
        );
        let odd: ClientKind = serde_json::from_value(json!("robot")).unwrap();
        assert_eq!(odd, ClientKind::Other("robot".into()));
        assert_eq!(serde_json::to_value(odd).unwrap(), json!("robot"));
        assert!(serde_json::from_value::<ClientKind>(json!(5)).is_err());
    }
}
