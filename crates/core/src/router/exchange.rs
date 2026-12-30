//! The task exchange: `agent.ask` routed by ownership, the task's life
//! from `task.created` to `task.result`, and the approval of held calls.
//! Every step is an event in the requester's trace, attributed to whoever
//! took it; every refusal says why. Must not know how an agent does its
//! work (docs/agents.md).

use casca_proto::methods::Method;
use casca_proto::methods::agent::{
    self, AgentInfo, AgentsResult, AskParams, AskResult, Assignment, SELF_NODE,
};
use casca_proto::methods::approval::{self, Held, HeldResult};
use casca_proto::methods::debug::Rendered;
use casca_proto::methods::task::{
    self, ANSWERED_NOTIFICATION, Answered, Budget, DEFAULT_DEADLINE_MS, DEFAULT_TOKENS,
    ENDED_NOTIFICATION, Ended, MAX_DEADLINE_MS, MAX_TOKENS, MIN_DEADLINE_MS, State, TasksResult,
};
use casca_proto::{Filter, Message, Meta, NodeId, RpcError, codes};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{
    CALL_TIMEOUT, CORE_CLIENT, HOLD_TIMEOUT, Hold, MAX_HELD_CALLS, Outgoing, Purpose, Router,
};
use crate::log::EventLog;
use crate::problem::{Problem, ProblemKind};
use crate::registry::{AgentLookup, Standing};
use crate::services::debug::MAX_RESULT_BYTES;
use crate::services::{Caller, internal};
use crate::store::{CORE_ACTOR, NewEvent};
use crate::tasks::{Due, NewTask, Parent, Task};

/// Most tasks `task.list` returns.
const MAX_LISTED_TASKS: usize = 50;
/// Bytes of request text a `task.created` summary shows.
const SUMMARY_TEXT_BYTES: usize = 80;

/// The methods the exchange serves.
pub(super) fn serves(method: &str) -> bool {
    matches!(method, agent::Ask::NAME | agent::List::NAME)
        || method.starts_with("task.")
        || method.starts_with("approval.")
}

/// The caller as the exchange sees it.
struct Who {
    id: u64,
    actor: String,
    standing: Standing,
}

/// A result as the response value. A free function: the one conversion
/// from each method's output type to the wire.
fn value<T: Serialize>(output: T) -> Result<Value, RpcError> {
    serde_json::to_value(output).map_err(internal)
}

