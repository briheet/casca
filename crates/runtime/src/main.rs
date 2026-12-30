//! `casca-runtime`: join the core of a casca home as its agent runtime and
//! serve until SIGTERM, SIGINT or the core's end; every agent is stopped
//! before it exits.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use casca_proto::Name;
use casca_proto::SOCKET_FILE;
use casca_runtime::{Caps, Direct, Participant, Supervisor};
use clap::Parser;
use tokio::signal::unix::{SignalKind, signal};

#[derive(Debug, Parser)]
#[command(version, about = "The casca agent runtime")]
struct Args {
    /// The casca home; its core must be running.
    #[arg(long, env = "CASCA_HOME")]
    home: PathBuf,
    /// The name of the runtime's manifest in `<home>/manifests/`.
    #[arg(long, default_value = "runtime")]
    name: Name,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let socket = args.home.join(SOCKET_FILE);
    let mut term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut int = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    let (supervisor, reports) =
        Supervisor::new(Box::new(Direct), args.home, socket.clone(), Caps::default());
    let shutdown = async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    };
    Participant::run(&socket, args.name, supervisor, reports, shutdown)
        .await
        .with_context(|| format!("serving the core on {}", socket.display()))
}
