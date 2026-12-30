//! casca-shell: the participant that knows what ran in each shell. Shell
//! hooks (hooks/casca.nu) append report lines to the spool; this plugin
//! turns them into one node per live session, attached by its tty, with a
//! bounded command history served as `terminal.commands`. See README.md.

pub mod alive;
pub mod history;
pub mod plugin;
pub mod report;
pub mod spool;
pub mod watch;

use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, anyhow};
use casca_plugin::Runner;

use crate::plugin::{PLUGIN_ID, Shell};
use crate::spool::Spool;
use crate::watch::Watcher;

/// Join the daemon on `socket` as plugin `shell`, then create the spool in
/// `home` and serve until `stop` resolves or the daemon goes away. The
/// spool is created only once the daemon has accepted this plugin (a
/// second instance is refused and leaves the first one's spool alone),
/// and removed on the way out, so the hooks go quiet.
pub async fn serve(home: &Path, socket: &Path, stop: impl Future<Output = ()>) -> Result<()> {
    let shell = Arc::new(Shell::default());
    let runner = Runner::new(shell.clone());
    let (changes, emitter) = (runner.changes(), runner.emitter());
    let socket = socket.to_owned();
    let mut running = tokio::spawn(async move {
        runner
            .run(&socket, PLUGIN_ID.into(), env!("CARGO_PKG_VERSION"))
            .await
    });
    if !changes.publish().await {
        let why = match (&mut running).await {
            Ok(Err(e)) => anyhow!(e),
            Ok(Ok(())) => anyhow!("the daemon closed the connection"),
            Err(e) => anyhow!(e),
        };
        return Err(why.context("joining the daemon"));
    }
    let home = home.to_owned();
    let spool = tokio::task::spawn_blocking(move || Spool::create(&home))
        .await?
        .context("creating the spool")?;
    let spool = Arc::new(Mutex::new(spool));
    let watcher = Watcher::new(shell, spool.clone(), changes, emitter);
    let mut watching = tokio::spawn(watcher.run());
    let outcome = tokio::select! {
        ran = &mut running => ran.map_err(anyhow::Error::from).and_then(|r| r.map_err(anyhow::Error::from)),
        watched = &mut watching => match watched {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(anyhow!(e).context("reading the spool")),
            Err(e) => Err(anyhow!(e)),
        },
        () = stop => Ok(()),
    };
    running.abort();
    watching.abort();
    // Shutdown path. Already gone is fine.
    let _ = tokio::task::spawn_blocking(move || {
        spool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove()
    })
    .await;
    outcome
}
