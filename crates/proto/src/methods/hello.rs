//! `hello`: a client introduces itself and registers its capabilities.

use serde::{Deserialize, Serialize};

use super::Method;
use crate::identity::{Capability, ClientKind};
use crate::message::RpcError;
use crate::name::{MAX_NAME_BYTES, Name};

#[derive(Debug)]
pub struct Hello;

impl Method for Hello {
    const NAME: &'static str = "hello";
    type Params = HelloParams;
    type Output = HelloResult;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloParams {
    pub name: Name,
    #[serde(default)]
    pub kind: ClientKind,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
}

/// Most capabilities one client may register.
pub const MAX_CAPABILITIES: usize = 32;
/// Most methods, and most event kinds, one capability may list.
pub const MAX_CAPABILITY_ENTRIES: usize = 128;

impl HelloParams {
    /// Check names and list sizes. Every string here ends up in `status`
    /// output and in event lines read by other clients.
    pub fn validate(&self) -> Result<(), RpcError> {
        let invalid = |what: &str| Err(RpcError::invalid_params(what));
        if !Name::is_valid(self.kind.as_str()) {
            return invalid("kind must be 1-128 characters of [A-Za-z0-9._-]");
        }
        if self.version.len() > MAX_NAME_BYTES || self.version.chars().any(char::is_control) {
            return invalid("version must be at most 128 bytes with no control characters");
        }
        if self.capabilities.len() > MAX_CAPABILITIES {
            return invalid("too many capabilities");
        }
        for capability in &self.capabilities {
            // A method is `<capability>.<name>`, split at the first dot.
            if capability.name.contains('.') {
                return invalid("capability names must be 1-128 characters of [A-Za-z0-9_-]");
            }
            if capability.methods.len() > MAX_CAPABILITY_ENTRIES
                || capability.events.len() > MAX_CAPABILITY_ENTRIES
            {
                return invalid("too many methods or events in a capability");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol_version: u32,
    pub client_id: u64,
}
