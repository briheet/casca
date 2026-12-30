//! The public API, its error type, the messages a peer can initiate, and
//! request/response correlation.
//! Must not know about the transport: it only pushes lines to the connection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use casca_proto::methods::Method;
use casca_proto::methods::hello::{Hello, HelloParams, HelloResult};
use casca_proto::{Capability, ClientKind, Message, Name, RpcError};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug)]
pub enum Error {
    /// The peer answered with a JSON-RPC error.
    Rpc(RpcError),
    /// The connection closed before a response arrived.
    Closed,
    /// No response arrived within the client's request timeout.
    Timeout,
    Json(serde_json::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Rpc(e) => e.fmt(f),
            Error::Closed => f.write_str("connection closed"),
            Error::Timeout => f.write_str("request timed out"),
            Error::Json(_) => f.write_str("message does not match the expected json shape"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Json(e) => Some(e),
            // `Rpc` is shown in full by `Display`; `Closed` has no cause.
            Error::Rpc(_) | Error::Closed | Error::Timeout => None,
        }
    }
}

/// A message the peer initiated. Adapters answer a `Request` with
/// [`Client::respond`], echoing `id`.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
}

/// How long [`Client::request`] waits for a response unless changed with
/// [`Client::with_request_timeout`]. Longer than the daemon's own deadline for
/// routed calls (30 s), so that the daemon's timeout error arrives first.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);

/// Requests and notifications initiated by the peer, in arrival order.
#[derive(Debug)]
pub struct Inbox(pub(crate) mpsc::Receiver<Incoming>);

impl Inbox {
    /// The next incoming message; `None` once the connection is closed.
    pub async fn recv(&mut self) -> Option<Incoming> {
        self.0.recv().await
    }
}

type Reply = Result<Value, RpcError>;

/// Requests awaiting a response, by id. `None` once the connection is
/// closed, so that late requests fail instead of hanging.
#[derive(Debug)]
pub(crate) struct Pending(Mutex<Option<HashMap<u64, oneshot::Sender<Reply>>>>);

/// One registered request. Dropping it (response received, timeout, or the
/// caller's future cancelled) removes the entry from the table.
struct Waiter<'a> {
    pending: &'a Pending,
    id: u64,
    reply: oneshot::Receiver<Reply>,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        if let Some(table) = self.pending.lock().as_mut() {
            table.remove(&self.id);
        }
    }
}

impl Pending {
    /// An open table with no request in flight.
    pub(crate) fn new() -> Self {
        Pending(Mutex::new(Some(HashMap::new())))
    }

    fn lock(&self) -> MutexGuard<'_, Option<HashMap<u64, oneshot::Sender<Reply>>>> {
        self.0
            .lock()
            .expect("pending-request mutex poisoned: a thread panicked while holding it")
    }

    fn register(&self, id: u64) -> Result<Waiter<'_>, Error> {
        let (tx, reply) = oneshot::channel();
        self.lock().as_mut().ok_or(Error::Closed)?.insert(id, tx);
        Ok(Waiter {
            pending: self,
            id,
            reply,
        })
    }

    pub(crate) fn resolve(&self, id: &Value, reply: Reply) {
        let waiter = id.as_u64().and_then(|id| self.lock().as_mut()?.remove(&id));
        if let Some(waiter) = waiter {
            // The requester may have timed out or been cancelled meanwhile.
            let _ = waiter.send(reply);
        }
    }

    /// Dropping the senders wakes every waiting request with `Closed`.
    pub(crate) fn close(&self) {
        *self.lock() = None;
    }
}

/// Cheap to clone. The connection closes when every clone is dropped.
#[derive(Debug, Clone)]
pub struct Client {
    out: mpsc::Sender<Message>,
    pending: Arc<Pending>,
    next_id: Arc<AtomicU64>,
    request_timeout: Duration,
}

