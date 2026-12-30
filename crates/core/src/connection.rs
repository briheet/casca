//! One client connection over any byte stream: reads bytes into the capped
//! line decoder, hands messages to the router, and writes what lands in the
//! connection's outbox. Owns the connection's lifetime: everything it runs
//! ends when `serve` returns. Must not know what any method does or how it is
//! routed.

use std::fmt;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use casca_proto::{LineBuffer, Message};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::outbox::{Outbox, Outgoing};
use crate::router::{Leave, Router};
use crate::services::Caller;

/// Requests and notifications read from a connection but not yet served.
/// When it is full the connection stops reading, which pushes back on that
/// client only.
const WORK_QUEUE: usize = 64;
/// After the peer stops sending, how long its already-sent requests may take
/// to be served before the connection is closed anyway.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the final write of queued replies may take when a connection
/// closes; a peer that is not reading must not hold the connection open.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// Why a connection ended; shown in its `client.disconnected` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    PeerClosed,
    WriteFailed,
    LineTooLong,
    SlowConsumer,
    Shutdown,
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            End::PeerClosed => "closed by peer",
            End::WriteFailed => "write failed",
            End::LineTooLong => "line too long",
            End::SlowConsumer => "not reading: output queue full",
            End::Shutdown => "daemon shutdown",
        })
    }
}

/// A request (`id` present) or notification read from the peer.
struct Work {
    id: Option<Value>,
    method: String,
    params: Option<Value>,
}

/// The write half and its progress through the current line. Keeping the
/// progress here makes `run` safe to cancel and resume (ASYNC-7).
struct Writer<W> {
    write: W,
    outgoing: Outgoing,
    line: Vec<u8>,
    written: usize,
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    /// Write the rest of the current line.
    async fn finish_line(&mut self) -> std::io::Result<()> {
        while let Some(rest) = self
            .line
            .get(self.written..)
            .filter(|rest| !rest.is_empty())
        {
            match self.write.write(rest).await? {
                0 => return Err(std::io::ErrorKind::WriteZero.into()),
                n => self.written += n,
            }
        }
        Ok(())
    }

    /// Write frames as they are queued. Returns only on a write error.
    async fn run(&mut self) -> std::io::Result<()> {
        loop {
            self.finish_line().await?;
            let Some(frame) = self.outgoing.next().await else {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            };
            self.line.clear();
            self.written = 0;
            frame.write(&mut self.line);
        }
    }

    /// Write what is queued right now, then close the write side.
    async fn flush(&mut self) -> std::io::Result<()> {
        loop {
            self.finish_line().await?;
            let Some(frame) = self.outgoing.try_next() else {
                return self.write.shutdown().await;
            };
            self.line.clear();
            self.written = 0;
            frame.write(&mut self.line);
        }
    }
}

pub(crate) struct Connection {
    router: Arc<Router>,
    caller: Caller,
}

impl Connection {
    /// Serve one connection until the peer closes it, it misbehaves, or
    /// `shutdown` changes. Reading, serving and writing all run inside this
    /// future, so nothing outlives it.
    pub(crate) async fn serve<T>(
        router: Arc<Router>,
        stream: T,
        mut shutdown: watch::Receiver<bool>,
    ) where
        T: AsyncRead + AsyncWrite + Send,
    {
        let (read, write) = tokio::io::split(stream);
        let (out, outgoing) = Outbox::channel();
        let caller = Caller {
            id: router.registry().add(out.clone()),
            out,
        };
        let connection = Connection { router, caller };
        let mut writer = Writer {
            write,
            outgoing,
            line: Vec::new(),
            written: 0,
        };
        let (work, queue) = mpsc::channel(WORK_QUEUE);
        let mut worker = pin!(connection.work(queue));
        let mut worker_done = false;

        let end = {
            // Dropped at the end of this block, which closes the work queue.
            let mut reader = pin!(connection.read(read, work));
            loop {
                tokio::select! {
                    biased;
                    // A dropped sender also means the daemon is going away.
                    _ = shutdown.changed() => break End::Shutdown,
                    () = connection.caller.out.overflowed() => break End::SlowConsumer,
                    end = &mut reader => break end,
                    _write_error = writer.run() => break End::WriteFailed,
                    () = &mut worker, if !worker_done => worker_done = true,
                }
            }
        };
        if end == End::PeerClosed && !worker_done {
            // The peer may have half-closed after sending (`printf ... | nc -U`):
            // serve what it sent and keep writing the replies meanwhile.
            let drain = async {
                tokio::select! {
                    () = &mut worker => {}
                    _write_error = writer.run() => {}
                }
            };
            // On timeout the remaining work is dropped with the connection.
            let _ = timeout(DRAIN_TIMEOUT, drain).await;
        }
        // A client the core closes for its own behaviour is a problem, which
        // `disconnect` records; a write failure is only logged.
        let leave = match end {
            End::LineTooLong | End::SlowConsumer => Leave::Dropped,
            End::Shutdown => Leave::Shutdown,
            End::PeerClosed | End::WriteFailed => Leave::Closed,
        };
        if end == End::WriteFailed {
            tracing::warn!(client = connection.caller.id, reason = %end, "closing connection");
        }
        connection
            .router
            .disconnect(connection.caller.id, &end.to_string(), leave)
            .await;
        // A peer that is gone or not reading just loses the final replies.
        let _ = timeout(FLUSH_TIMEOUT, writer.flush()).await;
    }

