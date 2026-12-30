//! The command-line grammar: global options and the list of subcommands, and
//! the one place that dispatches to a subcommand. Must not contain command
//! logic; each subcommand's arguments and behaviour live in `commands`.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::agents::{Agents, Answer, Approvals, Ask, Cancel, Decide, Tasks};
use crate::commands::{
    Call, Daemon, Doctor, Emit, Problems, Run, Search, Show, Status, Tail, Trace, Tree,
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
    /// Show the plugins' node tree (windows, terminals, panes)
    Tree(Tree),
    /// Find the newest events with these words
    Search(Search),
    /// Check the home, the daemon and the database; prints a fix for each failure
    Doctor(Doctor),
    /// List agents: role, what they own, whether connected, open tasks
    Agents(Agents),
    /// List tasks: state, agent, requester, age, usage
    Tasks(Tasks),
    /// Ask an agent, or the agent owning a node, and follow the task
    Ask(Ask),
    /// Answer a task's open question
    Answer(Answer),
    /// Cancel a task
    Cancel(Cancel),
    /// List calls held for approval
    Approvals(Approvals),
    /// Let a held call go on
    Approve(Decide),
    /// Fail a held call
    Deny(Decide),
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
            Command::Tree(command) => command.run(&ctx).await,
            Command::Search(command) => command.run(&ctx).await,
            Command::Doctor(command) => command.run(&ctx).await,
            Command::Agents(command) => command.run(&ctx).await,
            Command::Tasks(command) => command.run(&ctx).await,
            Command::Ask(command) => command.run(&ctx).await,
            Command::Answer(command) => command.run(&ctx).await,
            Command::Cancel(command) => command.run(&ctx).await,
            Command::Approvals(command) => command.run(&ctx).await,
            Command::Approve(command) => command.decide(&ctx, true).await,
            Command::Deny(command) => command.decide(&ctx, false).await,
        }
    }
}
