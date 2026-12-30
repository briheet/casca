//! The seam between an agent's manifest and the program that runs: which
//! executable and arguments a `run` becomes. Must not know about the
//! environment, process groups or output, which the runtime sets after.

use std::process::Command;

use casca_proto::manifest::Run;

/// How a manifest's `run` becomes a command. The runtime then clears the
/// environment (anything set here is lost), sets the listed variables, the
/// working directory, a new process group and the output.
///
/// Planned second implementations (docs/agents.md, section 4): wrapping the
/// command in the nono sandbox, and adapters for model-backed agents
/// (Claude Code, Codex). Neither is built.
pub trait Launch: Send + Sync + std::fmt::Debug {
    fn command(&self, run: &Run) -> Command;
}

/// The plain executable with its arguments.
#[derive(Debug, Clone, Copy, Default)]
pub struct Direct;

impl Launch for Direct {
    fn command(&self, run: &Run) -> Command {
        let mut command = Command::new(&run.command);
        command.args(&run.args);
        command
    }
}
