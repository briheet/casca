//! The agent runtime: the participant (`runtime@1`) that starts agent
//! processes from their manifests, watches them, enforces their limits and
//! stops them, and reports all of it as events (docs/agents.md, section 4).
//! It is the only thing that starts and stops agents. Must not know the
//! core's internals: it speaks only the protocol.

mod choice;
mod group;
mod launch;
mod output;
mod participant;
mod process;
mod sandbox;
mod supervisor;
mod usage;
mod watchdog;

pub use choice::Choice;
pub use launch::{Denial, Direct, Findings, Launch, Launcher, Prepared, Start};
pub use output::LOG_DIR;
pub use participant::Participant;
pub use process::{HOME_ENV, WORK_DIR};
pub use sandbox::{
    MAX_DENIALS, NONO_VERSION, Nono, OWN_MANIFEST, POLICY_FILE, SANDBOX_DIR, STATE_DIR,
    UID_PLACEHOLDER,
};
pub use supervisor::{
    Caps, DENIED_EVENT, Detail, GRACE, MAX_AGENTS, MAX_LOG_BYTES, Report, START_TIMEOUT, Supervisor,
};
