//! The agent runtime: the participant (`runtime@1`) that starts agent
//! processes from their manifests, watches them, enforces their limits and
//! stops them, and reports all of it as events (docs/agents.md, section 4).
//! It is the only thing that starts and stops agents. Must not know the
//! core's internals: it speaks only the protocol.

mod group;
mod launch;
mod output;
mod participant;
mod process;
mod supervisor;
mod usage;
mod watchdog;

pub use launch::{Direct, Launch};
pub use output::LOG_DIR;
pub use participant::Participant;
pub use process::WORK_DIR;
pub use supervisor::{Caps, GRACE, MAX_AGENTS, MAX_LOG_BYTES, Report, START_TIMEOUT, Supervisor};
