//! Async client for the casca core. Used by the CLI, tests, and Rust adapters.
//! Must not depend on the core.

mod client;
mod connection;

pub use client::{Client, DEFAULT_REQUEST_TIMEOUT, Error, Inbox, Incoming};
