//! `casca-shell [--home DIR] [--socket PATH]`: run the shell plugin until
//! interrupted or the daemon stops.

use std::path::PathBuf;

use anyhow::{Context, Result};
use casca_plugin::proto::SOCKET_FILE;
use casca_plugin::proto::manifest::SOCKET_ENV;
use clap::Parser;
use tokio::signal::unix::{SignalKind, signal};

#[derive(Debug, Parser)]
#[command(version, about = "casca plugin: what ran in each shell")]
struct Args {
    /// The casca home [default: ~/.casca]. The spool is `<home>/shell/`.
    #[arg(long, env = "CASCA_HOME")]
    home: Option<PathBuf>,
    /// The daemon's socket [default: <home>/casca.sock].
    #[arg(long, env = SOCKET_ENV)]
    socket: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let home = match args.home {
        Some(home) => home,
        None => std::env::home_dir()
            .context("no home directory; give --home")?
            .join(".casca"),
    };
    let socket = args.socket.unwrap_or_else(|| home.join(SOCKET_FILE));
    let mut terminate = signal(SignalKind::terminate())?;
    let stop = async move {
        tokio::select! {
            _signal = tokio::signal::ctrl_c() => {}
            _signal = terminate.recv() => {}
        }
    };
    casca_shell::serve(&home, &socket, stop).await
}
