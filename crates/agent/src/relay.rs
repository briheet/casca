//! `casca-agent mcp <socket>`: what a model CLI starts as its tool server.
//! It only joins stdio to the session's socket, where the adapter serves
//! the tools; it holds no policy and no credentials.

use std::path::Path;

use tokio::net::UnixStream;

/// Copy stdin to the socket and the socket to stdout until either ends.
pub async fn relay(socket: &Path) -> std::io::Result<()> {
    let stream = UnixStream::connect(socket).await?;
    let (mut from, mut to) = stream.into_split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    tokio::select! {
        r = tokio::io::copy(&mut stdin, &mut to) => r.map(drop),
        r = tokio::io::copy(&mut from, &mut stdout) => r.map(drop),
    }
}
