//! `casca-tmux`: publish one tmux server to the casca core of a home until
//! the core closes the connection.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(version, about = "The casca tmux plugin")]
struct Args {
    /// The casca home; its core must be running.
    #[arg(long, env = "CASCA_HOME")]
    home: PathBuf,
    /// The tmux server's socket name (`tmux -L`); without it, tmux's default server.
    #[arg(long, short = 'L')]
    socket_name: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let socket = args.home.join(casca_proto::SOCKET_FILE);
    casca_tmux::run(&socket, args.socket_name)
        .await
        .with_context(|| format!("serving the core on {}", socket.display()))
}
