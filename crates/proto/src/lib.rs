//! Casca wire contract: JSON-RPC 2.0, one JSON object per line.
//! Owns every type that crosses the socket. Must not know about I/O, the
//! core's internals, or any client. See docs/protocol.md.

mod event;
mod frame;
mod identity;
mod message;
mod meta;
pub mod methods;
mod name;
pub mod text;

pub use event::{Event, Filter};
pub use frame::{LineBuffer, LineTooLong, MAX_LINE_BYTES};
pub use identity::{Capability, ClientInfo, ClientKind};
pub use message::{Message, RpcError, codes};
pub use meta::{META_KEY, Meta};
pub use name::{InvalidName, MAX_NAME_BYTES, Name};

pub const PROTOCOL_VERSION: u32 = 1;
