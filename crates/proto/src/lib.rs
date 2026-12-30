//! Casca wire contract: JSON-RPC 2.0, one JSON object per line.
//! Owns every type that crosses the socket. Must not know about I/O, the
//! core's internals, or any client. See docs/protocol.md.

mod event;
mod frame;
mod identity;
pub mod manifest;
mod message;
mod meta;
pub mod methods;
mod name;
mod node;
pub mod text;

pub use event::{Event, Filter};
pub use frame::{LineBuffer, LineTooLong, MAX_LINE_BYTES};
pub use identity::{Capability, ClientInfo, ClientKind};
pub use manifest::{Manifest, ManifestKind};
pub use message::{Message, RpcError, codes};
pub use meta::{META_KEY, Meta};
pub use name::{InvalidName, MAX_NAME_BYTES, Name};
pub use node::{
    Effect, Interface, MAX_DEPTH, MAX_INTERFACES, MAX_LABEL_BYTES, MAX_METHODS, MAX_NODES, Node,
    NodeId, Spec, Supported,
};

/// 2: `_meta.from` and `_meta.for` are set by the core; a `hello` name that
/// matches a manifest gets that manifest's standing (docs/agents.md).
/// The socket's file name in the casca home.
pub const SOCKET_FILE: &str = "casca.sock";

pub const PROTOCOL_VERSION: u32 = 2;
