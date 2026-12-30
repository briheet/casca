//! `status`: what the core is and who is connected to it.

use serde::{Deserialize, Serialize};

use super::Method;
use crate::identity::ClientInfo;

#[derive(Debug)]
pub struct Status;

impl Method for Status {
    const NAME: &'static str = "status";
    /// No params; serialized as absent.
    type Params = ();
    type Output = StatusResult;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusResult {
    pub protocol_version: u32,
    pub uptime_ms: u64,
    pub event_count: u64,
    pub clients: Vec<ClientInfo>,
    /// Absent from daemons older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
}

/// What a daemon binary was built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    pub version: String,
    /// Commit of the source tree, when it was built from a git checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_rev: Option<String>,
    pub rustc: String,
    pub protocol_version: u32,
}

impl std::fmt::Display for Build {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rev = self.git_rev.as_deref().unwrap_or("unknown");
        write!(
            f,
            "casca {} rev {rev} ({}) protocol {}",
            self.version, self.rustc, self.protocol_version
        )
    }
}
