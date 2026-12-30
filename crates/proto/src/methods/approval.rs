//! `approval.*`: calls the core holds until the person or the operator
//! decides. Every call to a method whose effect is `outward` is held,
//! whoever makes it; it goes on to its provider when allowed, and fails
//! with `DENIED` when denied or when its hold deadline (10 min) passes first.
//! Must not know how held calls are stored.

use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};

use super::Method;
use super::debug::{Format, Rendered};
use crate::node::{Effect, NodeId};
use crate::text::Escaped;

/// How long the core holds an `outward` call for the person before it
/// fails it (`-32008`). A caller waits at least this long plus the call's
/// own deadline before giving up on a held call.
pub const HOLD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

#[derive(Debug)]
pub struct List;
#[derive(Debug)]
pub struct Decide;

impl Method for List {
    const NAME: &'static str = "approval.list";
    type Params = ListParams;
    type Output = Rendered<HeldResult>;
}

impl Method for Decide {
    const NAME: &'static str = "approval.decide";
    type Params = DecideParams;
    type Output = ();
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListParams {
    #[serde(default)]
    pub format: Format,
}

/// A call waiting for a decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub id: u64,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeId>,
    pub effect: Effect,
    /// The caller's actor, and the one at the start of its chain.
    pub caller: String,
    #[serde(rename = "for")]
    pub on_behalf_of: String,
    pub trace_id: String,
    pub waited_ms: u64,
    /// Until the call fails undecided.
    pub left_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldResult {
    pub held: Vec<Held>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideParams {
    pub id: u64,
    pub allow: bool,
    #[serde(default)]
    pub reason: String,
}

/// `approval 3: x-mail.send on mail/inbox (outward) by agent.a#4 for casca#2, 20s left`
impl Display for HeldResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.held.is_empty() {
            f.write_str("no calls held for approval")?;
        }
        let mut newline = "";
        for h in &self.held {
            write!(f, "{newline}approval {}: {}", h.id, Escaped(&h.method))?;
            if let Some(node) = &h.node {
                write!(f, " on {node}")?;
            }
            write!(
                f,
                " ({}) by {} for {}, {}s left; trace {}",
                h.effect.as_str(),
                Escaped(&h.caller),
                Escaped(&h.on_behalf_of),
                h.left_ms / 1000,
                Escaped(&h.trace_id)
            )?;
            newline = "\n";
        }
        Ok(())
    }
}
