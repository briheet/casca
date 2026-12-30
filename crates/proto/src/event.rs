//! The event record as seen on the wire, and the filter used to select events.
//! Must not know how events are stored or delivered.

use serde::{Deserialize, Serialize};

use crate::name::Name;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub ts_ms: i64,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<i64>,
    pub actor: String,
    pub kind: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_size: Option<u64>,
}

/// Both fields match by prefix; an absent field matches everything.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_prefix: Option<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<Name>,
}

impl Filter {
    pub fn matches(&self, event: &Event) -> bool {
        self.kind_prefix
            .as_deref()
            .is_none_or(|p| event.kind.starts_with(p))
            && self
                .trace_id
                .as_deref()
                .is_none_or(|p| event.trace_id.starts_with(p))
    }
}
