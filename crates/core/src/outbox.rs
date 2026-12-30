//! A connection's output queues and the one policy for a full queue. Must
//! not know what is being sent or to whom.
//!
//! Two queues, so that one client's event stream cannot crowd out the
//! responses it is owed:
//! - control (responses, forwarded requests): senders never wait.
//!
//! No line over the clients' read cap leaves here (`Frame::write`).
//!   - A response that does not fit means the client is not reading what it
//!     asked for, so it is disconnected; its pending calls then fail on its
//!     side as "connection closed" instead of a response being lost silently.
//!   - A forwarded request that does not fit is refused and the caller is
//!     told the provider is busy. The provider is not disconnected: the
//!     burst is the callers' doing, not its own.
//! - stream (event notifications): the sender waits. Only a connection's own
//!   follow-up tasks use it, and a waiting subscription falls back on the
//!   event log's catch-up.

use std::sync::Arc;

use casca_proto::{MAX_LINE_BYTES, Message, RpcError, codes};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, mpsc};

/// Responses and forwarded requests queued per connection. A client this far
/// behind on reading is treated as stalled.
const CONTROL_CAPACITY: usize = 256;
/// Event notifications queued per connection before its subscriptions wait.
const STREAM_CAPACITY: usize = 256;

/// One queued line: a message the write loop encodes, or bytes encoded once
/// and shared by several connections.
#[derive(Debug)]
pub(crate) enum Frame {
    Message(Message),
    Encoded(Arc<[u8]>),
}

impl Frame {
    /// Append the line to `out`. No line longer than [`MAX_LINE_BYTES`] (the
    /// cap every client reads with) is ever written: a response that would
    /// be is replaced by a `LIMIT_EXCEEDED` error under the same id; any
    /// other line is dropped and logged (the core bounds what it sends, so
    /// that would be a bug).
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        let start = out.len();
        match self {
            Frame::Message(message) => message.encode(out),
            Frame::Encoded(line) => out.extend_from_slice(line),
        }
        let bytes = out.len() - start - 1;
        if bytes <= MAX_LINE_BYTES {
            return;
        }
        out.truncate(start);
        match self {
            Frame::Message(Message::Response { id, .. }) => {
                let message =
                    format!("response of {bytes} bytes is over the {MAX_LINE_BYTES}-byte line cap");
                Message::Response {
                    id: id.clone(),
                    result: Err(RpcError::new(codes::LIMIT_EXCEEDED, message)),
                }
                .encode(out);
            }
            _ => tracing::error!(
                bytes,
                cap = MAX_LINE_BYTES,
                "dropping an outgoing line over the cap"
            ),
        }
    }
}

/// The sending side. Cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct Outbox {
    control: mpsc::Sender<Frame>,
    stream: mpsc::Sender<Arc<[u8]>>,
    overflow: Arc<Notify>,
}

/// The receiving side, drained by the connection's write loop.
#[derive(Debug)]
pub(crate) struct Outgoing {
    control: mpsc::Receiver<Frame>,
    stream: mpsc::Receiver<Arc<[u8]>>,
}

impl Outbox {
    pub(crate) fn channel() -> (Outbox, Outgoing) {
        let (control, control_rx) = mpsc::channel(CONTROL_CAPACITY);
        let (stream, stream_rx) = mpsc::channel(STREAM_CAPACITY);
        let outbox = Outbox {
            control,
            stream,
            overflow: Arc::default(),
        };
        (
            outbox,
            Outgoing {
                control: control_rx,
                stream: stream_rx,
            },
        )
    }

    /// Queue a response owed to this client, without waiting. `false` if it
    /// was not queued: the connection is gone, or its queue is full, in which
    /// case the connection is told to close (see [`overflowed`](Self::overflowed)).
    pub(crate) fn send(&self, message: Message) -> bool {
        match self.control.try_send(Frame::Message(message)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.overflow.notify_one();
                false
            }
            Err(TrySendError::Closed(_)) => false,
        }
    }

    /// Queue an encoded request for this client to serve, without waiting.
    /// `false` if its queue is full or the connection is gone; the client is
    /// left alone.
    pub(crate) fn offer(&self, request: Arc<[u8]>) -> bool {
        self.control.try_send(Frame::Encoded(request)).is_ok()
    }

    /// Queue an encoded notification, waiting for space. `false` if the
    /// connection is gone.
    pub(crate) async fn stream(&self, line: Arc<[u8]>) -> bool {
        self.stream.send(line).await.is_ok()
    }

    /// Resolves once a `send` has found the control queue full.
    pub(crate) async fn overflowed(&self) {
        self.overflow.notified().await;
    }
}

impl Outgoing {
    /// The next frame, control first; `None` once every `Outbox` is dropped.
    pub(crate) async fn next(&mut self) -> Option<Frame> {
        tokio::select! {
            biased;
            Some(frame) = self.control.recv() => Some(frame),
            Some(line) = self.stream.recv() => Some(Frame::Encoded(line)),
            else => None,
        }
    }

    /// A frame that is already queued, control first.
    pub(crate) fn try_next(&mut self) -> Option<Frame> {
        match self.control.try_recv() {
            Ok(frame) => Some(frame),
            Err(_empty_or_closed) => self.stream.try_recv().ok().map(Frame::Encoded),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn response(n: usize) -> Message {
        Message::Response {
            id: json!(n),
            result: Ok(json!(null)),
        }
    }

    #[tokio::test]
    async fn full_control_queue_refuses_and_signals_overflow_without_waiting() {
        let (out, mut outgoing) = Outbox::channel();
        assert!((0..CONTROL_CAPACITY).all(|n| out.send(response(n))));
        assert!(!out.send(response(CONTROL_CAPACITY)));
        tokio::time::timeout(Duration::from_secs(5), out.overflowed())
            .await
            .expect("overflow signalled");
        // An offered request is refused too, without a second signal needed.
        assert!(!out.offer(b"{}\n"[..].into()));
        // Nothing that was accepted is lost.
        let mut drained = 0;
        while outgoing.try_next().is_some() {
            drained += 1;
        }
        assert_eq!(drained, CONTROL_CAPACITY);
    }

    #[tokio::test]
    async fn control_frames_go_out_before_stream_frames() {
        let (out, mut outgoing) = Outbox::channel();
        assert!(out.stream(Arc::from(&b"event\n"[..])).await);
        assert!(out.send(response(1)));
        assert!(matches!(outgoing.next().await, Some(Frame::Message(_))));
        assert!(matches!(outgoing.next().await, Some(Frame::Encoded(_))));
        drop(out);
        assert!(outgoing.next().await.is_none());
    }
}
