//! Agents: what an agent author implements (`Agent`) and the `AgentRunner`
//! that joins as an agent, publishes its `self` node, accepts each ask as
//! a [`Task`], runs the tasks concurrently, sends each result, and drops a
//! task's work when the core ends it. Must not know any app or model
//! (docs/agents.md).

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use casca_client::{Client, Error, Incoming};
use casca_proto::methods::Method;
use casca_proto::methods::agent::{self, AgentStatus, Assignment, Card, CardResult, StatusResult};
use casca_proto::methods::hello::{Hello, HelloParams};
use casca_proto::methods::node::{Publish, PublishParams};
use casca_proto::methods::task::{
    ANSWERED_NOTIFICATION, Answered, ENDED_NOTIFICATION, Ended, Evidence, Finish, ResultParams,
    State, Usage,
};
use casca_proto::{ClientKind, Interface, Meta, Name, Node, NodeId, RpcError};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::Answer;
use crate::task::Task;

/// An agent. The kit answers `agent.card` and `agent.status` and keeps the
/// task bookkeeping; the author writes `work`.
pub trait Agent: Send + Sync + 'static {
    /// What `agent.card` returns; `role` is also the label of its node.
    fn card(&self) -> CardResult;
    /// Do one task, reporting through `task`. An `Err` ends it `failed`
    /// with the error's message. Dropped unfinished if the task is
    /// cancelled or runs out of budget.
    fn work<'a>(&'a self, task: &'a Task) -> Answer<'a, Outcome>;
    /// Further interfaces on the `self` node, served by `other`.
    fn interfaces(&self) -> Vec<Interface> {
        Vec::new()
    }
    /// A call to the `self` node outside `agent@1`.
    fn other<'a>(&'a self, method: &'a str, params: Value) -> Answer<'a, Value> {
        let _ = params;
        Box::pin(async move { Err(RpcError::method_not_found(method)) })
    }
}

/// How a task ended, as the agent reports it. The usage sent with it is
/// the task's, from [`Task::used`].
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// `done`, `failed` or `cannot_reach`.
    pub status: State,
    pub summary: String,
    /// Required with `done`: what others can check.
    pub evidence: Vec<Evidence>,
}

impl Outcome {
    pub fn done(summary: impl Into<String>, evidence: Vec<Evidence>) -> Outcome {
        Outcome {
            status: State::Done,
            summary: summary.into(),
            evidence,
        }
    }

    pub fn failed(summary: impl Into<String>) -> Outcome {
        Outcome {
            status: State::Failed,
            summary: summary.into(),
            evidence: Vec::new(),
        }
    }

    pub fn cannot_reach(summary: impl Into<String>) -> Outcome {
        Outcome {
            status: State::CannotReach,
            ..Outcome::failed(summary)
        }
    }
}

/// An open task as the runner keeps it. Dropping it ends the task's work.
struct Open {
    task: Arc<Task>,
    answers: mpsc::Sender<Answered>,
    _stop: oneshot::Sender<()>,
}

/// Connects an agent to the daemon and serves it until the connection ends.
#[derive(Debug)]
pub struct AgentRunner<A> {
    agent: Arc<A>,
}

impl<A: Agent> AgentRunner<A> {
    pub fn new(agent: Arc<A>) -> Self {
        AgentRunner { agent }
    }

