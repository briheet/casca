//! The seam between the plugin and Ghostty: the requests the plugin makes,
//! how they fail, and the `Bridge` trait that the real helper process and
//! the fake Ghostty of the tests implement. Must not know how a request
//! reaches Ghostty.

use std::fmt;
use std::future::Future;

use casca_plugin::proto::methods::terminal::Place;
use casca_plugin::proto::{RpcError, codes};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Something in Ghostty that a request acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Window,
    Tab,
    Terminal,
}

/// A window, tab or terminal by its Ghostty id, with the id of the window
/// it is in (its own for a window).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element {
    pub kind: Kind,
    pub id: String,
    pub window: String,
}

/// One request to Ghostty; each answers one JSON value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request {
    /// Every window, tab and terminal: a `Snapshot`.
    Snapshot,
    /// A new terminal: a window, a tab in `window`, or a split of
    /// `terminal`. Answers the new terminal's id.
    Open {
        place: Place,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    Focus(Element),
    Close(Element),
    /// Text as if pasted.
    Input {
        terminal: String,
        text: String,
    },
    /// One key event; `modifiers` comma-separated (`control,shift`).
    Key {
        terminal: String,
        key: String,
        modifiers: String,
    },
    /// A Ghostty action string; answers whether it was performed.
    Action {
        terminal: String,
        action: String,
    },
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    NotRunning,
    /// macOS refused this process automation of Ghostty.
    Denied(String),
    /// The window, tab or terminal no longer exists.
    Gone,
    /// No answer within the helper's timeout.
    Timeout,
    /// The helper failed, exited, or answered something unreadable.
    Failed(String),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BridgeError::NotRunning => f.write_str("Ghostty is not running"),
            BridgeError::Denied(why) => write!(
                f,
                "macOS refused automation of Ghostty (System Settings > Privacy & Security > Automation): {why}"
            ),
            BridgeError::Gone => f.write_str("it is no longer in Ghostty"),
            BridgeError::Timeout => f.write_str("Ghostty did not answer in time"),
            BridgeError::Failed(why) => write!(f, "the Ghostty helper failed: {why}"),
        }
    }
}

impl BridgeError {
    /// The error a call on `node` answers.
    pub fn refusal(&self, node: &str) -> RpcError {
        let code = match self {
            BridgeError::NotRunning | BridgeError::Gone => codes::NO_NODE,
            BridgeError::Denied(_) => codes::NOT_ALLOWED,
            BridgeError::Timeout => codes::CALL_TIMEOUT,
            BridgeError::Failed(_) => codes::INTERNAL_ERROR,
        };
        let hint = if code == codes::NO_NODE {
            "; list the tree again"
        } else {
            ""
        };
        RpcError::new(code, format!("ghostty/{node}: {self}{hint}"))
    }
}

/// A way to reach Ghostty. Requests may be made concurrently.
pub trait Bridge: Send + Sync + 'static {
    fn call(&self, request: Request) -> impl Future<Output = Result<Value, BridgeError>> + Send;
}
