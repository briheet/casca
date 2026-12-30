//! The command-line grammar: global options and the list of subcommands, and
//! the one place that dispatches to a subcommand. Must not contain command
//! logic; each subcommand's arguments and behaviour live in `commands`.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::commands::{
    Call, Daemon, Doctor, Emit, Problems, Run, Search, Show, Status, Tail, Trace,
};
use crate::context::Context;

#[derive(Parser)]
#[command(name = "casca", version, about = "Casca core daemon and CLI")]
pub(crate) struct Cli {
    /// Directory holding the socket and the event log [default: ~/.casca]
    #[arg(long, env = "CASCA_HOME", global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the core daemon in the foreground
    Daemon(Daemon),
    /// Show daemon status and connected clients
    Status(Status),
    /// Append an event to the log
    Emit(Emit),
    /// Print recent events, then follow live ones
    Tail(Tail),
    /// Print one event and its payload
    Show(Show),
    /// Call any method through the bus and print the result
    Call(Call),
    /// List what went wrong, most recent first
    Problems(Problems),
    /// Show one trace as a tree, with its status and first error
    Trace(Trace),
    /// Find the newest events with these words
    Search(Search),
    /// Check the home, the daemon and the database; prints a fix for each failure
    Doctor(Doctor),
}

impl Cli {
    pub(crate) async fn run(self) -> Result<()> {
        let ctx = Context::resolve(self.home)?;
        match self.command {
            Command::Daemon(command) => command.run(&ctx).await,
            Command::Status(command) => command.run(&ctx).await,
            Command::Emit(command) => command.run(&ctx).await,
            Command::Tail(command) => command.run(&ctx).await,
            Command::Show(command) => command.run(&ctx).await,
            Command::Call(command) => command.run(&ctx).await,
            Command::Problems(command) => command.run(&ctx).await,
            Command::Trace(command) => command.run(&ctx).await,
            Command::Search(command) => command.run(&ctx).await,
            Command::Doctor(command) => command.run(&ctx).await,
        }
    }
}
