//! The runtime as a participant of the core: says `hello` as the runtime,
//! publishes `<name>/self` with `runtime@1`, serves `runtime.start`,
//! `runtime.stop` and `runtime.list`, follows `client.connected` and the
//! usage in `task.progress` and `task.result` events, and writes the
//! supervisor's reports as `runtime.*` events. Must not know how processes
//! are run.

use std::future::Future;
use std::time::Duration;

use casca_client::{Client, Error, Inbox, Incoming};
use casca_proto::methods::Method;
use casca_proto::methods::agent::SELF_NODE;
use casca_proto::methods::event::{
    EVENT_NOTIFICATION, Emit, EmitParams, Get, GetParams, Subscribe, SubscribeParams,
};
use casca_proto::methods::hello::{Hello, HelloParams};
use casca_proto::methods::manifest;
use casca_proto::methods::node::{Publish, PublishParams};
use casca_proto::methods::runtime::{self, RunningResult};
use casca_proto::methods::task::Usage;
use casca_proto::{
    ClientKind, Event, Filter, Interface, Meta, Name, Node, NodeId, RpcError, codes,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::supervisor::{Detail, Report, Supervisor};

/// Calls served at once; past it a call is refused.
const MAX_CALLS: usize = 32;
/// Task events waiting for their usage to be read; past it one is skipped,
/// which only delays the count, as every report is cumulative.
const USAGE_QUEUE: usize = 256;
/// How long the last reports may take to reach the core at shutdown.
const FLUSH: Duration = Duration::from_secs(5);

const PROGRESS_EVENT: &str = "task.progress";
const RESULT_EVENT: &str = "task.result";
const CONNECTED_EVENT: &str = "client.connected";

/// One connection of the runtime to the core.
#[derive(Debug)]
pub struct Participant {
    client: Client,
    name: Name,
    supervisor: Supervisor,
}

impl Participant {
    /// Join the core on `socket` as runtime `name` (its manifest's name),
    /// then serve until `shutdown` resolves or the core closes the
    /// connection. Every agent is stopped before it returns.
    pub async fn run(
        socket: &std::path::Path,
        name: Name,
        supervisor: Supervisor,
        reports: mpsc::Receiver<Report>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), Error> {
        let (client, inbox) = Client::connect(socket).await.map_err(|_io| Error::Closed)?;
        let hello = HelloParams {
            name: name.clone(),
            kind: ClientKind::Runtime,
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: Vec::new(),
        };
        client.call::<Hello>(&hello).await?;
        let node = Node::new(SELF_NODE.into(), "runtime".into(), "agent runtime")
            .with(Interface::of::<runtime::V1>());
        client
            .call::<Publish>(&PublishParams { roots: vec![node] })
            .await?;
        for kind in ["task.", CONNECTED_EVENT] {
            let filter = Filter {
                kind_prefix: Some(kind.into()),
                trace_id: None,
            };
            client
                .call::<Subscribe>(&SubscribeParams {
                    filter,
                    ..SubscribeParams::default()
                })
                .await?;
        }
        let participant = Participant {
            client,
            name,
            supervisor,
        };
        let (finish, finished) = oneshot::channel();
        let reporter = tokio::spawn(Self::report(participant.client.clone(), reports, finished));
        participant.serve(inbox, shutdown).await;
        // Every agent's last report is queued once `stop_all` returns.
        participant
            .supervisor
            .stop_all("the runtime is shutting down")
            .await;
        // The reporter ends on either; a reporter that does not end in time
        // means the core stopped answering, and the reports are lost.
        let _ = finish.send(());
        let _ = tokio::time::timeout(FLUSH, reporter).await;
        Ok(())
    }

    async fn serve(&self, inbox: Inbox, shutdown: impl Future<Output = ()>) {
        let mut inbox = inbox;
        let mut shutdown = std::pin::pin!(shutdown);
        let mut calls = JoinSet::new();
        let (usage, usage_queue) = mpsc::channel(USAGE_QUEUE);
        let reader = tokio::spawn(Self::read_usage(
            self.client.clone(),
            self.supervisor.clone(),
            usage_queue,
        ));
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                incoming = inbox.recv() => match incoming {
                    Some(Incoming::Request { id, method, params }) => {
                        if calls.len() >= MAX_CALLS {
                            let busy = RpcError::new(codes::LIMIT_EXCEEDED, format!("{MAX_CALLS} runtime calls are open"));
                            let _ = self.client.respond(id, Err(busy)).await;
                            continue;
                        }
                        let (client, supervisor, name) = (self.client.clone(), self.supervisor.clone(), self.name.clone());
                        calls.spawn(async move {
                            let result = Self::call(&client, &supervisor, &name, &method, params).await;
                            // The core may have closed the connection meanwhile.
                            let _ = client.respond(id, result).await;
                        });
                    }
                    Some(Incoming::Notification { method, params }) if method == EVENT_NOTIFICATION => {
                        let Ok(event) = serde_json::from_value::<Event>(params) else { continue };
                        if event.kind == CONNECTED_EVENT {
                            let agent = event.actor.split('#').next().and_then(|a| Name::new(a).ok());
                            if let Some(agent) = agent {
                                self.supervisor.connected(&agent);
                            }
                        } else if event.kind == PROGRESS_EVENT || event.kind == RESULT_EVENT {
                            // Skipped when full; the next report of the task carries the total.
                            let _ = usage.try_send(event);
                        }
                    }
                    Some(Incoming::Notification { .. }) => {}
                    None => break,
                },
                Some(_done) = calls.join_next(), if !calls.is_empty() => {}
            }
        }
        reader.abort();
        calls.abort_all();
    }

    /// One `runtime.*` call on our `self` node.
    async fn call(
        client: &Client,
        supervisor: &Supervisor,
        name: &Name,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        let ours = NodeId::new(name.clone(), SELF_NODE.into());
        let node: Option<NodeId> = params
            .get("node")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(RpcError::invalid_params)?;
        if node.as_ref() != Some(&ours) {
            return Err(RpcError::invalid_params(format!("node must be {ours}")));
        }
        let meta = match &params {
            Value::Object(map) => Meta::from_params(map)?,
            _ => Meta::default(),
        };
        let params = Some(params);
        let result = match method {
            runtime::Start::NAME => {
                let agent = runtime::Start::decode(params)?.agent;
                let manifests = client.call::<manifest::List>(&()).await.map_err(|e| {
                    RpcError::new(codes::INTERNAL_ERROR, format!("manifest.list: {e}"))
                })?;
                let manifest = manifests
                    .manifests
                    .iter()
                    .find(|m| m.name == agent)
                    .ok_or_else(|| {
                        RpcError::invalid_params(format!("no manifest named {agent}"))
                    })?;
                serde_json::to_value(supervisor.start(manifest, meta.trace_id).await?)
            }
            runtime::Stop::NAME => {
                let p = runtime::Stop::decode(params)?;
                serde_json::to_value(supervisor.stop(&p.agent, &p.reason).await?)
            }
            runtime::List::NAME => serde_json::to_value(RunningResult {
                agents: supervisor.list(),
            }),
            _ => return Err(RpcError::method_not_found(method)),
        };
        result.map_err(|_unserialisable| RpcError::internal())
    }

    /// Read the usage of each task event and give it to the supervisor.
    async fn read_usage(client: Client, supervisor: Supervisor, mut events: mpsc::Receiver<Event>) {
        while let Some(event) = events.recv().await {
            let Ok(got) = client.call::<Get>(&GetParams { id: event.id }).await else {
                continue;
            };
            let Some(payload) = got.payload else { continue };
            let field = |key: &str| payload.get(key).cloned().unwrap_or(Value::Null);
            let (Ok(agent), Ok(task), Ok(usage)) = (
                serde_json::from_value::<Name>(field("agent")),
                serde_json::from_value::<NodeId>(field("task")),
                serde_json::from_value::<Usage>(field("usage")),
            ) else {
                continue;
            };
            let trace = Name::new(event.trace_id).ok();
            supervisor
                .usage(&agent, task, usage, event.kind == RESULT_EVENT, trace)
                .await;
        }
    }

    /// Write each report as an event in each of its traces, until told to
    /// finish; then write what is queued and end.
    async fn report(
        client: Client,
        mut reports: mpsc::Receiver<Report>,
        mut finish: oneshot::Receiver<()>,
    ) {
        loop {
            let report = tokio::select! {
                Some(report) = reports.recv() => report,
                _ = &mut finish => break,
            };
            Self::emit(&client, report).await;
        }
        while let Ok(report) = reports.try_recv() {
            Self::emit(&client, report).await;
        }
    }

    async fn emit(client: &Client, report: Report) {
        let Ok(kind) = Name::new(report.kind) else {
            return;
        };
        let (summary, payload) = Self::render(&report);
        let traces: Vec<Option<Name>> = match report.traces.is_empty() {
            true => vec![None],
            false => report.traces.into_iter().map(Some).collect(),
        };
        for trace_id in traces {
            let params = EmitParams {
                kind: kind.clone(),
                summary: summary.clone(),
                payload: payload.clone(),
                trace_id,
                parent_id: None,
            };
            // A failed emit has nowhere else to be reported.
            let _ = client.call::<Emit>(&params).await;
        }
    }

    /// A report's summary and payload: the agent as it is now, and what the
    /// report adds (the launcher; the refused access).
    fn render(report: &Report) -> (String, Option<Value>) {
        let running = &report.running;
        // `Running` always serializes to an object; `None` would only drop the payload.
        let mut payload = serde_json::to_value(running).ok();
        let extra = match &report.detail {
            Detail::None => return (running.to_string(), payload),
            Detail::Launched {
                launcher,
                policy,
                note,
            } => (
                format!("{running} ({note})"),
                json!({"launcher": launcher.as_str(), "policy": policy, "note": note}),
            ),
            Detail::Denied { launcher, denial } => (
                format!(
                    "{} was refused {denial} by the sandbox: its manifest does not grant it (as {} reported it)",
                    running.agent,
                    launcher.as_str()
                ),
                json!({"launcher": launcher.as_str(),
                       "denied": {"access": denial.access, "target": denial.target}}),
            ),
        };
        if let (Some(Value::Object(map)), Value::Object(more)) = (&mut payload, extra.1) {
            map.extend(more);
        }
        (extra.0, payload)
    }
}