impl Client {
    /// A client that writes to `out`, with no request in flight.
    pub(crate) fn new(out: mpsc::Sender<Message>, pending: Arc<Pending>) -> Client {
        let next_id = Arc::new(AtomicU64::new(1));
        Client {
            out,
            pending,
            next_id,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    /// The same connection with a different wait limit for responses.
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    async fn send(&self, message: Message) -> Result<(), Error> {
        // The only send error is "receiver dropped": the write loop has ended.
        if self.out.send(message).await.is_err() {
            return Err(Error::Closed);
        }
        Ok(())
    }

    /// Untyped request, for methods not known at compile time. `Value::Null`
    /// params are sent as absent.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, Error> {
        self.request_within(method, params, self.request_timeout)
            .await
    }

    /// `request` with its own timeout instead of the client's: for a call
    /// the core may hold for approval (`casca_proto::methods::approval::HOLD_TIMEOUT`).
    pub async fn request_within(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut waiter = self.pending.register(id)?;
        let params = (!params.is_null()).then_some(params);
        self.send(Message::Request {
            id: id.into(),
            method: method.into(),
            params,
        })
        .await?;
        match tokio::time::timeout(timeout, &mut waiter.reply).await {
            Ok(Ok(result)) => result.map_err(Error::Rpc),
            // The sender was dropped: the connection closed before a response.
            Ok(Err(_dropped)) => Err(Error::Closed),
            Err(_elapsed) => Err(Error::Timeout),
        }
    }

    /// Typed request: `client.call::<Emit>(&params)`.
    pub async fn call<M: Method>(&self, params: &M::Params) -> Result<M::Output, Error> {
        let params = serde_json::to_value(params).map_err(Error::Json)?;
        serde_json::from_value(self.request(M::NAME, params).await?).map_err(Error::Json)
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), Error> {
        let params = (!params.is_null()).then_some(params);
        self.send(Message::Notification {
            method: method.into(),
            params,
        })
        .await
    }

    /// Answer an [`Incoming::Request`].
    pub async fn respond(&self, id: Value, result: Result<Value, RpcError>) -> Result<(), Error> {
        self.send(Message::Response { id, result }).await
    }

    pub async fn hello(
        &self,
        name: Name,
        kind: ClientKind,
        capabilities: Vec<Capability>,
    ) -> Result<HelloResult, Error> {
        let version = env!("CARGO_PKG_VERSION").into();
        self.call::<Hello>(&HelloParams {
            name,
            kind,
            version,
            capabilities,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use casca_proto::LineBuffer;
    use casca_proto::methods::status::Status;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    const LIMIT: Duration = Duration::from_secs(5);

    /// The scripted peer's side of an in-memory pipe.
    struct Peer {
        stream: DuplexStream,
        lines: LineBuffer,
    }

    impl Peer {
        async fn read(&mut self) -> Message {
            loop {
                if let Some(message) = self.lines.next_message().unwrap() {
                    return message.unwrap();
                }
                let read = self.stream.read_buf(self.lines.spare());
                assert_ne!(
                    tokio::time::timeout(LIMIT, read).await.unwrap().unwrap(),
                    0,
                    "client hung up"
                );
            }
        }

        async fn write(&mut self, message: Message) {
            let mut line = Vec::new();
            message.encode(&mut line);
            self.stream.write_all(&line).await.unwrap();
        }
    }

    fn pair() -> (Client, Inbox, Peer) {
        let (ours, theirs) = tokio::io::duplex(4096);
        let (client, inbox) = Client::over(ours);
        (
            client,
            inbox,
            Peer {
                stream: theirs,
                lines: LineBuffer::new(),
            },
        )
    }

    fn pending_count(client: &Client) -> usize {
        client.pending.lock().as_ref().map_or(0, HashMap::len)
    }

    #[tokio::test]
    async fn correlates_responses_and_surfaces_incoming_then_fails_cleanly_on_close() {
        let (client, mut inbox, mut peer) = pair();
        let script = tokio::spawn(async move {
            let Message::Request { id, method, .. } = peer.read().await else {
                panic!("expected a request")
            };
            assert_eq!(method, "status");
            peer.write(Message::Notification {
                method: "event".into(),
                params: Some(json!({"n": 1})),
            })
            .await;
            let status =
                json!({"protocol_version": 1, "uptime_ms": 5, "event_count": 0, "clients": []});
            peer.write(Message::Response {
                id,
                result: Ok(status),
            })
            .await;
            // Read the next request, then hang up without answering it.
            peer.read().await;
        });
        tokio::time::timeout(LIMIT, async {
            assert_eq!(client.call::<Status>(&()).await.unwrap().uptime_ms, 5);
            let event = Incoming::Notification {
                method: "event".into(),
                params: json!({"n": 1}),
            };
            assert_eq!(inbox.recv().await, Some(event));
            assert!(matches!(
                client.request("window.list", Value::Null).await,
                Err(Error::Closed)
            ));
            script.await.unwrap();
            assert!(matches!(
                client.request("status", Value::Null).await,
                Err(Error::Closed)
            ));
            assert_eq!(inbox.recv().await, None);
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_request_times_out_and_leaves_nothing_pending() {
        let (client, _inbox, mut peer) = pair();
        let client = client.with_request_timeout(Duration::from_secs(2));
        let result = client.request("window.list", Value::Null).await;
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert_eq!(pending_count(&client), 0);
        // A late response to the timed-out request is ignored.
        let Message::Request { id, .. } = peer.read().await else {
            panic!("expected a request")
        };
        peer.write(Message::Response {
            id,
            result: Ok(json!(1)),
        })
        .await;
        peer.write(Message::Notification {
            method: "after".into(),
            params: None,
        })
        .await;
        assert_eq!(pending_count(&client), 0);
    }

    #[tokio::test]
    async fn cancelled_request_is_removed_from_the_pending_table() {
        let (client, _inbox, mut peer) = pair();
        let request = tokio::spawn({
            let client = client.clone();
            async move { client.request("window.list", Value::Null).await }
        });
        // The request is on the wire, so it is registered.
        tokio::time::timeout(LIMIT, peer.read()).await.unwrap();
        assert_eq!(pending_count(&client), 1);
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert_eq!(pending_count(&client), 0);
    }

    #[tokio::test]
    async fn oversize_line_from_the_peer_closes_the_connection() {
        let (client, _inbox, mut peer) = pair();
        let flood = tokio::spawn(async move {
            // No newline: the write stops once the client hangs up.
            let _ = peer
                .stream
                .write_all(&vec![b'x'; 2 * casca_proto::MAX_LINE_BYTES])
                .await;
        });
        let result = tokio::time::timeout(LIMIT, client.request("status", Value::Null))
            .await
            .unwrap();
        assert!(matches!(result, Err(Error::Closed)), "{result:?}");
        flood.abort();
    }
}
