//! End-to-end tests: a real server on a Unix socket in a temp dir.

use std::future::Future;
use std::time::Duration;

use casca_client::{Client, Error, Inbox, Incoming};
use casca_core::{CRASH_FILE, DB_FILE, Daemon as Core, SOCKET_FILE, Store};
use casca_proto::methods::Method;
use casca_proto::methods::debug::{
    self, Format, PayloadParams, Problem, ProblemsParams, Rendered, SearchParams, TraceParams,
    TraceStatus,
};
use casca_proto::methods::event::{
    EVENT_NOTIFICATION, Emit, EmitResult, Get, GetResult, Query, QueryResult, Subscribe,
    SubscribeResult,
};
use casca_proto::methods::hello::Hello;
use casca_proto::methods::status::{Status, StatusResult};
use casca_proto::{
    Capability, ClientKind, Event, LineBuffer, MAX_LINE_BYTES, MAX_NAME_BYTES, Message, Name, codes,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A call with ad-hoc JSON params and a typed result.
async fn untyped<P: Serialize, R: DeserializeOwned>(
    client: &Client,
    method: &str,
    params: &P,
) -> Result<R, Error> {
    let params = serde_json::to_value(params).map_err(Error::Json)?;
    serde_json::from_value(client.request(method, params).await?).map_err(Error::Json)
}

/// Bound every test so a bug cannot hang the run. Panics while the test's
/// future, and so its daemon, is still alive, so that the daemon's
/// diagnostics are printed (see `Drop for Daemon`).
#[expect(clippy::panic, reason = "a test that times out must fail")]
async fn timed<F: Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    match tokio::time::timeout(Duration::from_secs(20), &mut f).await {
        Ok(output) => output,
        Err(_elapsed) => panic!("test timed out"),
    }
}

struct Daemon {
    dir: tempfile::TempDir,
    /// Taken by `shut_down`.
    stop: Option<(oneshot::Sender<()>, JoinHandle<anyhow::Result<()>>)>,
}

impl Daemon {
    /// Stop the daemon and wait until it has written `core.stopped`.
    async fn shut_down(&mut self) {
        let (stop, task) = self.stop.take().expect("daemon already stopped");
        stop.send(()).expect("daemon task ended early");
        task.await
            .expect("daemon task panicked")
            .expect("daemon failed");
    }

    /// What a failing test prints: the daemon's problems and its last
    /// events, the trace of the newest problem first.
    #[expect(
        clippy::print_stderr,
        reason = "a failing test prints the daemon's diagnostics"
    )]
    fn dump(&self) {
        let Ok(store) = Store::open(&self.dir.path().join(DB_FILE)) else {
            eprintln!("--- daemon diagnostics: the event log does not open");
            return;
        };
        let problems = store.problems(None, 20);
        eprintln!("--- daemon problems ({}):", self.dir.path().display());
        match &problems {
            Ok(problems) => eprintln!("{problems}"),
            Err(e) => eprintln!("cannot read problems: {e:#}"),
        }
        let newest = problems.ok().and_then(|p| p.problems.into_iter().next());
        if let Some(trace) = newest.map(|p| p.trace_id) {
            eprintln!("--- trace {trace} of the newest problem:");
            for event in store.trace_events(&trace, 30).unwrap_or_default() {
                eprintln!(
                    "  #{} {} {} {}",
                    event.id, event.actor, event.kind, event.summary
                );
            }
        }
        eprintln!("--- last 30 events:");
        for event in store
            .query(&Default::default(), None, 30, true)
            .unwrap_or_default()
        {
            eprintln!(
                "  #{} {} {} {} {}",
                event.id,
                event.trace_id.get(..6).unwrap_or_default(),
                event.actor,
                event.kind,
                event.summary
            );
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.dump();
        }
    }
}

impl Daemon {
    async fn start() -> Daemon {
        // Short prefix: macOS limits socket paths to about 104 bytes.
        // The daemon refuses a home that other users can enter (SEC-4).
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("c")
            .permissions(private)
            .tempdir()
            .expect("temp dir");
        let mut daemon = Daemon { dir, stop: None };
        daemon.restart().await;
        daemon
    }

    /// Start a daemon in this home; the previous one must have ended.
    async fn restart(&mut self) {
        let listener = Core::bind(self.dir.path()).await.expect("bind");
        let core = Core::open(self.dir.path()).expect("open store");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        self.stop = Some((stop, task));
    }

    /// End the daemon without its shutdown: no `core.stopped`, as after
    /// `kill -9`. What it had queued is still committed.
    async fn kill(&mut self) {
        let (_stop, task) = self.stop.take().expect("daemon already stopped");
        task.abort();
        let _cancelled = task.await;
    }

    fn socket(&self) -> std::path::PathBuf {
        self.dir.path().join(SOCKET_FILE)
    }

    async fn client(
        &self,
        name: &'static str,
        kind: ClientKind,
        caps: Vec<Capability>,
    ) -> (Client, Inbox) {
        let (client, incoming) = Client::connect(self.socket()).await.expect("connect");
        client.hello(name.into(), kind, caps).await.expect("hello");
        (client, incoming)
    }
}

fn cap(name: &'static str, methods: &[&'static str]) -> Capability {
    Capability {
        name: name.into(),
        methods: methods.iter().map(|&m| m.into()).collect(),
        events: vec![],
    }
}

async fn emit(client: &Client, kind: &str, summary: &str) -> EmitResult {
    untyped(
        client,
        Emit::NAME,
        &json!({"kind": kind, "summary": summary}),
    )
    .await
    .expect("event.emit")
}

async fn query(client: &Client, params: Value) -> Vec<Event> {
    untyped::<_, QueryResult>(client, Query::NAME, &params)
        .await
        .expect("event.query")
        .events
}

fn rpc_code(result: Result<Value, Error>) -> i64 {
    match result {
        Err(Error::Rpc(e)) => Some(e.code),
        _ => None,
    }
    .expect("expected an rpc error")
}

async fn next_event(incoming: &mut Inbox) -> Event {
    match incoming.recv().await.expect("connection closed") {
        Incoming::Notification { method, params } if method == EVENT_NOTIFICATION => {
            serde_json::from_value(params).ok()
        }
        _ => None,
    }
    .expect("expected an event notification")
}

/// The data form of a `debug.*` result.
fn data<T>(rendered: Rendered<T>) -> T {
    match rendered {
        Rendered::Data(data) => Some(data),
        Rendered::Text { .. } => None,
    }
    .expect("asked for data, got text")
}

