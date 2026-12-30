//! Casca core: the event log, the bus that routes calls between clients and
//! in-process services, and the daemon that hosts them. This file is the
//! public surface; everything else is reachable only through it.

mod bridge;
mod connection;
mod crash;
mod daemon;
mod log;
mod manifests;
mod nodes;
mod outbox;
mod problem;
mod registry;
mod router;
mod services;
mod store;
mod tasks;

pub use bridge::LogBridge;
pub use crash::{CRASH_FILE, Crash};
pub use daemon::{DB_FILE, Daemon, MAX_SOCKET_PATH_BYTES, SOCKET_FILE};
pub use store::{Health, Store};
