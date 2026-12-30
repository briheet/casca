//! The Ghostty plugin: publishes Ghostty's windows, tabs and terminals as
//! nodes and serves `gui@1` and `terminal@1` on them (docs/plugins.md).
//! `bridge` is the seam to Ghostty; `helper` is the real side of it,
//! `fake` an in-memory one for tests.

pub mod bridge;
pub mod fake;
pub mod helper;
pub mod keys;
pub mod plugin;
pub mod snapshot;

pub use bridge::{Bridge, BridgeError, Request};
pub use fake::FakeGhostty;
pub use helper::Helper;
pub use plugin::{Ghostty, POLL_INTERVAL};
