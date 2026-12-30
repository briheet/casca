//! Where the daemon lives and how to reach it: home resolution and the
//! client connection. Must not know about individual commands.

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use casca_client::{Client, Inbox};
use casca_proto::ClientKind;

pub(crate) struct Context {
    pub(crate) home: PathBuf,
}

impl Context {
    /// `--home` / `CASCA_HOME` if given, else `~/.casca`.
    pub(crate) fn resolve(home: Option<PathBuf>) -> Result<Context> {
        let home = match home {
            Some(home) => home,
            None => {
                PathBuf::from(std::env::var_os("HOME").context("HOME is not set; pass --home")?)
                    .join(".casca")
            }
        };
        Ok(Context { home })
    }

    /// Connect to the running daemon and introduce ourselves.
    pub(crate) async fn connect(&self) -> Result<(Client, Inbox)> {
        let socket = self.home.join(casca_core::SOCKET_FILE);
        let (client, incoming) = Client::connect(&socket).await.map_err(|e| {
            anyhow!(
                "daemon is not running (cannot connect to {}: {e}); start it with `casca daemon`",
                socket.display()
            )
        })?;
        client
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await?;
        Ok((client, incoming))
    }
}