    /// Read until the stream ends. Responses go straight to the router;
    /// requests and notifications are queued for `work`, in order.
    async fn read<R: AsyncRead + Unpin>(&self, mut read: R, work: mpsc::Sender<Work>) -> End {
        let mut lines = LineBuffer::new();
        while let Ok(1..) = read.read_buf(lines.spare()).await {
            loop {
                let item = match lines.next_message() {
                    Ok(Some(Ok(Message::Request { id, method, params }))) => Work {
                        id: Some(id),
                        method,
                        params,
                    },
                    Ok(Some(Ok(Message::Notification { method, params }))) => Work {
                        id: None,
                        method,
                        params,
                    },
                    Ok(Some(Ok(Message::Response { id, result }))) => {
                        self.router.response(self.caller.id, &id, result).await;
                        continue;
                    }
                    Ok(Some(Err(malformed))) => {
                        self.router
                            .malformed(self.caller.id, &malformed.message)
                            .await;
                        // Refused only if this client's own queue is full,
                        // which closes the connection (outbox policy).
                        self.caller.out.send(Message::Response {
                            id: Value::Null,
                            result: Err(malformed),
                        });
                        continue;
                    }
                    Ok(None) => break,
                    Err(_too_long) => return End::LineTooLong,
                };
                // Waits only for this connection's own backlog (ASYNC-6).
                if work.send(item).await.is_err() {
                    return End::PeerClosed;
                }
            }
        }
        End::PeerClosed
    }

