//! `casca-runtime`: join the core of a casca home as its agent runtime and
//! serve until SIGTERM, SIGINT or the core's end; every agent is stopped
//! before it exits. Agents and plugins it starts run in the nono sandbox;
//! unconfined only when their manifest says so and `--allow-unconfined`
//! is given.

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use casca_proto::Name;
use casca_proto::SOCKET_FILE;
use casca_runtime::{Caps, Choice, Nono, Participant, Supervisor};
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
    /// The nono binary (release 0.84); default: `nono` on PATH.
    #[arg(long, env = "CASCA_NONO")]
    nono: Option<PathBuf>,
    /// Let participants whose manifest marks them `unconfined` run outside
    /// the sandbox. Without it they are refused.
    #[arg(long)]
    allow_unconfined: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let socket = args.home.join(SOCKET_FILE);
    let search: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set: `~/...` in manifests needs it")?;
    let program = match args.nono {
        Some(path) => path,
        None => search
            .iter()
            .map(|dir| dir.join("nono"))
            .find(|path| path.is_file())
            .context("no `nono` on PATH: run from the flake's shell or pass --nono")?,
    };
    let nono = Nono::new(program, user_home, search)
        .await
        .map_err(|e| anyhow!(e))
        .context("the sandbox")?;
    let launch = Choice::new(Box::new(nono), args.allow_unconfined);
    let mut term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut int = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    let (supervisor, reports) =
        Supervisor::new(Box::new(launch), args.home, socket.clone(), Caps::default());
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