    /// Say `hello` as agent `id` (the name in its manifest), publish
    /// `<id>/self`, then serve asks and calls. Returns `Ok` when the
    /// daemon closes the connection.
    pub async fn run(self, socket: &Path, id: Name, version: &str) -> Result<(), Error> {
        let (client, mut inbox) = Client::connect(socket).await.map_err(|_io| Error::Closed)?;
        let hello = HelloParams {
            name: id.clone(),
            kind: ClientKind::Agent,
            version: version.into(),
            capabilities: Vec::new(),
        };
        client.call::<Hello>(&hello).await?;
        let card = self.agent.card();
        let mut node = Node::new(agent::SELF_NODE.into(), "agent".into(), card.role)
            .with(Interface::of::<agent::V1>());
        node.interfaces.extend(self.agent.interfaces());
        client
            .call::<Publish>(&PublishParams { roots: vec![node] })
            .await?;
        let me = NodeId::new(id, agent::SELF_NODE.into());
        let mut open: HashMap<NodeId, Open> = HashMap::new();
        let mut usage = Usage::default();
        let mut work = JoinSet::new();
        loop {
            tokio::select! {
                incoming = inbox.recv() => match incoming {
                    Some(Incoming::Request { id: request, method, params }) => {
                        let result = match method.as_str() {
                            agent::Ask::NAME => match self.accept(&client, &me, params, &mut open) {
                                Ok(start) => {
                                    // Accepted before the work can send a report.
                                    let _ = client.respond(request, Ok(Value::Object(Map::new()))).await;
                                    work.spawn(start);
                                    continue;
                                }
                                Err(refused) => Err(refused),
                            },
                            AgentStatus::NAME => Self::status(&open, usage),
                            Card::NAME => serde_json::to_value(self.agent.card())
                                .map_err(|_unserialisable| RpcError::internal()),
                            _ => {
                                let (agent, client) = (self.agent.clone(), client.clone());
                                work.spawn(async move {
                                    let result = agent.other(&method, params).await;
                                    // The connection may have closed meanwhile.
                                    let _ = client.respond(request, result).await;
                                    None
                                });
                                continue;
                            }
                        };
                        // As above: nothing to do if the connection closed.
                        let _ = client.respond(request, result).await;
                    }
                    Some(Incoming::Notification { method, params }) => match method.as_str() {
                        ANSWERED_NOTIFICATION => {
                            if let Ok(answer) = serde_json::from_value::<Answered>(params)
                                && let Some(o) = open.get(&answer.task)
                            {
                                // A full queue means unanswered extras; drop them.
                                let _ = o.answers.try_send(answer);
                            }
                        }
                        ENDED_NOTIFICATION => {
                            if let Ok(ended) = serde_json::from_value::<Ended>(params)
                                && let Some(o) = open.remove(&ended.task)
                            {
                                usage = Self::sum(usage, o.task.usage());
                            }
                        }
                        _ => {}
                    },
                    None => return Ok(()),
                },
                Some(done) = work.join_next(), if !work.is_empty() => {
                    if let Ok(Some(task)) = done
                        && let Some(o) = open.remove(&task)
                    {
                        usage = Self::sum(usage, o.task.usage());
                    }
                }
            }
        }
    }

    /// Take an ask: the work to start once the delivery is answered, which
    /// ends with `task.result` unless the task ends first and yields the
    /// task's id if it finished itself.
    fn accept(
        &self,
        client: &Client,
        me: &NodeId,
        params: Value,
        open: &mut HashMap<NodeId, Open>,
    ) -> Result<impl Future<Output = Option<NodeId>> + Send + 'static, RpcError> {
        let meta = match &params {
            Value::Object(map) => Meta::from_params(map)?,
            _ => Meta::default(),
        };
        let assignment: Assignment =
            serde_json::from_value(params).map_err(RpcError::invalid_params)?;
        if assignment.node != *me {
            return Err(RpcError::no_node(&assignment.node));
        }
        if open.contains_key(&assignment.task) {
            return Err(RpcError::invalid_params("task already accepted"));
        }
        let (answers, inbox) = mpsc::channel(4);
        let (stop, stopped) = oneshot::channel();
        let task = Arc::new(Task::new(client.clone(), assignment, meta, inbox));
        let id = task.assignment.task.clone();
        let (agent, worker) = (self.agent.clone(), task.clone());
        let entry = Open {
            task,
            answers,
            _stop: stop,
        };
        open.insert(id, entry);
        Ok(async move {
            tokio::select! {
                outcome = agent.work(&worker) => {
                    Self::finish(&worker, outcome).await;
                    Some(worker.assignment.task.clone())
                }
                // Ended by the core (cancel, budget); it already has the end.
                _ = stopped => None,
            }
        })
    }

    /// Send the result. One the core refuses (for example `done` without
    /// evidence) is sent again as `failed`, so the task does not stay open.
    async fn finish(task: &Task, outcome: Result<Outcome, RpcError>) {
        let outcome = outcome.unwrap_or_else(|e| Outcome::failed(e.message));
        let result = |o: Outcome| ResultParams {
            task: task.assignment.task.clone(),
            status: o.status,
            summary: o.summary,
            evidence: o.evidence,
            usage: task.usage(),
        };
        if let Err(Error::Rpc(refused)) = task.call::<Finish>(&result(outcome)).await {
            let failed = Outcome::failed(format!("result refused: {}", refused.message));
            // The connection is gone or the task ended; nothing else to try.
            let _ = task.call::<Finish>(&result(failed)).await;
        }
    }

    fn sum(a: Usage, b: Usage) -> Usage {
        Usage {
            tokens_in: a.tokens_in.saturating_add(b.tokens_in),
            tokens_out: a.tokens_out.saturating_add(b.tokens_out),
            cached: a.cached.saturating_add(b.cached),
            context_used: a.context_used.max(b.context_used),
            context_limit: a.context_limit.max(b.context_limit),
            cost_usd: a.cost_usd + b.cost_usd,
            unknown: a.unknown.either(b.unknown),
        }
    }

    fn status(open: &HashMap<NodeId, Open>, mut usage: Usage) -> Result<Value, RpcError> {
        for o in open.values() {
            usage = Self::sum(usage, o.task.usage());
        }
        let status = StatusResult {
            open_tasks: open.len(),
            usage,
        };
        serde_json::to_value(status).map_err(|_unserialisable| RpcError::internal())
    }
}