    /// Serve queued requests one at a time, so that a client's calls take
    /// effect in the order it sent them. Follow-up tasks (subscriptions) are
    /// owned here and aborted when this future is dropped.
    async fn work(&self, mut queue: mpsc::Receiver<Work>) {
        let mut follow_ups = JoinSet::new();
        while let Some(Work { id, method, params }) = queue.recv().await {
            if let Some(follow_up) = self
                .router
                .dispatch(&self.caller, id, &method, params)
                .await
            {
                follow_ups.spawn(follow_up);
            }
            // Reap follow-ups that have ended; their output is `()`.
            while follow_ups.try_join_next().is_some() {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Daemon;
    use crate::store::Store;
    use casca_client::{Client, Error, Inbox};
    use casca_proto::methods::Method;
    use casca_proto::methods::event::Emit;
    use casca_proto::{Capability, ClientKind, Filter, codes};
    use serde_json::json;
    use tokio::io::DuplexStream;
    use tokio::task::JoinHandle;

    const LIMIT: Duration = Duration::from_secs(10);

    /// A daemon's bus with connections over in-memory pipes (ARCH-12).
    struct Bus {
        daemon: Daemon,
        stop: watch::Sender<bool>,
    }

    impl Bus {
        fn new() -> Bus {
            let daemon = Daemon::new(Store::open_in_memory().unwrap()).unwrap();
            Bus {
                daemon,
                stop: watch::channel(false).0,
            }
        }

        /// The peer's end of a new connection, and the task serving it.
        fn attach(&self) -> (DuplexStream, JoinHandle<()>) {
            let (ours, theirs) = tokio::io::duplex(64 * 1024);
            let serve =
                Connection::serve(self.daemon.router().clone(), ours, self.stop.subscribe());
            (theirs, tokio::spawn(serve))
        }

        async fn client(&self, name: &str, capabilities: &[&str]) -> (Client, Inbox) {
            let (client, inbox) = Client::over(self.attach().0);
            let capabilities = capabilities
                .iter()
                .map(|name| Capability {
                    name: casca_proto::Name::new(*name).unwrap(),
                    methods: vec![],
                    events: vec![],
                })
                .collect();
            client
                .hello(
                    casca_proto::Name::new(name).unwrap(),
                    ClientKind::Adapter,
                    capabilities,
                )
                .await
                .unwrap();
            (client, inbox)
        }

        async fn events(&self, kind_prefix: &str) -> Vec<String> {
            let filter = Filter {
                kind_prefix: Some(casca_proto::Name::new(kind_prefix).unwrap()),
                trace_id: None,
            };
            let events = self
                .daemon
                .log()
                .read(move |store| store.query(&filter, None, 1000, false))
                .await
                .unwrap();
            events
                .into_iter()
                .map(|e| format!("{} {}", e.kind, e.summary))
                .collect()
        }
    }

    async fn read_all(mut stream: DuplexStream) -> Vec<Message> {
        let mut bytes = Vec::new();
        timeout(LIMIT, stream.read_to_end(&mut bytes))
            .await
            .expect("connection closes")
            .unwrap();
        bytes
            .split(|&b| b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| Message::parse(l).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn pipelined_requests_are_served_in_order_and_answered_after_half_close() {
        let bus = Bus::new();
        let (mut peer, served) = bus.attach();
        let mut input = Vec::new();
        for i in 0..200 {
            let params = json!({"kind": "order.tick", "summary": i.to_string()});
            Message::Request {
                id: json!(i),
                method: Emit::NAME.into(),
                params: Some(params),
            }
            .encode(&mut input);
        }
        input.extend_from_slice(b"not json\n");
        peer.write_all(&input).await.unwrap();
        peer.shutdown().await.unwrap();

        let replies = read_all(peer).await;
        assert_eq!(replies.len(), 201);
        let ids: Vec<Value> = replies
            .iter()
            .filter_map(|m| match m {
                Message::Response { id, result: Ok(_) } => Some(id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, (0..200).map(|i| json!(i)).collect::<Vec<_>>());
        let expected: Vec<String> = (0..200).map(|i| format!("order.tick {i}")).collect();
        assert_eq!(bus.events("order.").await, expected);
        timeout(LIMIT, served).await.unwrap().unwrap();
        assert!(bus.daemon.router().registry().clients().is_empty());
    }

    #[tokio::test]
    async fn shutdown_ends_the_connection_and_logs_the_disconnect() {
        let bus = Bus::new();
        let (client, _inbox) = bus.client("wm", &["window"]).await;
        let (caller, _c) = bus.client("agent", &[]).await;
        let pending = tokio::spawn(async move { caller.request("window.list", Value::Null).await });
        // Wait until the call has been forwarded, then stop.
        let forwarded = async {
            while bus.events("rpc.call").await.is_empty() {
                tokio::task::yield_now().await;
            }
        };
        timeout(LIMIT, forwarded)
            .await
            .expect("the call is forwarded");
        bus.stop.send(true).unwrap();
        let result = timeout(LIMIT, pending).await.unwrap().unwrap();
        // The caller sees either the provider going first or its own close.
        assert!(
            matches!(&result, Err(Error::Closed))
                || matches!(&result, Err(Error::Rpc(e)) if e.code == codes::PROVIDER_GONE),
            "{result:?}"
        );
        assert!(matches!(
            timeout(LIMIT, client.request("status", Value::Null))
                .await
                .unwrap(),
            Err(Error::Closed)
        ));
        let both = async {
            while bus.events("client.disconnected").await.len() < 2 {
                tokio::task::yield_now().await;
            }
        };
        timeout(LIMIT, both)
            .await
            .expect("both disconnects are logged");
        assert!(
            bus.events("client.disconnected")
                .await
                .iter()
                .all(|e| e.ends_with("adapter: daemon shutdown"))
        );
    }
}
