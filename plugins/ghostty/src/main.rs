//! `casca-ghostty [--fake] [socket]`: the Ghostty plugin. The socket
//! defaults to `$CASCA_SOCKET`. `--fake` serves an in-memory Ghostty
//! instead of the real one (the smoke test).

use std::path::PathBuf;
use std::sync::Arc;

use casca_ghostty::{Bridge, FakeGhostty, Ghostty, Helper, POLL_INTERVAL};
use casca_plugin::Runner;
use casca_plugin::proto::manifest::SOCKET_ENV;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut fake = false;
    let mut socket = std::env::var_os(SOCKET_ENV).map(PathBuf::from);
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--fake" => fake = true,
            _ => socket = Some(arg.into()),
        }
    }
    let socket = socket.ok_or("give the daemon's socket path, or set CASCA_SOCKET")?;
    if fake {
        serve(FakeGhostty::default(), socket).await
    } else {
        serve(Helper::ghostty(), socket).await
    }
}

/// Run the plugin on `bridge` until the daemon closes the connection.
async fn serve<B: Bridge>(bridge: B, socket: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let plugin = Arc::new(Ghostty::new(bridge, POLL_INTERVAL));
    let runner = Runner::new(plugin.clone());
    let (changes, emitter) = (runner.changes(), runner.emitter());
    let watcher = tokio::spawn(async move { plugin.watch(changes, emitter).await });
    let served = runner
        .run(&socket, "ghostty".into(), env!("CARGO_PKG_VERSION"))
        .await;
    watcher.abort();
    Ok(served?)
}