async fn problems(client: &Client) -> Vec<Problem> {
    let result = client
        .call::<debug::Problems>(&ProblemsParams::default())
        .await;
    data(result.expect("debug.problems")).problems
}

/// The newest problem of this kind. A problem is written in the same
/// transaction as its event, and the storage queue is FIFO, so it is there
/// once the reply that followed its event has arrived.
async fn problem(client: &Client, kind: &str) -> Problem {
    let all = problems(client).await;
    let found = all.iter().find(|p| p.kind == kind).cloned();
    assert!(found.is_some(), "no {kind} problem in {all:?}");
    found.expect("checked above")
}

/// The first event of this kind, past or future: for what is logged after
/// the reply a test sees (a disconnect).
async fn first_event(daemon: &Daemon, kind: &str) -> Event {
    let (client, mut inbox) = daemon.client("waiter", ClientKind::Agent, vec![]).await;
    let params = json!({"filter": {"kind_prefix": kind}, "since_id": 0});
    let _: SubscribeResult = untyped(&client, Subscribe::NAME, &params)
        .await
        .expect("event.subscribe");
    next_event(&mut inbox).await
}

#[tokio::test]
async fn emit_query_get() {
    timed(async {
        let daemon = Daemon::start().await;
        let (client, _incoming) = daemon.client("tester", ClientKind::Agent, vec![]).await;

        let a = emit(&client, "note.a", "first").await;
        let payload = json!({"big": "x".repeat(2000)});
        let b: EmitResult = untyped(&client, Emit::NAME, &json!({"kind": "note.b", "summary": "multi\nline", "payload": payload, "parent_id": a.id}))
            .await
            .unwrap();
        assert_eq!(b.trace_id, a.trace_id, "child inherits the parent's trace");
        // A notification is accepted too and gets no reply.
        client.notify(Emit::NAME, json!({"kind": "note.c", "summary": "third"})).await.unwrap();
        let d = emit(&client, "other", "fourth").await;

        let notes = query(&client, json!({"filter": {"kind_prefix": "note."}})).await;
        assert_eq!(notes.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["note.a", "note.b", "note.c"]);
        assert_eq!(notes[1].summary, "multi line");
        assert_eq!(notes[1].payload_size, Some(serde_json::to_vec(&payload).unwrap().len() as u64));
        assert!(notes.iter().all(|e| e.actor.starts_with("tester#")));

        let last = query(&client, json!({"limit": 2, "last": true})).await;
        assert_eq!(last.iter().map(|e| e.id).collect::<Vec<_>>(), [d.id - 1, d.id]);
        let after = query(&client, json!({"after_id": b.id, "limit": 1})).await;
        assert_eq!(after[0].kind, "note.c");
        let traced = query(&client, json!({"filter": {"trace_id": a.trace_id.get(..6)}})).await;
        assert_eq!(traced.iter().map(|e| e.id).collect::<Vec<_>>(), [a.id, b.id]);

        let got: GetResult = untyped(&client, Get::NAME, &json!({"id": b.id})).await.unwrap();
        assert_eq!(got.payload, Some(payload));
        assert_eq!(got.event, notes[1]);
        assert_eq!(rpc_code(client.request(Get::NAME, json!({"id": 9999})).await), codes::INVALID_PARAMS);
        assert_eq!(rpc_code(client.request(Emit::NAME, json!({"summary": "no kind"})).await), codes::INVALID_PARAMS);

        let status: StatusResult = untyped(&client, Status::NAME, &Value::Null).await.unwrap();
        // core.started, client.connected, and the four emitted above.
        assert_eq!(status.event_count, 6);
        assert_eq!(status.clients.len(), 1);
        assert_eq!((status.clients[0].name.as_str(), status.clients[0].kind.as_str()), ("tester", "agent"));
    })
    .await
}

#[tokio::test]
async fn subscribe_replays_tail_then_follows_live_with_filter() {
    timed(async {
        let daemon = Daemon::start().await;
        let (emitter, _e) = daemon.client("emitter", ClientKind::Agent, vec![]).await;
        for (kind, summary) in [
            ("a.1", "one"),
            ("b.1", "skip"),
            ("a.2", "two"),
            ("a.3", "three"),
        ] {
            emit(&emitter, kind, summary).await;
        }

        let (sub, mut events) = daemon.client("sub", ClientKind::Agent, vec![]).await;
        let result: SubscribeResult = untyped(
            &sub,
            Subscribe::NAME,
            &json!({"filter": {"kind_prefix": "a."}, "tail": 2}),
        )
        .await
        .unwrap();
        assert_eq!(result.replayed, 2);
        assert_eq!(next_event(&mut events).await.summary, "two");
        assert_eq!(next_event(&mut events).await.summary, "three");

        emit(&emitter, "b.2", "skip").await;
        let live = emit(&emitter, "a.4", "four").await;
        let event = next_event(&mut events).await;
        assert_eq!((event.id, event.summary.as_str()), (live.id, "four"));

        // since_id replays everything after that id, then continues live.
        let (sub2, mut events2) = daemon.client("sub2", ClientKind::Agent, vec![]).await;
        let result: SubscribeResult = untyped(
            &sub2,
            Subscribe::NAME,
            &json!({"filter": {"kind_prefix": "a."}, "since_id": 0}),
        )
        .await
        .unwrap();
        assert_eq!(result.replayed, 4);
        emit(&emitter, "a.5", "five").await;
        let mut summaries = Vec::new();
        for _ in 0..5 {
            summaries.push(next_event(&mut events2).await.summary);
        }
        assert_eq!(summaries, ["one", "two", "three", "four", "five"]);
    })
    .await
}