impl Router {
    pub(super) async fn exchange(
        &self,
        caller: &Caller,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, RpcError> {
        let (actor, standing) = self.registry.caller(caller.id);
        let who = Who {
            id: caller.id,
            actor,
            standing,
        };
        match method {
            agent::Ask::NAME => value(self.ask(&who, params).await?),
            agent::List::NAME => {
                let p = agent::List::decode(params)?;
                value(Rendered::new(self.agents(), p.format))
            }
            task::Status::NAME => {
                let p = task::Status::decode(params)?;
                let task = self.visible_task(&who, &p.node)?;
                value(task.info(Instant::now()))
            }
            task::List::NAME => {
                let p = task::List::decode(params)?;
                let seen_by = who.standing.scope().map(|_| who.id);
                let (tasks, more) =
                    self.tasks
                        .list(seen_by, p.all, MAX_LISTED_TASKS, Instant::now());
                let mut result = TasksResult { tasks, more };
                while serde_json::to_vec(&result).map_or(0, |j| j.len()) > MAX_RESULT_BYTES / 2 {
                    result.tasks.truncate(result.tasks.len() / 2);
                    result.more = true;
                }
                value(Rendered::new(result, p.format))
            }
            task::Answer::NAME => self.answer(&who, params).await.and_then(value),
            task::Cancel::NAME => self.cancel(&who, params).await.and_then(value),
            task::Extend::NAME => value(self.extend(&who, params).await?),
            task::Progress::NAME => self.progress(&who, params).await.and_then(value),
            task::Ask::NAME => value(self.question(&who, params).await?),
            task::Finish::NAME => self.result(&who, params).await.and_then(value),
            approval::List::NAME => {
                let p = approval::List::decode(params)?;
                value(Rendered::new(self.held(&who), p.format))
            }
            approval::Decide::NAME => self.decide(&who, params).await.and_then(value),
            _ => Err(RpcError::method_not_found(method)),
        }
    }

    /// The task, if `who` may see it: an agent sees only the tasks it does
    /// or asked for.
    fn visible_task(&self, who: &Who, node: &NodeId) -> Result<Task, RpcError> {
        self.tasks
            .get(node)
            .filter(|t| {
                who.standing.scope().is_none()
                    || t.agent_client == who.id
                    || t.asked_by_client == who.id
            })
            .ok_or_else(|| RpcError::no_node(node))
    }

    /// `agent.ask`: find the agent, create the task, write `task.created`
    /// and deliver the ask unless `start_when` holds it.
    async fn ask(&self, who: &Who, params: Option<Value>) -> Result<AskResult, RpcError> {
        let meta = params
            .as_ref()
            .and_then(Value::as_object)
            .map(Meta::from_params)
            .transpose()?
            .unwrap_or_default();
        let p = agent::Ask::decode(params)?;
        p.validate()?;
        if p.budget.is_some() && !who.standing.steers() {
            return Err(RpcError::not_allowed(
                "only the person or the operator may set a budget; an ask made while working \
                 on a task gets what is left of that task's",
            ));
        }
        let agent = self.agent_for(&p)?;
        if agent.id == who.id {
            return Err(RpcError::invalid_params("an agent cannot ask itself"));
        }
        let now = Instant::now();
        let parent = meta
            .trace_id
            .as_ref()
            .and_then(|t| self.tasks.parent(who.id, t.as_str(), now));
        let budget = Self::budget(p.budget, parent.as_ref())?;
        let on_behalf_of = parent.map_or_else(|| who.actor.clone(), |p| p.on_behalf_of);
        let task = self.tasks.create(
            NewTask {
                agent: agent.name.clone(),
                agent_client: agent.id,
                asked_by: who.actor.clone(),
                asked_by_client: who.id,
                on_behalf_of: on_behalf_of.clone(),
                about: p.about.clone(),
                request: p.request.clone(),
                budget,
                done_when: p.done_when.clone(),
                start_when: p.start_when.clone(),
            },
            now,
        )?;
        let node = task.node_id();
        let about = p
            .about
            .as_ref()
            .map_or_else(String::new, |a| format!(" about {a}"));
        let summary = format!(
            "{node} for {}{about} on behalf of {on_behalf_of}: {}",
            agent.actor(),
            Task::cut(&p.request.text, SUMMARY_TEXT_BYTES)
        );
        let payload = json!({
            "task": node, "agent": agent.name, "about": p.about, "request": p.request,
            "budget": budget, "done_when": p.done_when, "start_when": p.start_when,
            "for": on_behalf_of,
        });
        let created = self
            .log
            .append(NewEvent {
                payload: Some(payload),
                trace_id: meta.trace_id.map(Into::into),
                parent_id: meta.parent_id,
                ..NewEvent::new(who.actor.clone(), "task.created", summary)
            })
            .await;
        let created = match created {
            Ok(created) => created,
            Err(e) => {
                self.tasks.discard(task.n);
                return Err(internal(format!("logging task.created: {e:#}")));
            }
        };
        self.tasks
            .attach(task.n, created.trace_id.clone(), created.id);
        if task.state == State::Pending {
            self.deliver(task.n).await;
        }
        let state = self.tasks.get(&node).map_or(task.state, |t| t.state);
        Ok(AskResult {
            task: node,
            agent: agent.name,
            trace_id: created.trace_id,
            state,
        })
    }

    /// The agent an ask goes to: the one named, or the connected agent
    /// whose manifest owns the plugin of the node it is about. Decided
    /// here, by plain lookup.
    fn agent_for(&self, p: &AskParams) -> Result<casca_proto::ClientInfo, RpcError> {
        let (found, wanted) = match (&p.to, &p.about) {
            (Some(name), _) => (self.registry.agent_named(name), format!("agent {name}")),
            (None, Some(node)) => (
                self.registry.owner_of(&node.plugin),
                format!("agent owning {}", node.plugin),
            ),
            (None, None) => return Err(RpcError::invalid_params("give `to` or `about`")),
        };
        match found {
            AgentLookup::Found(info) => Ok(info),
            AgentLookup::NotAsking(info) => Err(RpcError::new(
                codes::NO_PROVIDER,
                format!(
                    "{} has not published {}/{SELF_NODE} with agent@1 ask",
                    info.actor(),
                    info.name
                ),
            )),
            AgentLookup::Absent => {
                let owner = p
                    .about
                    .as_ref()
                    .and_then(|node| self.registry.manifests().owner(&node.plugin).cloned());
                let message = match (owner, &p.about) {
                    (Some(owner), Some(node)) => format!(
                        "{} owns {} by its manifest but is not connected",
                        owner.name, node.plugin
                    ),
                    (None, Some(node)) => format!(
                        "no manifest gives {} to an agent; ask an agent by name or the operator",
                        node.plugin
                    ),
                    _ => format!("no {wanted} is connected"),
                };
                Err(RpcError::new(codes::NO_PROVIDER, message))
            }
        }
    }

    /// The budget of a new task: what the person or operator gave, else
    /// what is left of the parent task, else the defaults. Both fields set.
    /// Without `self`: a pure rule of the exchange, kept beside its callers.
    fn budget(given: Option<Budget>, parent: Option<&Parent>) -> Result<Budget, RpcError> {
        let from = given.or_else(|| parent.map(|p| p.left));
        let deadline = from
            .and_then(|b| b.deadline_ms)
            .unwrap_or(DEFAULT_DEADLINE_MS);
        if deadline < MIN_DEADLINE_MS {
            return Err(RpcError::new(
                codes::LIMIT_EXCEEDED,
                format!(
                    "the parent task has {deadline}ms left, under the {MIN_DEADLINE_MS}ms minimum"
                ),
            ));
        }
        Ok(Budget {
            deadline_ms: Some(deadline),
            tokens: Some(from.and_then(|b| b.tokens).unwrap_or(DEFAULT_TOKENS)),
        })
    }

    /// Send task `n`'s ask to its agent; the outcome comes to `delivered`.
    async fn deliver(&self, n: u64) {
        let Some(task) = self.tasks.number(n) else {
            return;
        };
        let provider = self
            .registry
            .info(task.agent_client)
            .map(|info| (info, None))
            .ok_or_else(|| RpcError::new(codes::PROVIDER_GONE, "the agent disconnected"));
        let assignment = Assignment {
            node: NodeId::new(task.agent.clone(), SELF_NODE.into()),
            task: task.node_id(),
            about: task.about.clone(),
            request: task.request.clone(),
            budget: task.budget,
            done_when: task.done_when.clone(),
        };
        let params = match serde_json::to_value(&assignment) {
            Ok(Value::Object(params)) => params,
            _ => return,
        };
        self.start(Outgoing {
            caller: CORE_CLIENT,
            caller_actor: task.asked_by.clone(),
            purpose: Purpose::Deliver(n),
            method: agent::Ask::NAME.into(),
            payload: Some(json!({"task": task.node_id()})),
            params,
            meta: Meta {
                trace_id: casca_proto::Name::new(task.trace_id.clone()).ok(),
                parent_id: Some(task.created_event),
                ..Meta::default()
            },
            on_behalf_of: task.on_behalf_of.clone(),
            provider,
            node: None,
        })
        .await;
    }

    /// The agent answered the delivered ask: accepted, or refused.
    pub(super) async fn delivered(&self, n: u64, agent: &str, result: Result<Value, RpcError>) {
        match result {
            Ok(_) => {
                if let Some(task) = self.tasks.accept(n) {
                    let summary = format!("{} accepted by {agent}", task.node_id());
                    self.log
                        .record(Self::in_task(&task, agent, "task.accepted", summary))
                        .await;
                }
            }
            Err(e) => {
                let why = format!("{agent} did not take the task: {}", e.message);
                if let Some(task) = self.tasks.end(n, State::Failed, &why) {
                    self.ended(&task, &why, CORE_ACTOR, None).await;
                }
            }
        }
    }

    /// An event of `task`'s trace, hanging off its `task.created`. Without
    /// `self`: it only shapes the event.
    fn in_task(task: &Task, actor: &str, kind: &str, summary: String) -> NewEvent {
        NewEvent {
            trace_id: Some(task.trace_id.clone()),
            parent_id: Some(task.created_event),
            ..NewEvent::new(actor, kind, summary)
        }
    }

    /// Write the `task.result` of a task that has just ended, with a
    /// problem for every end but `done` and `cancelled`, and tell the agent
    /// if it did not end the task itself.
    async fn ended(&self, task: &Task, why: &str, by: &str, reported: Option<Value>) {
        let node = task.node_id();
        let kind = match task.state {
            State::Failed | State::CannotReach => Some(ProblemKind::TaskFailed),
            State::OutOfBudget => Some(ProblemKind::TaskOverBudget),
            _ => None,
        };
        let problem = kind.map(|kind| {
            Problem::new(
                kind,
                task.agent.as_str(),
                format!(
                    "{node} ({} for {}): {} {why}",
                    task.agent, task.asked_by, task.state
                ),
            )
        });
        let mut payload = reported.unwrap_or_else(
            || json!({"task": node, "status": task.state, "summary": why, "usage": task.usage}),
        );
        if let Some(fields) = payload.as_object_mut() {
            fields.insert("agent".into(), json!(task.agent));
        }
        self.log
            .record(NewEvent {
                payload: Some(payload),
                problem,
                ..Self::in_task(
                    task,
                    by,
                    "task.result",
                    format!("{node} {}: {why}", task.state),
                )
            })
            .await;
        if by != task.agent_actor() {
            self.notify(
                task.agent_client,
                ENDED_NOTIFICATION,
                &Ended {
                    task: node,
                    state: task.state,
                    reason: why.into(),
                },
            );
        }
    }

    /// A notification to a client. Never waits: a full queue disconnects
    /// the client (outbox policy), which fails its tasks.
    fn notify<P: Serialize>(&self, client: u64, method: &str, params: &P) {
        if let (Some(out), Ok(params)) =
            (self.registry.outbox(client), serde_json::to_value(params))
        {
            out.send(Message::Notification {
                method: method.into(),
                params: Some(params),
            });
        }
    }

    async fn progress(&self, who: &Who, params: Option<Value>) -> Result<(), RpcError> {
        let p = task::Progress::decode(params)?;
        p.validate()?;
        let now = Instant::now();
        let (task, (missed, over)) = self.tasks.update(&p.task, |t| {
            t.reporter(who.id)?;
            Ok(t.progress(&p, now))
        })?;
        let outlook = p.outlook.map_or("-", |o| o.as_str());
        let summary = format!(
            "{} {outlook} {} tok: {}",
            task.node_id(),
            task.usage.tokens(),
            Task::cut(&p.text, SUMMARY_TEXT_BYTES)
        );
        let payload = json!({"task": p.task, "agent": task.agent, "text": p.text,
            "outlook": p.outlook, "usage": task.usage});
        self.log
            .record(NewEvent {
                payload: Some(payload),
                ..Self::in_task(&task, &who.actor, "task.progress", summary)
            })
            .await;
        if let Some(quarter) = missed {
            self.outlook_missing(&task, quarter).await;
        }
        self.over_budget(&task, over).await
    }

    /// End `task` as out of budget if `over` says why; the agent learns it
    /// from the error.
    async fn over_budget(&self, task: &Task, over: Option<String>) -> Result<(), RpcError> {
        let Some(why) = over else {
            return Ok(());
        };
        if let Some(ended) = self.tasks.end(task.n, State::OutOfBudget, &why) {
            self.ended(&ended, &why, CORE_ACTOR, None).await;
        }
        Err(RpcError::new(
            codes::TASK_ENDED,
            format!("{} is out of budget: {why}", task.node_id()),
        ))
    }

    async fn outlook_missing(&self, task: &Task, quarter: u8) {
        let summary = format!(
            "{} ({} for {}): no outlook in the quarter ending at {}% of its budget ({}ms, {} of {} tokens)",
            task.node_id(),
            task.agent,
            task.asked_by,
            u32::from(quarter) * 25,
            task.budget.deadline_ms.unwrap_or_default(),
            task.usage.tokens(),
            task.budget.tokens.unwrap_or_default(),
        );
        let problem = Problem::new(
            ProblemKind::OutlookMissing,
            task.agent.as_str(),
            summary.clone(),
        );
        self.log
            .record(NewEvent {
                problem: Some(problem),
                ..Self::in_task(task, CORE_ACTOR, "task.outlook_missing", summary)
            })
            .await;
    }

    async fn question(&self, who: &Who, params: Option<Value>) -> Result<task::Asked, RpcError> {
        let p = task::Ask::decode(params)?;
        p.validate()?;
        let (task, question) = self.tasks.update(&p.task, |t| {
            t.reporter(who.id)?;
            t.question(&p)
        })?;
        let summary = format!(
            "{} question {question} to {}: {}",
            task.node_id(),
            task.asked_by,
            Task::cut(&p.text, SUMMARY_TEXT_BYTES)
        );
        self.log
            .record(NewEvent {
                payload: serde_json::to_value(&p).ok(),
                ..Self::in_task(&task, &who.actor, "task.question", summary)
            })
            .await;
        Ok(task::Asked { question })
    }

    async fn answer(&self, who: &Who, params: Option<Value>) -> Result<(), RpcError> {
        let p = task::Answer::decode(params)?;
        p.validate()?;
        self.visible_task(who, &p.node)?;
        let steers = who.standing.steers();
        let (task, ()) = self.tasks.update(&p.node, |t| {
            t.steerable_by(who.id, steers)?;
            t.answer(&p)
        })?;
        let summary = format!(
            "{} answer {}: {}",
            task.node_id(),
            p.question,
            Task::cut(&p.text, SUMMARY_TEXT_BYTES)
        );
        self.log
            .record(NewEvent {
                payload: serde_json::to_value(&p).ok(),
                ..Self::in_task(&task, &who.actor, "task.answer", summary)
            })
            .await;
        self.notify(
            task.agent_client,
            ANSWERED_NOTIFICATION,
            &Answered {
                task: task.node_id(),
                question: p.question,
                text: p.text,
            },
        );
        Ok(())
    }

    async fn cancel(&self, who: &Who, params: Option<Value>) -> Result<(), RpcError> {
        let p = task::Cancel::decode(params)?;
        p.validate()?;
        self.visible_task(who, &p.node)?;
        let steers = who.standing.steers();
        let (task, ()) = self
            .tasks
            .update(&p.node, |t| t.steerable_by(who.id, steers))?;
        let why = match p.reason.as_str() {
            "" => format!("cancelled by {}", who.actor),
            reason => format!("cancelled by {}: {reason}", who.actor),
        };
        if let Some(ended) = self.tasks.end(task.n, State::Cancelled, &why) {
            self.ended(&ended, &why, &who.actor, None).await;
        }
        Ok(())
    }

    async fn extend(&self, who: &Who, params: Option<Value>) -> Result<task::TaskInfo, RpcError> {
        let p = task::Extend::decode(params)?;
        if !who.standing.steers() {
            return Err(RpcError::not_allowed(
                "only the person or the operator may extend a budget",
            ));
        }
        let (task, ()) = self.tasks.update(&p.node, |t| {
            t.steerable_by(who.id, true)?;
            let add = |now: Option<u64>, more: Option<u64>, max: u64| {
                Some(
                    now.unwrap_or_default()
                        .saturating_add(more.unwrap_or_default())
                        .min(max),
                )
            };
            t.budget = Budget {
                deadline_ms: add(t.budget.deadline_ms, p.add.deadline_ms, MAX_DEADLINE_MS),
                tokens: add(t.budget.tokens, p.add.tokens, MAX_TOKENS),
            };
            Ok(())
        })?;
        let summary = format!(
            "{} budget now {}ms and {} tokens",
            task.node_id(),
            task.budget.deadline_ms.unwrap_or_default(),
            task.budget.tokens.unwrap_or_default()
        );
        self.log
            .record(NewEvent {
                payload: serde_json::to_value(&p).ok(),
                ..Self::in_task(&task, &who.actor, "task.budget", summary)
            })
            .await;
        Ok(task.info(Instant::now()))
    }

    /// The agent's own end. `done` holds only if every `done_when` check
    /// finds an event; otherwise the call fails and the task stays open.
    async fn result(&self, who: &Who, params: Option<Value>) -> Result<(), RpcError> {
        let p = task::Finish::decode(params)?;
        p.validate()?;
        let task = self
            .tasks
            .get(&p.task)
            .ok_or_else(|| RpcError::no_node(&p.task))?;
        task.reporter(who.id)?;
        if p.status == State::Done {
            let after = task.created_event;
            let checks: Vec<Filter> = task
                .done_when
                .iter()
                .map(|c| Filter {
                    trace_id: casca_proto::Name::new(task.trace_id.clone()).ok(),
                    ..c.clone()
                })
                .collect();
            if let Some(i) = Self::unmet(&self.log, checks, after).await? {
                let kind = task
                    .done_when
                    .get(i)
                    .and_then(|c| c.kind_prefix.clone())
                    .map(String::from)
                    .unwrap_or_default();
                return Err(RpcError::invalid_params(format!(
                    "done_when check {} (kind {kind}) found no event in trace {} after the ask; \
                     the task stays open",
                    i + 1,
                    task.trace_id
                )));
            }
        }
        let (task, over) = self.tasks.update(&p.task, |t| {
            t.reporter(who.id)?;
            Ok(t.final_usage(p.usage))
        })?;
        if over.is_some() {
            return self.over_budget(&task, over).await;
        }
        if let Some(ended) = self.tasks.end(task.n, p.status, &p.summary) {
            let reported = serde_json::to_value(&p).ok();
            self.ended(&ended, &p.summary, &who.actor, reported).await;
        }
        Ok(())
    }

    /// The index of the first check that finds no event after `after`.
    /// Takes the log, not `self`, so the sweep and `task.result` share it.
    async fn unmet(
        log: &EventLog,
        checks: Vec<Filter>,
        after: i64,
    ) -> Result<Option<usize>, RpcError> {
        if checks.is_empty() {
            return Ok(None);
        }
        log.read(move |store| {
            for (i, check) in checks.iter().enumerate() {
                if store.query(check, Some(after), 1, false)?.is_empty() {
                    return Ok(Some(i));
                }
            }
            Ok(None)
        })
        .await
        .map_err(internal)
    }

    /// The tasks' side of `tick`: deadlines, outlooks, `start_when`.
    pub(super) async fn sweep_tasks(&self, now: Instant) {
        for due in self.tasks.due(now) {
            match due {
                Due::Deadline(task) => {
                    let why = task.last.clone();
                    self.ended(&task, &why, CORE_ACTOR, None).await;
                }
                Due::OutlookMissing(task, quarter) => self.outlook_missing(&task, quarter).await,
                Due::Waiting(task) => {
                    let unmet = Self::unmet(&self.log, task.start_when.clone(), task.created_event)
                        .await
                        .unwrap_or(Some(0));
                    if unmet.is_none() && self.tasks.release(task.n).is_some() {
                        let summary = format!("{} start_when holds", task.node_id());
                        self.log
                            .record(Self::in_task(&task, CORE_ACTOR, "task.started", summary))
                            .await;
                        self.deliver(task.n).await;
                    }
                }
            }
        }
    }

    /// A client left: fail the open tasks it was doing.
    pub(super) async fn agent_gone(&self, info: &casca_proto::ClientInfo, reason: &str) {
        let why = |task: &Task| {
            format!(
                "{} disconnected ({reason}) while the task was {}{}",
                info.actor(),
                task.state,
                if task.last.is_empty() {
                    String::new()
                } else {
                    format!("; its last progress: {}", task.last)
                }
            )
        };
        for task in self.tasks.agent_gone(info.id, why) {
            let why = task.last.clone();
            self.ended(&task, &why, CORE_ACTOR, None).await;
        }
    }

    fn agents(&self) -> AgentsResult {
        let open = self.tasks.open_per_agent();
        let agents = self
            .registry
            .agents()
            .into_iter()
            .map(|(name, manifest, connected)| AgentInfo {
                open_tasks: open.get(&name).copied().unwrap_or_default(),
                kind: manifest.as_ref().map(|m| m.kind),
                role: manifest
                    .as_ref()
                    .map(|m| m.role.clone())
                    .unwrap_or_default(),
                owns: manifest.map(|m| m.owns.clone()).unwrap_or_default(),
                name,
                connected,
            })
            .collect();
        AgentsResult { agents }
    }

    /// Held calls: all for the person and the operator, a caller's own for
    /// anyone else.
    fn held(&self, who: &Who) -> HeldResult {
        let now = Instant::now();
        let calls = self.calls();
        let mut held: Vec<Held> = calls
            .pending
            .iter()
            .filter(|(_, c)| who.standing.steers() || c.caller == who.id)
            .filter_map(|(id, c)| {
                let hold = c.held.as_ref()?;
                let waited = now.duration_since(c.started);
                Some(Held {
                    id: *id,
                    method: c.method.clone(),
                    node: hold.node.clone(),
                    effect: hold.effect,
                    caller: c.caller_actor.clone(),
                    on_behalf_of: hold.on_behalf_of.clone(),
                    trace_id: c.trace_id.clone(),
                    waited_ms: u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
                    left_ms: u64::try_from(c.deadline.saturating_duration_since(now).as_millis())
                        .unwrap_or_default(),
                })
            })
            .collect();
        held.sort_unstable_by_key(|h| h.id);
        HeldResult { held }
    }

    /// Hold call `id` (registered, encoded) until it is decided: within
    /// [`MAX_HELD_CALLS`]; writes `approval.requested`.
    pub(super) async fn hold(
        &self,
        id: u64,
        hold: Hold,
        call: &casca_proto::Event,
    ) -> Result<(), RpcError> {
        let summary = {
            let mut calls = self.calls();
            if calls.pending.values().filter(|c| c.held.is_some()).count() >= MAX_HELD_CALLS {
                return Err(RpcError::new(
                    codes::LIMIT_EXCEEDED,
                    format!("{MAX_HELD_CALLS} calls are already held for approval"),
                ));
            }
            let Some(pending) = calls.pending.get_mut(&id) else {
                return Ok(());
            };
            let on = hold
                .node
                .as_ref()
                .map_or_else(String::new, |n| format!(" on {n}"));
            let summary = format!(
                "approval {id}: {}{on} ({}) by {} for {}; `casca approve {id}` or `casca deny {id}`",
                pending.method,
                hold.effect.as_str(),
                pending.caller_actor,
                hold.on_behalf_of
            );
            pending.held = Some(hold);
            pending.deadline = pending.started + HOLD_TIMEOUT;
            summary
        };
        self.log
            .record(NewEvent {
                trace_id: Some(call.trace_id.clone()),
                parent_id: Some(call.id),
                ..NewEvent::new(CORE_ACTOR, "approval.requested", summary)
            })
            .await;
        Ok(())
    }

    /// `approval.decide`: send the held call on, or fail it as denied.
    async fn decide(&self, who: &Who, params: Option<Value>) -> Result<(), RpcError> {
        let p = approval::Decide::decode(params)?;
        if !who.standing.steers() {
            return Err(RpcError::not_allowed(
                "only the person or the operator may decide an approval",
            ));
        }
        let unknown = || RpcError::invalid_params(format!("no call {} is held", p.id));
        if !p.allow {
            let call = {
                let mut calls = self.calls();
                match calls.pending.get(&p.id) {
                    Some(c) if c.held.is_some() => calls.pending.remove(&p.id),
                    _ => None,
                }
            };
            let call = call.ok_or_else(unknown)?;
            let message = match p.reason.as_str() {
                "" => format!("denied by {}", who.actor),
                reason => format!("denied by {}: {reason}", who.actor),
            };
            self.finish(
                call,
                Some(&who.actor),
                Err(RpcError::new(codes::DENIED, message)),
            )
            .await;
            return Ok(());
        }
        let (hold, provider, trace, event) = {
            let mut calls = self.calls();
            let call = calls.pending.get_mut(&p.id).ok_or_else(unknown)?;
            let hold = call.held.take().ok_or_else(unknown)?;
            call.deadline = Instant::now() + CALL_TIMEOUT;
            (
                hold,
                call.provider.unwrap_or_default(),
                call.trace_id.clone(),
                call.call_event_id,
            )
        };
        let summary = format!("approval {} granted by {}", p.id, who.actor);
        self.log
            .record(NewEvent {
                trace_id: Some(trace),
                parent_id: Some(event),
                ..NewEvent::new(who.actor.clone(), "approval.granted", summary)
            })
            .await;
        if let Err(failure) = self.send(provider, hold.line) {
            let call = self.calls().pending.remove(&p.id);
            if let Some(call) = call {
                self.finish(call, Some(CORE_ACTOR), Err(failure)).await;
            }
        }
        Ok(())
    }
}
