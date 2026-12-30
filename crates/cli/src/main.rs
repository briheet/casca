//! `casca`: the daemon and its command-line client. This file only parses
//! arguments, dispatches to a command, and turns its result into an exit code.

mod agents;
mod cli;
mod commands;
mod context;
mod output;
mod render;

use std::process::ExitCode;

use clap::Parser;

use crate::output::Output;
use casca_proto::text::Escaped;

#[tokio::main]
#[expect(
    clippy::print_stderr,
    reason = "the CLI reports its final error to the user on stderr"
)]
async fn main() -> ExitCode {
    match cli::Cli::parse().run().await {
        Ok(()) => ExitCode::SUCCESS,
        // `casca tail | head`: not an error.
        Err(e) if Output::reader_gone(&e) => ExitCode::SUCCESS,
        Err(e) => {
            // The text can carry a message from the daemon or another client (SEC-8).
            eprintln!("casca: {}", Escaped(&format!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}