#[tokio::test]
async fn routed_call_forwards_meta_and_logs_one_trace() {
    timed(async {
        let daemon = Daemon::start().await;
        let (provider, mut requests) = daemon.client("fakewm", ClientKind::Adapter, vec![cap("window", &["list"])]).await;
        // SEC-10: a second client cannot take over a capability that is held.
        let (other, _other_rx) = Client::connect(daemon.socket()).await.unwrap();
        let hello = json!({"name": "otherwm", "kind": "adapter", "capabilities": [{"name": "window"}]});
        assert_eq!(rpc_code(other.request(Hello::NAME, hello).await), codes::CAPABILITY_TAKEN);
        let (caller, _c) = daemon.client("caller", ClientKind::Agent, vec![]).await;
        let rejected = problem(&caller, "capability.rejected").await;
        assert!(rejected.summary.starts_with("hello from anon#2 (otherwm) claimed capability window, held by fakewm#1"), "{}", rejected.summary);

        let serve_one = tokio::spawn(async move {
            let Some(Incoming::Request { id, method, params }) = requests.recv().await else {
                panic!("expected a routed request");
            };
            let meta = params["_meta"].clone();
            // An event the provider emits while serving links to the call.
            let emitted: EmitResult = untyped(&provider, Emit::NAME, &json!({"kind": "window.listed", "summary": "2 windows", "parent_id": meta["parent_id"]}))
                .await
                .unwrap();
            provider.respond(id, Ok(json!({"windows": ["a", "b"]}))).await.unwrap();
            (provider, method, params, emitted)
        });

        let result = caller.request("window.list", json!({"screen": 1})).await.unwrap();
        assert_eq!(result, json!({"windows": ["a", "b"]}));
        let (_provider, method, params, emitted) = serve_one.await.unwrap();
        assert_eq!(method, "window.list");
        assert_eq!(params["screen"], 1);

        let trace = params["_meta"]["trace_id"].as_str().unwrap().to_string();
        let events = query(&caller, json!({"filter": {"trace_id": trace}})).await;
        let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["rpc.call", "window.listed", "rpc.result"]);
        let (call, listed, done) = (&events[0], &events[1], &events[2]);
        assert_eq!(params["_meta"]["parent_id"], call.id);
        assert_eq!(emitted.trace_id, trace);
        assert_eq!(call.summary, "window.list -> fakewm");
        assert!(call.actor.starts_with("caller#"));
        assert!(listed.actor.starts_with("fakewm#"));
        assert_eq!(listed.parent_id, Some(call.id));
        assert_eq!(done.parent_id, Some(call.id));
        assert!(done.summary.starts_with("window.list ok ") && done.summary.ends_with("ms"), "{}", done.summary);
        // Payloads: the call's params as sent by the caller, and the result.
        let got: GetResult = untyped(&caller, Get::NAME, &json!({"id": call.id})).await.unwrap();
        assert_eq!(got.payload, Some(json!({"screen": 1})));
        let got: GetResult = untyped(&caller, Get::NAME, &json!({"id": done.id})).await.unwrap();
        assert_eq!(got.payload, Some(json!({"windows": ["a", "b"]})));

        // The caller's own trace context is kept on the rpc.call event.
        let root = emit(&caller, "task.start", "root").await;
        // `close` is not in the provider's method list.
        let meta = json!({"_meta": {"trace_id": root.trace_id, "parent_id": root.id}});
        assert_eq!(rpc_code(caller.request("window.close", meta).await), codes::METHOD_NOT_FOUND);
        assert_eq!(rpc_code(caller.request("window.list", json!([1, 2])).await), codes::INVALID_PARAMS);
    })
    .await
}

