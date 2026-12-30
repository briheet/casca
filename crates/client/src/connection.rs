//! How a `Client` is attached to a byte stream: `Client::connect` and
//! `Client::over`, which start the read and write loops. Framing comes from `casca-proto`; this file only moves bytes.
//! Must not know what the messages mean beyond handing responses to the
//! pending table.

use std::path::Path;
use std::sync::Arc;

use casca_proto::{LineBuffer, Message};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::client::{Client, Inbox, Incoming, Pending};

/// Messages queued for writing before `Client` calls wait. Small: the write
/// loop only falls behind when the daemon stops reading.
const OUT_QUEUE: usize = 64;

/// Incoming requests and notifications queued for the application before the
/// read loop waits. While it waits nothing is read, responses included, so
/// the application must keep draining its [`Inbox`]; the wait is what lets a
/// slow subscriber fall back on the daemon's catch-up instead of losing events.
const INBOX_QUEUE: usize = 1024;

impl Client {
    /// Connect to the core's Unix socket.
    pub async fn connect(path: impl AsRef<Path>) -> std::io::Result<(Client, Inbox)> {
        Ok(Client::over(UnixStream::connect(path).await?))
    }

    /// Speak the protocol over any byte stream: starts the read and write
    /// loops. Also returns the inbox of requests and notifications initiated
    /// by the peer.
    pub fn over<S>(stream: S) -> (Client, Inbox)
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let pending = Arc::new(Pending::new());
        let responses = pending.clone();
        let (mut read, mut write) = tokio::io::split(stream);
        let (out, mut queue) = mpsc::channel::<Message>(OUT_QUEUE);
        let (incoming, inbox) = mpsc::channel(INBOX_QUEUE);

        // Detached: ends when every `Client` (sender) is dropped or a write fails.
        tokio::spawn(async move {
            let mut line = Vec::new();
            while let Some(message) = queue.recv().await {
                line.clear();
                message.encode(&mut line);
                if write.write_all(&line).await.is_err() {
                    break;
                }
            }
            // A failed shutdown means the peer is already gone; nothing to do.
            let _ = write.shutdown().await;
        });

        // Detached: ends when the peer closes the stream (which the daemon does
        // after our write side shuts down), on a read error, or on an oversize line.
        tokio::spawn(async move {
            let mut lines = LineBuffer::new();
            'stream: while let Ok(1..) = read.read_buf(lines.spare()).await {
                loop {
                    let incoming_message = match lines.next_message() {
                        Ok(Some(Ok(Message::Response { id, result }))) => {
                            responses.resolve(&id, result);
                            continue;
                        }
                        Ok(Some(Ok(Message::Request { id, method, params }))) => {
                            Incoming::Request {
                                id,
                                method,
                                params: params.unwrap_or(Value::Null),
                            }
                        }
                        Ok(Some(Ok(Message::Notification { method, params }))) => {
                            Incoming::Notification {
                                method,
                                params: params.unwrap_or(Value::Null),
                            }
                        }
                        // A line the daemon should never send; skip it.
                        Ok(Some(Err(_malformed))) => continue,
                        Ok(None) => break,
                        Err(_too_long) => break 'stream,
                    };
                    // A send error means the application dropped its inbox: it no
                    // longer wants incoming messages, but responses must keep flowing.
                    let _ = incoming.send(incoming_message).await;
                }
            }
            responses.close();
        });

        (Client::new(out, pending), Inbox(inbox))
    }
}
