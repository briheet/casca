//! The tmux plugin: publishes the sessions, windows and panes of one tmux
//! server under the terminals that show them (docs/plugins.md, mounts) and
//! serves `gui@1` and `terminal@1` on them. Must not know about any
//! terminal emulator: it attaches by tty and stands alone when nothing
//! mounts it.

mod connection;
mod control;
mod keys;
mod plugin;
mod server;
mod snapshot;
mod tmux;
mod tree;

use std::path::Path;
use std::sync::Arc;

use casca_plugin::Runner;

/// The plugin id: the `hello` name and the prefix of every node id.
pub const PLUGIN_ID: &str = "tmux";

/// Serve the tmux server named `tmux_socket` (`-L`; `None`: tmux's default
/// server) to the casca core on `casca_socket`, until the core closes the
/// connection.
pub async fn run(
    casca_socket: &Path,
    tmux_socket: Option<String>,
) -> Result<(), casca_client::Error> {
    let server = Arc::new(server::Server::new(tmux_socket));
    let runner = Runner::new(Arc::new(plugin::TmuxPlugin::new(server.clone())));
    server.use_runner(runner.changes(), runner.emitter());
    let watcher = tokio::spawn(server.watch());
    let result = runner
        .run(casca_socket, PLUGIN_ID.into(), env!("CARGO_PKG_VERSION"))
        .await;
    watcher.abort();
    result
}