#[tokio::test]
async fn provider_error_and_caller_trace_context_are_relayed() {
    timed(async {
        let daemon = Daemon::start().await;
        let (provider, mut requests) = daemon
            .client("fakewm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        let (caller, _c) = daemon.client("caller", ClientKind::Agent, vec![]).await;
        tokio::spawn(async move {
            while let Some(message) = requests.recv().await {
                if let Incoming::Request { id, .. } = message {
                    let _ = provider
                        .respond(id, Err(casca_proto::RpcError::new(-1, "no such window")))
                        .await;
                }
            }
        });

        let root = emit(&caller, "task.start", "root").await;
        let meta = json!({"_meta": {"trace_id": root.trace_id, "parent_id": root.id}});
        match caller.request("window.focus", meta).await {
            Err(Error::Rpc(e)) => assert_eq!((e.code, e.message.as_str()), (-1, "no such window")),
            other => panic!("expected the provider's error, got {other:?}"),
        }
        let events = query(&caller, json!({"filter": {"trace_id": root.trace_id}})).await;
        assert_eq!(
            events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["task.start", "rpc.call", "rpc.result"]
        );
        assert_eq!(events[1].parent_id, Some(root.id));
        assert!(
            events[2].summary.starts_with("window.focus error "),
            "{}",
            events[2].summary
        );
        assert!(
            events[2].summary.ends_with(": no such window"),
            "{}",
            events[2].summary
        );

        // The failure is one problem entry; a repeat counts toward it.
        let first = problem(&caller, "call.failed").await;
        assert_eq!((first.count, first.event_id), (1, events[2].id));
        assert!(
            first
                .summary
                .starts_with("window.focus for caller#2 -> fakewm#1: no such window (-1)"),
            "{}",
            first.summary
        );
        let again = caller.request("window.focus", Value::Null).await;
        assert!(matches!(again, Err(Error::Rpc(_))));
        let repeated = problem(&caller, "call.failed").await;
        assert_eq!(repeated.count, 2);
        assert_eq!(repeated.first_ms, first.first_ms);
        assert_ne!(
            repeated.trace_id, first.trace_id,
            "it points at the newest occurrence"
        );

        // The trace's rollup says it failed, and where.
        let trace = caller
            .call::<debug::Trace>(&TraceParams {
                id: Name::new(root.trace_id.get(..6).unwrap()).unwrap(),
                format: Format::Json,
            })
            .await;
        let trace = data(trace.unwrap());
        let rollup = trace.rollup.unwrap();
        assert_eq!(
            (rollup.status, rollup.events, rollup.first_error),
            (TraceStatus::Failed, 3, Some(events[2].id))
        );
        let tree: Vec<(usize, &str)> = trace
            .nodes
            .iter()
            .map(|n| (n.depth, n.event.kind.as_str()))
            .collect();
        assert_eq!(
            tree,
            [(0, "task.start"), (1, "rpc.call"), (2, "rpc.result")]
        );
        let text = caller
            .call::<debug::Trace>(&TraceParams {
                id: Name::new(root.trace_id.clone()).unwrap(),
                format: Format::Text,
            })
            .await;
        let Rendered::Text { text } = text.unwrap() else {
            panic!("asked for text")
        };
        assert!(
            text.starts_with(&format!("trace {} failed 3 events", root.trace_id)),
            "{text}"
        );
    })
    .await
}

#[tokio::test]
async fn no_provider_and_unknown_method() {
    timed(async {
        let daemon = Daemon::start().await;
        let (client, _incoming) = daemon.client("caller", ClientKind::Agent, vec![]).await;
        assert_eq!(
            rpc_code(client.request("window.list", Value::Null).await),
            codes::NO_PROVIDER
        );
        assert_eq!(
            rpc_code(client.request("bogus", Value::Null).await),
            codes::METHOD_NOT_FOUND
        );
        assert_eq!(
            rpc_code(client.request("event.bogus", Value::Null).await),
            codes::METHOD_NOT_FOUND
        );
        assert_eq!(
            rpc_code(client.request(Hello::NAME, json!({"kind": 5})).await),
            codes::INVALID_PARAMS
        );
        // Only the routed method is logged as a call, and it failed.
        let rpc = query(&client, json!({"filter": {"kind_prefix": "rpc."}})).await;
        let rpc: Vec<(&str, &str)> = rpc
            .iter()
            .map(|e| (e.kind.as_str(), e.summary.as_str()))
            .collect();
        assert_eq!(rpc[0], ("rpc.call", "window.list -> none"));
        assert_eq!(rpc[1].0, "rpc.result");
        assert!(rpc[1].1.starts_with("window.list error "), "{}", rpc[1].1);
        assert_eq!(rpc.len(), 2);
    })
    .await
}

#[tokio::test]
async fn provider_disconnect_fails_pending_call() {
    timed(async {
        let daemon = Daemon::start().await;
        let (provider, mut requests) = daemon
            .client("fakewm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        let (caller, _c) = daemon.client("caller", ClientKind::Agent, vec![]).await;

        let pending = tokio::spawn({
            let caller = caller.clone();
            async move { caller.request("window.list", Value::Null).await }
        });
        // The provider receives the call, then goes away without answering.
        assert!(matches!(
            requests.recv().await,
            Some(Incoming::Request { .. })
        ));
        drop(provider);
        drop(requests);

        assert_eq!(rpc_code(pending.await.unwrap()), codes::PROVIDER_GONE);
        let results = query(&caller, json!({"filter": {"kind_prefix": "rpc.result"}})).await;
        assert_eq!(results.len(), 1);
        assert!(
            results[0].summary.starts_with("window.list error "),
            "{}",
            results[0].summary
        );
        assert_eq!(results[0].actor, "core");
        assert_eq!(
            rpc_code(caller.request("window.list", Value::Null).await),
            codes::NO_PROVIDER
        );
        // Logged after the caller's reply: wait for it.
        first_event(&daemon, "client.disconnected").await;
        let lifecycle = query(&caller, json!({"filter": {"kind_prefix": "client."}})).await;
        let fakewm: Vec<&str> = lifecycle
            .iter()
            .filter(|e| e.actor.starts_with("fakewm#"))
            .map(|e| e.kind.as_str())
            .collect();
        assert_eq!(fakewm, ["client.connected", "client.disconnected"]);
        let gone = lifecycle.iter().rfind(|e| e.actor.starts_with("fakewm#"));
        assert_eq!(
            gone.map(|e| e.summary.as_str()),
            Some("adapter: closed by peer")
        );
        let lost = problem(&caller, "provider.lost").await;
        assert_eq!(
            lost.summary,
            "provider fakewm#1 disconnected (closed by peer) with 1 calls pending: window.list"
        );
        // The caller was told which call failed and in which trace.
        let failed = problems(&caller).await;
        let gone = failed
            .iter()
            .find(|p| p.kind == "call.failed" && p.summary.contains("(-32002)"));
        assert!(
            gone.is_some_and(|p| p
                .summary
                .contains("provider disconnected before responding")),
            "{failed:?}"
        );
    })
    .await
}

/// ASYNC-9: on shutdown every connection is closed through the normal
/// disconnect path, and `core.stopped` is the last event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_closes_connections_then_logs_core_stopped() {
    timed(async {
        let mut daemon = Daemon::start().await;
        // The provider never answers, so the call stays pending until shutdown.
        let (_provider, mut requests) = daemon
            .client("fakewm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        let (caller, _c) = daemon.client("caller", ClientKind::Agent, vec![]).await;
        let pending = tokio::spawn({
            let caller = caller.clone();
            async move { caller.request("window.list", Value::Null).await }
        });
        // The call has reached the provider, so it is pending in the core.
        assert!(matches!(
            requests.recv().await,
            Some(Incoming::Request { .. })
        ));
        daemon.shut_down().await;

        // The caller's call fails visibly: the provider went first, or its
        // own connection closed first.
        let result = pending.await.unwrap();
        assert!(
            matches!(&result, Err(Error::Closed))
                || matches!(&result, Err(Error::Rpc(e)) if e.code == codes::PROVIDER_GONE),
            "{result:?}"
        );
        assert!(matches!(
            caller.request(Status::NAME, Value::Null).await,
            Err(Error::Closed)
        ));

        let store = Store::open(&daemon.dir.path().join(DB_FILE)).unwrap();
        let events = store.query(&Default::default(), None, 100, false).unwrap();
        let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds.first(), Some(&"core.started"));
        assert_eq!(kinds.last(), Some(&"core.stopped"));
        let disconnects: Vec<&str> = events
            .iter()
            .filter(|e| e.kind == "client.disconnected")
            .map(|e| e.summary.as_str())
            .collect();
        let mut disconnects = disconnects;
        disconnects.sort_unstable();
        assert_eq!(
            disconnects,
            ["adapter: daemon shutdown", "agent: daemon shutdown"]
        );
        assert_eq!(
            kinds.iter().filter(|k| **k == "rpc.result").count(),
            1,
            "the pending call was failed and logged"
        );
    })
    .await
}

/// ASYNC-6 (reviewer reproduction): a caller that floods requests and never
/// reads its socket used to stall the provider's connection. Now the caller
/// is disconnected and the provider keeps being served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn caller_that_never_reads_does_not_stall_the_provider() {
    timed(async {
        let daemon = Daemon::start().await;
        let (provider, mut requests) = daemon
            .client("wm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        let responder = provider.clone();
        tokio::spawn(async move {
            while let Some(Incoming::Request { id, .. }) = requests.recv().await {
                if responder
                    .respond(id, Ok(json!({"pad": "x".repeat(200)})))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        // Caller: writes many requests, never reads.
        let mut caller = Raw::connect(&daemon).await;
        let mut batch = Vec::new();
        for i in 0..5000 {
            Message::Request {
                id: json!(i),
                method: "window.list".into(),
                params: None,
            }
            .encode(&mut batch);
        }
        // The daemon closes the connection part-way, so the write may fail.
        let _ = caller.stream.write_all(&batch).await;

        // The provider's own requests are answered throughout.
        for _ in 0..20 {
            let status = tokio::time::timeout(
                Duration::from_secs(3),
                provider.request(Status::NAME, Value::Null),
            );
            assert!(
                status
                    .await
                    .expect("the provider connection is not stalled")
                    .is_ok()
            );
        }
        // The flooding caller is disconnected: it reads some replies, then EOF.
        let mut replies = 0;
        while caller.read().await.is_some() {
            replies += 1;
        }
        assert!(replies < 5000, "the caller was never disconnected");
        let status: StatusResult = untyped(&provider, Status::NAME, &Value::Null)
            .await
            .unwrap();
        assert_eq!(status.clients.len(), 1);
    })
    .await
}

/// A raw connection, for sending bytes the client library would not.
struct Raw {
    stream: UnixStream,
    lines: LineBuffer,
}

impl Raw {
    async fn connect(daemon: &Daemon) -> Raw {
        let stream = UnixStream::connect(daemon.socket()).await.expect("connect");
        Raw {
            stream,
            lines: LineBuffer::new(),
        }
    }

    async fn request(&mut self, id: &str, method: &str, params: Value) {
        let mut line = Vec::new();
        Message::Request {
            id: json!(id),
            method: method.into(),
            params: Some(params),
        }
        .encode(&mut line);
        self.stream.write_all(&line).await.expect("write");
    }

    /// The next message; `None` once the daemon has closed the connection.
    async fn read(&mut self) -> Option<Message> {
        loop {
            if let Some(message) = self.lines.next_message().expect("line within the cap") {
                return Some(message.expect("well-formed message from the daemon"));
            }
            if self.stream.read_buf(self.lines.spare()).await.unwrap_or(0) == 0 {
                return None;
            }
        }
    }

    async fn read_error_code(&mut self) -> (Value, i64) {
        match self.read().await {
            Some(Message::Response { id, result: Err(e) }) => Some((id, e.code)),
            _ => None,
        }
        .expect("expected an error response")
    }
}

/// A subscriber that stops reading falls behind the live channel; once it
/// reads again it must get every event exactly once, in order.
#[tokio::test]
async fn lagging_subscriber_catches_up_without_gaps() {
    const N: usize = 3000;
    timed(async {
        let daemon = Daemon::start().await;
        let mut raw = Raw::connect(&daemon).await;
        raw.request(
            "sub",
            Subscribe::NAME,
            json!({"filter": {"kind_prefix": "lag."}}),
        )
        .await;
        let reply = Message::Response {
            id: json!("sub"),
            result: Ok(json!({"replayed": 0})),
        };
        assert_eq!(raw.read().await, Some(reply));

        // Not reading from `raw` while these are emitted.
        let (emitter, _e) = daemon.client("emitter", ClientKind::Agent, vec![]).await;
        for i in 0..N {
            emit(&emitter, "lag.tick", &i.to_string()).await;
            emit(&emitter, "noise", "x").await;
        }

        let mut last_id = 0;
        for i in 0..N {
            let Some(Message::Notification { method, params }) = raw.read().await else {
                panic!("expected a notification");
            };
            assert_eq!(method, EVENT_NOTIFICATION);
            let event: Event = serde_json::from_value(params.unwrap()).unwrap();
            assert_eq!(event.summary, i.to_string());
            assert!(event.id > last_id);
            last_id = event.id;
        }
        let lag = problem(&emitter, "subscriber.lag").await;
        assert!(
            lag.summary.starts_with("subscriber anon#1 missed "),
            "{}",
            lag.summary
        );
    })
    .await
}

#[tokio::test]
async fn malformed_lines_get_error_replies_and_the_connection_continues() {
    timed(async {
        let daemon = Daemon::start().await;
        let mut raw = Raw::connect(&daemon).await;
        raw.stream
            .write_all(b"this is not json\n\n[1, 2]\n{\"id\": 4}\n")
            .await
            .unwrap();
        assert_eq!(
            raw.read_error_code().await,
            (Value::Null, codes::PARSE_ERROR)
        );
        assert_eq!(
            raw.read_error_code().await,
            (Value::Null, codes::INVALID_REQUEST)
        );
        assert_eq!(
            raw.read_error_code().await,
            (Value::Null, codes::INVALID_REQUEST)
        );
        raw.request("ok", Status::NAME, json!({})).await;
        assert!(matches!(
            raw.read().await,
            Some(Message::Response { result: Ok(_), .. })
        ));
    })
    .await
}

/// SEC-1: a line over the cap is not buffered or answered; the connection is
/// closed and the daemon keeps serving others. (Before the cap, a 32 MiB
/// line was accepted and stored.)
#[tokio::test]
async fn oversize_line_closes_the_connection() {
    timed(async {
        let daemon = Daemon::start().await;
        let mut raw = Raw::connect(&daemon).await;
        let big = "x".repeat(32 << 20);
        let line = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"event.emit\",\"params\":{{\"kind\":\"k\",\"payload\":\"{big}\"}}}}\n"
        );
        // The daemon hangs up part-way through, so the write may fail.
        let _ = raw.stream.write_all(line.as_bytes()).await;
        assert_eq!(raw.read().await, None, "expected the connection to be closed without a reply");

        let (client, _incoming) = daemon.client("after", ClientKind::Agent, vec![]).await;
        assert!(query(&client, json!({"filter": {"kind_prefix": "k"}})).await.is_empty());
        first_event(&daemon, "client.disconnected").await;
        let dropped = problem(&client, "client.dropped").await;
        assert_eq!(dropped.summary, "unknown anon#1 disconnected by the core: line too long");
        // A line just under the cap is still accepted.
        let payload = "y".repeat(casca_proto::MAX_LINE_BYTES - 200);
        let ok: EmitResult =
            untyped(&client, Emit::NAME, &json!({"kind": "big", "payload": payload})).await.unwrap();
        assert!(ok.id > 0);
    })
    .await
}

/// SEC-2: what a peer can make the daemon hold is capped, whatever it asks for.
#[tokio::test]
async fn replay_and_subscriptions_are_capped() {
    const N: usize = 1100;
    timed(async {
        let daemon = Daemon::start().await;
        let (emitter, _e) = daemon.client("emitter", ClientKind::Agent, vec![]).await;
        for i in 0..N {
            emit(&emitter, "cap.tick", &i.to_string()).await;
        }

        // `tail` is clamped to 1000 events.
        let (tail, mut tail_events) = daemon.client("tail", ClientKind::Agent, vec![]).await;
        let params = json!({"filter": {"kind_prefix": "cap."}, "tail": 1_000_000});
        let result: SubscribeResult = untyped(&tail, Subscribe::NAME, &params).await.unwrap();
        assert_eq!(result.replayed, 1000);
        assert_eq!(
            next_event(&mut tail_events).await.summary,
            (N - 1000).to_string()
        );

        // `since_id` replays everything, but one page (500) at a time.
        let (since, mut since_events) = daemon.client("since", ClientKind::Agent, vec![]).await;
        let params = json!({"filter": {"kind_prefix": "cap."}, "since_id": 0});
        let result: SubscribeResult = untyped(&since, Subscribe::NAME, &params).await.unwrap();
        assert_eq!(result.replayed, 500);
        emit(&emitter, "cap.tick", "live").await;
        for i in 0..N {
            assert_eq!(next_event(&mut since_events).await.summary, i.to_string());
        }
        assert_eq!(next_event(&mut since_events).await.summary, "live");

        // A connection holds at most 16 subscriptions.
        let (greedy, _g) = daemon.client("greedy", ClientKind::Agent, vec![]).await;
        for _ in 0..16 {
            let _: SubscribeResult = untyped(&greedy, Subscribe::NAME, &json!({})).await.unwrap();
        }
        assert_eq!(
            rpc_code(greedy.request(Subscribe::NAME, json!({})).await),
            codes::LIMIT_EXCEEDED
        );
        // `event.query` is capped at 1000 rows.
        assert_eq!(
            query(&greedy, json!({"limit": 1_000_000})).await.len(),
            1000
        );
    })
    .await
}

/// SEC-3: names that end up in event lines and status output are validated.
#[tokio::test]
async fn names_and_kinds_are_validated() {
    timed(async {
        let daemon = Daemon::start().await;
        let (client, _incoming) = daemon.client("caller", ClientKind::Agent, vec![]).await;
        for kind in ["", "two words", "esc\u{1b}[2J"] {
            let result = client.request(Emit::NAME, json!({"kind": kind})).await;
            assert_eq!(rpc_code(result), codes::INVALID_PARAMS, "{kind:?}");
        }
        let (anon, _a) = Client::connect(daemon.socket()).await.unwrap();
        for hello in [
            json!({"name": "evil\nname"}),
            json!({"name": "x", "capabilities": [{"name": "a.b"}]}),
        ] {
            assert_eq!(
                rpc_code(anon.request(Hello::NAME, hello).await),
                codes::INVALID_PARAMS
            );
        }
        let status: StatusResult = untyped(&client, Status::NAME, &Value::Null).await.unwrap();
        assert_eq!(
            status
                .clients
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["caller", "anon"]
        );
    })
    .await
}

#[tokio::test]
async fn second_daemon_is_refused_and_stale_socket_replaced() {
    timed(async {
        use std::os::unix::fs::PermissionsExt;
        let mut daemon = Daemon::start().await;
        let home = daemon.dir.path().to_path_buf();
        let error = Core::bind(&home).await.unwrap_err();
        assert!(error.to_string().contains("already running"), "{error}");

        // Stop without removing the socket file (only `run` removes it): stale.
        daemon.shut_down().await;
        assert!(home.join(SOCKET_FILE).exists());
        let _listener = Core::bind(&home).await.unwrap();
        let mode = std::fs::metadata(home.join(SOCKET_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        // `run` creates a missing home with 0700 and removes the socket on exit.
        let fresh = home.join("nested/home");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn({
            let fresh = fresh.clone();
            async move {
                let bridge = casca_core::LogBridge::default();
                Core::run(
                    &fresh,
                    async {
                        let _ = stopped.await;
                    },
                    &bridge,
                )
                .await
            }
        });
        while Client::connect(fresh.join(SOCKET_FILE)).await.is_err() {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o700
        );
        stop.send(()).expect("daemon task ended early");
        task.await
            .expect("daemon task panicked")
            .expect("daemon failed");
        assert!(!fresh.join(SOCKET_FILE).exists());
    })
    .await
}

/// What the previous run left behind is reported once at the next start:
/// a crash file (as the panic hook writes it) and an end without
/// `core.stopped`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_file_and_unclean_end_are_reported_at_the_next_start() {
    timed(async {
        let mut daemon = Daemon::start().await;
        let (client, _incoming) = daemon.client("probe", ClientKind::Cli, vec![]).await;
        // Answered after `core.started` is committed: the queue is FIFO.
        let status: StatusResult = client.call::<Status>(&()).await.unwrap();
        assert!(status.build.is_some());
        // A call still open when the daemon dies.
        let (provider, mut requests) = daemon
            .client("wm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        let pending = client.request("window.list", json!({}));
        tokio::pin!(pending);
        tokio::select! {
            _ = &mut pending => panic!("the call was answered"),
            got = requests.recv() => assert!(matches!(got, Some(Incoming::Request { .. }))),
        }
        daemon.kill().await;
        drop((provider, requests));
        let crash = daemon.dir.path().join(CRASH_FILE);
        std::fs::write(
            &crash,
            "panic at src/x.rs:1:2 on thread main: boom\nbacktrace:\n  0: x\n",
        )
        .unwrap();

        daemon.restart().await;
        let (client, _incoming) = daemon.client("probe", ClientKind::Cli, vec![]).await;
        let panic = problem(&client, "panic").await;
        assert!(
            panic.summary.starts_with("report ")
                && panic.summary.contains(
                    ": previous run panicked: panic at src/x.rs:1:2 on thread main: boom"
                ),
            "{}",
            panic.summary
        );
        let abandoned = problem(&client, "call.abandoned").await;
        assert!(
            abandoned.summary.starts_with("1 calls open"),
            "{}",
            abandoned.summary
        );
        let id = Name::new(abandoned.trace_id.clone()).unwrap();
        let trace = data(
            client
                .call::<debug::Trace>(&TraceParams {
                    id,
                    format: Format::Json,
                })
                .await
                .unwrap(),
        );
        assert_eq!(trace.rollup.unwrap().status, TraceStatus::Failed);
        let unclean = problem(&client, "shutdown.unclean").await;
        assert!(
            unclean.summary.contains("ended without core.stopped"),
            "{}",
            unclean.summary
        );
        assert!(!crash.exists(), "the crash file is moved aside");
        let archived = std::fs::read_dir(daemon.dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("crash-"))
            .count();
        assert_eq!(archived, 1);
        let crashed = query(&client, json!({"filter": {"kind_prefix": "core.crashed"}})).await;
        let got: GetResult = untyped(&client, Get::NAME, &json!({"id": crashed[0].id}))
            .await
            .unwrap();
        assert!(
            got.payload.unwrap()["report"]
                .as_str()
                .unwrap()
                .contains("boom")
        );
        let started = query(&client, json!({"filter": {"kind_prefix": "core.started"}})).await;
        let marked = query(&client, json!({"filter": {"kind_prefix": "core.unclean"}})).await;
        assert_eq!(
            marked[0].parent_id,
            Some(started[0].id),
            "it points at the run that ended badly"
        );

        // A clean stop and start reports nothing new.
        drop(client);
        daemon.shut_down().await;
        daemon.restart().await;
        let (client, _incoming) = daemon.client("probe", ClientKind::Cli, vec![]).await;
        let _: StatusResult = client.call::<Status>(&()).await.unwrap();
        let counts: Vec<(String, u64)> = problems(&client)
            .await
            .into_iter()
            .map(|p| (p.kind, p.count))
            .collect();
        assert_eq!(
            counts,
            [
                ("call.abandoned".to_string(), 1),
                ("shutdown.unclean".to_string(), 1),
                ("panic".to_string(), 1)
            ]
        );
    })
    .await
}

/// Every `debug.*` result is bounded by its named cap, whatever is asked.
#[tokio::test]
async fn debug_results_respect_their_caps() {
    timed(async {
        let daemon = Daemon::start().await;
        let (client, _incoming) = daemon.client("agent", ClientKind::Agent, vec![]).await;

        // 25 distinct problems: 20 returned, newest first, and `more`.
        for i in 0..25 {
            let _ = client.request(&format!("w{i}.list"), Value::Null).await;
        }
        let listed = data(client.call::<debug::Problems>(&ProblemsParams::default()).await.unwrap());
        assert_eq!((listed.problems.len(), listed.more), (20, true));
        assert!(listed.problems[0].summary.starts_with("w24.list for agent#1"), "{}", listed.problems[0].summary);
        let since = listed.problems[0].last_ms;
        let newer = data(client.call::<debug::Problems>(&ProblemsParams { since_ms: Some(since), format: Format::Json }).await.unwrap());
        assert!(newer.problems.is_empty());

        // A trace of 70 events: 40 shown, and `more`; the rollup counts all.
        let root = emit(&client, "big.root", "root").await;
        for i in 0..69 {
            let _: EmitResult = untyped(&client, Emit::NAME, &json!({"kind": "big.step", "summary": format!("step {i}"), "trace_id": root.trace_id})).await.unwrap();
        }
        let trace = data(client.call::<debug::Trace>(&TraceParams { id: Name::new(root.trace_id.clone()).unwrap(), format: Format::Json }).await.unwrap());
        assert_eq!((trace.nodes.len(), trace.more), (40, true));
        assert_eq!(trace.rollup.unwrap().events, 70);

        // Search: 10 by default, at most 20, newest first, from the index.
        let found = data(client.call::<debug::Search>(&SearchParams { text: "step".into(), limit: None, format: Format::Json }).await.unwrap());
        assert_eq!((found.events.len(), found.more), (10, true));
        assert_eq!(found.events[0].summary, "step 68");
        let found = data(client.call::<debug::Search>(&SearchParams { text: "big.st".into(), limit: Some(1000), format: Format::Json }).await.unwrap());
        assert_eq!((found.events.len(), found.more), (20, true));
        assert!(found.events.iter().all(|e| e.kind == "big.step"));

        // Payload: cut at 16 KiB with a marker, whatever is asked.
        let big = emit_payload(&client, json!({"blob": "z".repeat(40_000)})).await;
        let hash = Name::new(big.payload_hash.unwrap()).unwrap();
        let cut = client.call::<debug::Payload>(&PayloadParams { hash: hash.clone(), path: None, max_bytes: Some(usize::MAX) }).await.unwrap();
        assert!(cut.truncated && cut.size > 40_000);
        assert!(cut.json.len() <= 16 * 1024 + 64 && cut.json.ends_with(&format!("of {} bytes shown]", cut.size)), "{}", cut.json.len());
        let small = client.call::<debug::Payload>(&PayloadParams { hash, path: None, max_bytes: None }).await.unwrap();
        assert!(small.json.len() <= 2048 + 64);

        // Byte size: the largest problems and trace results stay under the
        // 96 KiB cap; every field is at its own cap.
        let long_trace = "t".repeat(MAX_NAME_BYTES - 3);
        for i in 0..25 {
            let method = format!("{}{i:02}.x", "m".repeat(MAX_NAME_BYTES - 5));
            let params = json!({"_meta": {"trace_id": format!("{long_trace}{i:02}")}});
            let _ = client.request(&method, params).await;
        }
        let kind = "k".repeat(MAX_NAME_BYTES);
        let summary = "\u{1F600}\"".repeat(100);
        let root = emit_with(&client, json!({"kind": kind, "summary": summary, "trace_id": long_trace})).await;
        for _ in 0..45 {
            emit_with(&client, json!({"kind": kind, "summary": summary, "parent_id": root.id})).await;
        }
        let worst = data(client.call::<debug::Problems>(&ProblemsParams::default()).await.unwrap());
        assert!(serde_json::to_vec(&worst).unwrap().len() < 96 * 1024);
        let trace = TraceParams { id: Name::new(long_trace.clone()).unwrap(), format: Format::Json };
        let trace = data(client.call::<debug::Trace>(&trace).await.unwrap());
        assert_eq!(trace.nodes.len(), 40);
        let bytes = serde_json::to_vec(&trace).unwrap().len();
        assert!(bytes > 30_000 && bytes < 96 * 1024, "{bytes}");
        let text = TraceParams { id: Name::new(long_trace).unwrap(), format: Format::Text };
        assert!(client.call::<debug::Trace>(&text).await.is_ok());
    })
    .await
}

async fn emit_payload(client: &Client, payload: Value) -> Event {
    let emitted = emit_with(client, json!({"kind": "big.payload", "payload": payload})).await;
    let got: GetResult = untyped(client, Get::NAME, &json!({"id": emitted.id}))
        .await
        .expect("event.get");
    got.event
}

async fn emit_with(client: &Client, params: Value) -> EmitResult {
    untyped(client, Emit::NAME, &params)
        .await
        .expect("event.emit")
}

/// SEC-3, SEC-8: a peer-supplied trace id or method name that is not a
/// name is refused at the edge. Before, a newline in a trace id forged a
/// line of `casca problems`, 400 kB trace ids made its reply too big to
/// read, and 1 MB method names were held while calls were pending.
#[tokio::test]
async fn names_from_peers_are_refused_at_the_edge() {
    timed(async {
        let daemon = Daemon::start().await;
        let (provider, _requests) = daemon
            .client("wm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        let (caller, _c) = daemon.client("caller", ClientKind::Agent, vec![]).await;
        let forged = "x\n2026-12-30 10:00:00     1 storage.error       aaaaaaaaaaaa     1 fake";
        for trace in [forged.to_string(), "t".repeat(400_000)] {
            let params = json!({"_meta": {"trace_id": trace}});
            assert_eq!(
                rpc_code(caller.request("window.list", params).await),
                codes::INVALID_PARAMS
            );
        }
        let emitted = untyped::<_, Value>(
            &caller,
            Emit::NAME,
            &json!({"kind": "k", "trace_id": forged}),
        )
        .await;
        assert_eq!(rpc_code(emitted), codes::INVALID_PARAMS);
        let text = caller
            .call::<debug::Problems>(&ProblemsParams {
                since_ms: None,
                format: Format::Text,
            })
            .await
            .unwrap();
        let Rendered::Text { text } = text else {
            panic!("asked for text")
        };
        assert!(!text.contains("fake") && text.len() < 4096, "{text}");

        let mut raw = Raw::connect(&daemon).await;
        let method = format!("window.{}", "m".repeat(1_000_000));
        raw.request("big", &method, json!({})).await;
        assert_eq!(
            raw.read_error_code().await,
            (Value::Null, codes::INVALID_REQUEST)
        );
        drop(provider);
    })
    .await
}

/// No line the daemon sends is longer than the cap clients read with: a
/// relayed response that the caller's long id makes too long becomes an
/// error, and a request the added `_meta` makes too long is not forwarded.
#[tokio::test]
async fn no_line_over_the_cap_leaves_the_daemon() {
    timed(async {
        let daemon = Daemon::start().await;
        let (provider, mut requests) = daemon
            .client("wm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        tokio::spawn(async move {
            while let Some(Incoming::Request { id, .. }) = requests.recv().await {
                let big = "r".repeat(MAX_LINE_BYTES - 100);
                let _ = provider.respond(id, Ok(json!(big))).await;
            }
        });
        let mut raw = Raw::connect(&daemon).await;
        let long_id = "i".repeat(MAX_NAME_BYTES);
        raw.request(&long_id, "window.list", json!({})).await;
        assert_eq!(
            raw.read_error_code().await,
            (json!(long_id), codes::LIMIT_EXCEEDED)
        );

        // 10 bytes under the cap as sent; over it once `_meta` is added.
        let near_cap = json!({"blob": "p".repeat(MAX_LINE_BYTES - 80)});
        raw.request("near", "window.list", near_cap).await;
        assert_eq!(
            raw.read_error_code().await,
            (json!("near"), codes::LIMIT_EXCEEDED)
        );
    })
    .await
}

/// What leaves no reply still leaves a record: a malformed line, a result
/// whose caller has gone (its trace is not ok), and calls cut by shutdown,
/// which say so instead of blaming the provider.
#[tokio::test]
async fn malformed_lines_orphaned_results_and_shutdown_are_recorded() {
    timed(async {
        let mut daemon = Daemon::start().await;
        let (provider, mut requests) = daemon
            .client("wm", ClientKind::Adapter, vec![cap("window", &[])])
            .await;
        let mut raw = Raw::connect(&daemon).await;
        raw.stream.write_all(b"{not json\n").await.expect("write");
        assert_eq!(raw.read_error_code().await.1, codes::PARSE_ERROR);
        let malformed = problem(&provider, "peer.malformed").await;
        assert!(
            malformed.summary.contains("sent a malformed line"),
            "{}",
            malformed.summary
        );

        drop(raw);
        let (leaver, _l) = daemon.client("leaver", ClientKind::Agent, vec![]).await;
        let id = {
            let pending = leaver.request("window.list", json!({}));
            tokio::pin!(pending);
            tokio::select! {
                _ = &mut pending => panic!("answered"),
                got = requests.recv() => match got {
                    Some(Incoming::Request { id, .. }) => id,
                    _ => panic!("no request"),
                },
            }
        };
        drop(leaver);
        // The disconnect is committed before the answer is routed.
        let _ = first_event(&daemon, "client.disconnected").await;
        provider.respond(id, Ok(json!([]))).await.unwrap();
        let orphaned = problem(&provider, "call.orphaned").await;
        let id = Name::new(orphaned.trace_id.clone()).unwrap();
        let trace = data(
            provider
                .call::<debug::Trace>(&TraceParams {
                    id,
                    format: Format::Json,
                })
                .await
                .unwrap(),
        );
        assert_eq!(trace.rollup.unwrap().status, TraceStatus::Failed);

        let (caller, _c) = daemon.client("caller", ClientKind::Agent, vec![]).await;
        let pending = caller.request("window.list", json!({}));
        tokio::pin!(pending);
        tokio::select! {
            _ = &mut pending => panic!("answered"),
            got = requests.recv() => assert!(got.is_some()),
        }
        daemon.shut_down().await;
        daemon.restart().await;
        let (probe, _p) = daemon.client("probe", ClientKind::Cli, vec![]).await;
        let failed = problem(&probe, "call.failed").await;
        assert!(
            failed
                .summary
                .contains("the daemon shut down before the provider responded"),
            "{}",
            failed.summary
        );
        let kinds: Vec<String> = problems(&probe).await.into_iter().map(|p| p.kind).collect();
        assert!(!kinds.iter().any(|k| k == "provider.lost"), "{kinds:?}");
        drop(provider);
    })
    .await
}
