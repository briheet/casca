//! Decides who serves a method (an in-process `Service`, the client that
//! registered the capability, the plugin that owns the node, or for an ask
//! the agent that owns what it is about) and gets the answer back to the
//! caller either way. Owns the pending-call table with its deadlines, the
//! approval hold of `outward` calls, the `_meta` the core stamps on every
//! forwarded call, and the `rpc.call` / `rpc.result` log entries. The task
//! exchange is in `exchange`. Must not know about sockets, framing, or
//! what any interface method does.
//!
//! Locks: the pending-call table, the registry, the task book and the
//! event log each have their own lock. This module never holds two of
//! them at once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use casca_proto::methods::Method;
use casca_proto::methods::node::Changed;
use casca_proto::methods::runtime;
use casca_proto::{
    ClientInfo, Effect, MAX_LINE_BYTES, Message, Meta, Name, NodeId, RpcError, codes,
};
use serde_json::{Map, Value};
use tokio::time::Instant;
use tracing::Instrument;

use crate::log::EventLog;
use crate::problem::{Problem, ProblemKind};
use crate::registry::{Provider, Registry};
use crate::services::{Caller, FollowUp, Reply, Service};
use crate::store::{CORE_ACTOR, CallEdge, NewEvent};
use crate::tasks::Tasks;

mod exchange;

/// How long a provider has to answer a forwarded call before the caller gets
/// `CALL_TIMEOUT`. Long enough for a slow adapter action, short enough that a
/// stuck provider is noticed. The client library's own timeout is longer.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a call held for approval waits for the person or the operator.
/// Once allowed, the forwarded call gets [`CALL_TIMEOUT`] from then. A
/// caller that waits must allow for this (the client library's default
/// request timeout is 35 s; `Client::with_request_timeout` raises it).
pub(crate) const HOLD_TIMEOUT: Duration = casca_proto::methods::approval::HOLD_TIMEOUT;

/// Most forwarded calls awaiting a response at once, daemon-wide. With the
/// deadline above this bounds the table's memory.
const MAX_PENDING_CALLS: usize = 1024;
/// Most calls held for approval at once, daemon-wide.
pub(crate) const MAX_HELD_CALLS: usize = 32;

/// The caller id of calls the core makes itself (delivering an ask).
const CORE_CLIENT: u64 = 0;

pub(crate) struct Router {
    log: Arc<EventLog>,
    registry: Arc<Registry>,
    tasks: Arc<Tasks>,
    services: Vec<Box<dyn Service>>,
    calls: Mutex<Calls>,
}

/// Forwarded calls awaiting the provider's response, by forwarded request id.
#[derive(Default)]
struct Calls {
    next_id: u64,
    pending: HashMap<u64, PendingCall>,
}

/// A routed call from its `rpc.call` event until its `rpc.result`.
struct PendingCall {
    caller: u64,
    caller_actor: String,
    /// What the outcome is for: the caller's request, or a task's delivery.
    purpose: Purpose,
    /// `None` when there was no provider to forward to.
    provider: Option<u64>,
    provider_actor: String,
    method: String,
    call_event_id: i64,
    trace_id: String,
    started: Instant,
    /// When the core fails the call: [`CALL_TIMEOUT`] after it was sent,
    /// or [`HOLD_TIMEOUT`] after it was held.
    deadline: Instant,
    /// Set while the call waits for approval; its id is the forward id.
    held: Option<Hold>,
}

enum Purpose {
    /// Relay the outcome to the caller under its request id.
    Relay(Value),
    /// The core delivered task `n`'s ask; the outcome moves the task on.
    Deliver(u64),
}

/// A call held for approval: the encoded request, sent when allowed.
struct Hold {
    line: Vec<u8>,
    node: Option<NodeId>,
    effect: Effect,
    on_behalf_of: String,
}

/// A call to forward, once its provider is known.
struct Outgoing {
    caller: u64,
    caller_actor: String,
    purpose: Purpose,
    method: String,
    /// What `rpc.call` records.
    payload: Option<Value>,
    /// The params to send, without `_meta`.
    params: Map<String, Value>,
    /// The trace context the call continues.
    meta: Meta,
    on_behalf_of: String,
    provider: Found,
    node: Option<NodeId>,
}

/// A provider and the effect of the method on it, or why there is none.
type Found = Result<(ClientInfo, Option<Effect>), RpcError>;

enum Target<'a> {
    Local(&'a dyn Service),
    Remote { capability: &'a str, name: &'a str },
}

impl Router {
    pub(crate) fn new(
        log: Arc<EventLog>,
        registry: Arc<Registry>,
        tasks: Arc<Tasks>,
        services: Vec<Box<dyn Service>>,
    ) -> Self {
        Router {
            log,
            registry,
            tasks,
            services,
            calls: Mutex::default(),
        }
    }

    fn calls(&self) -> MutexGuard<'_, Calls> {
        self.calls
            .lock()
            .expect("pending-call mutex poisoned: a thread panicked while holding it")
    }

    pub(crate) fn registry(&self) -> &Registry {
        &self.registry
    }

    /// A service's namespace wins and cannot be provided by a client;
    /// anything else of the form `<capability>.<name>` is remote.
    fn resolve<'a>(&'a self, method: &'a str) -> Result<Target<'a>, RpcError> {
        let (namespace, name) = method.split_once('.').unwrap_or(("", method));
        if let Some(service) = self.services.iter().find(|s| s.namespace() == namespace) {
            return Ok(Target::Local(service.as_ref()));
        }
        if namespace.is_empty() || name.is_empty() {
            return Err(RpcError::method_not_found(method));
        }
        Ok(Target::Remote {
            capability: namespace,
            name,
        })
    }

    /// Handle a request (`id` present) or a notification (`id` absent).
    ///
    /// A request always gets exactly one response under `id`: now for a
    /// local service or an error, later for a remote provider. A notification
    /// is served by a local service with its result discarded; it is never
    /// forwarded. Returns work the connection must run after the reply.
    ///
    /// Runs in a `call` span naming the client, the method and, once known,
    /// the trace, so that whatever is logged while serving it says so.
    pub(crate) async fn dispatch(
        &self,
        caller: &Caller,
        id: Option<Value>,
        method: &str,
        params: Option<Value>,
    ) -> Option<FollowUp> {
        let span = tracing::info_span!(
            "call",
            client = caller.id,
            method,
            trace = tracing::field::Empty
        );
        self.serve(caller, id, method, params)
            .instrument(span)
            .await
    }

    async fn serve(
        &self,
        caller: &Caller,
        id: Option<Value>,
        method: &str,
        params: Option<Value>,
    ) -> Option<FollowUp> {
        let outcome = if exchange::serves(method) {
            // The exchange changes tasks and holds: never for a notification.
            id.as_ref()?;
            self.exchange(caller, method, params)
                .await
                .map(|result| Reply {
                    result,
                    follow_up: None,
                })
        } else {
            match (self.resolve(method), &id) {
                (Ok(Target::Local(service)), _) => service.call(caller, method, params).await,
                (Ok(Target::Remote { capability, name }), Some(id)) => {
                    self.forward(caller, id, method, capability, name, params)
                        .await;
                    return None;
                }
                (Ok(Target::Remote { .. }), None) => return None,
                (Err(e), _) => Err(e),
            }
        };
        // A notification's outcome, including any follow-up, is discarded.
        let id = id?;
        let (result, follow_up) = match outcome {
            Ok(reply) => (Ok(reply.result), reply.follow_up),
            // Say which call failed; the internal-error text stays fixed (SEC-7).
            Err(mut e) if e.code != codes::INTERNAL_ERROR => {
                e.message = format!("{method}: {}", e.message);
                (Err(e), None)
            }
            Err(e) => (Err(e), None),
        };
        // If this is refused the caller's queue is full or gone, and the
        // caller is being disconnected (outbox policy).
        caller.out.send(Message::Response { id, result });
        follow_up
    }

    /// A client sent a response: it answers a call forwarded to it. Waits only
    /// for space in the event log's queue, never for another client. Only the
    /// provider the call was forwarded to may answer it (SEC-10), and not
    /// while the call is held.
    pub(crate) async fn response(&self, from: u64, id: &Value, result: Result<Value, RpcError>) {
        let call = {
            let mut calls = self.calls();
            match id.as_u64() {
                Some(id)
                    if calls
                        .pending
                        .get(&id)
                        .is_some_and(|c| c.provider == Some(from) && c.held.is_none()) =>
                {
                    calls.pending.remove(&id)
                }
                _ => None,
            }
        };
        if let Some(call) = call {
            self.finish(call, None, result).await;
        }
    }

    /// Record that a client sent a line that is not a message. `error` is
    /// the parse error, already bounded by `Message::parse`.
    pub(crate) async fn malformed(&self, id: u64, error: &str) {
        let actor = self.registry.actor(id);
        let summary = format!("{actor} sent a malformed line: {error}");
        let problem = Problem::new(ProblemKind::MalformedLine, actor.clone(), summary.clone());
        self.log
            .record(NewEvent {
                problem: Some(problem),
                ..NewEvent::new(CORE_ACTOR, "peer.malformed", summary)
            })
            .await;
    }

    /// Drop the client, fail the tasks it was doing, every forwarded call
    /// it still owed a response to, and its calls held for approval.
    /// `leave` says who ended the connection; `reason` says why.
    pub(crate) async fn disconnect(&self, id: u64, reason: &str, leave: Leave) {
        // Registry first: see the ordering note in `start`.
        let Some((info, announced, removed)) = self.registry.remove(id) else {
            return;
        };
        if let Some(removed) = removed {
            self.log
                .record(Self::node_changed(&info.actor(), &removed))
                .await;
        }
        self.agent_gone(&info, reason).await;
        let owed = self.take_calls(|call| call.provider == Some(id));
        let methods: Vec<String> = owed.iter().map(|c| c.method.clone()).collect();
        let message = match leave {
            Leave::Shutdown => "the daemon shut down before the provider responded",
            Leave::Closed | Leave::Dropped => "provider disconnected before responding",
        };
        for call in owed {
            let gone = RpcError::new(codes::PROVIDER_GONE, message);
            self.finish(call, Some(CORE_ACTOR), Err(gone)).await;
        }
        for call in self.take_calls(|call| call.caller == id && call.held.is_some()) {
            let gone = RpcError::new(codes::DENIED, "the caller left while the call was held");
            self.finish(call, Some(CORE_ACTOR), Err(gone)).await;
        }
        let actor = info.actor();
        let problem = if leave == Leave::Dropped {
            let summary = format!("{} {actor} disconnected by the core: {reason}", info.kind);
            Some(Problem::new(
                ProblemKind::ClientDropped,
                format!("{} {reason}", info.name),
                summary,
            ))
        } else if leave == Leave::Closed && !methods.is_empty() {
            let summary = format!(
                "provider {actor} disconnected ({reason}) with {} calls pending: {}",
                methods.len(),
                methods.join(", ")
            );
            Some(Problem::new(
                ProblemKind::ProviderLost,
                info.name.as_str(),
                summary,
            ))
        } else {
            None
        };
        if announced || problem.is_some() {
            let summary = format!("{}: {reason}", info.kind);
            self.log
                .record(NewEvent {
                    problem,
                    ..NewEvent::new(actor, "client.disconnected", summary)
                })
                .await;
        }
    }

    /// Run the deadlines: forwarded calls (`expire`) and tasks (budgets,
    /// outlooks, `start_when`). Called periodically by the daemon.
    pub(crate) async fn tick(&self, now: Instant) {
        self.expire(now).await;
        self.sweep_tasks(now).await;
    }

    /// Fail every forwarded call past its deadline (ASYNC-10); a held call
    /// fails as not approved.
    pub(crate) async fn expire(&self, now: Instant) {
        for call in self.take_calls(|call| now >= call.deadline) {
            let error = if call.held.is_some() {
                let secs = HOLD_TIMEOUT.as_secs();
                RpcError::new(codes::DENIED, format!("not approved within {secs}s"))
            } else {
                let secs = CALL_TIMEOUT.as_secs();
                let message = format!("provider did not answer within {secs}s");
                RpcError::new(codes::CALL_TIMEOUT, message)
            };
            self.finish(call, Some(CORE_ACTOR), Err(error)).await;
        }
    }

    /// Remove and return the pending calls that match, oldest first.
    fn take_calls(&self, matches: impl Fn(&PendingCall) -> bool) -> Vec<PendingCall> {
        let mut calls = self.calls();
        let mut ids: Vec<u64> = calls
            .pending
            .iter()
            .filter(|(_, c)| matches(c))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| calls.pending.remove(&id))
            .collect()
    }

    /// The `node.changed` event for `changed`, attributed to `actor`.
    pub(crate) fn node_changed(actor: &str, changed: &Changed) -> NewEvent {
        let summary = format!(
            "{}: {} added, {} removed, {} changed{}",
            changed.plugin,
            changed.added.len(),
            changed.removed.len(),
            changed.changed.len(),
            if changed.more {
                " (lists cut at 20)"
            } else {
                ""
            }
        );
        NewEvent {
            payload: serde_json::to_value(changed).ok(),
            ..NewEvent::new(actor, "node.changed", summary)
        }
    }

    /// Who serves `method` for this call: the owner of the node in
    /// `params.node` if there is one (node routing, docs/plugins.md), else
    /// the client that registered the capability. With the caller's actor
    /// and the node.
    fn provider(
        &self,
        caller: &Caller,
        method: &str,
        capability: &str,
        name: &str,
        params: Option<&Value>,
    ) -> (Found, String, Option<NodeId>) {
        let node = params.and_then(|p| p.get("node")).map(|node| {
            serde_json::from_value::<NodeId>(node.clone())
                .map_err(|_invalid| RpcError::invalid_params("node: ids are `<plugin>/<local id>`"))
        });
        let (found, actor) = match &node {
            Some(Ok(id)) => self.registry.node_provider(caller.id, id, capability, name),
            _ => self.registry.provider(caller.id, capability, name),
        };
        let provider = match (found, &node) {
            (_, Some(Err(bad))) => Err(bad.clone()),
            (Provider::Found(info, effect), _) => Ok((info, effect)),
            (Provider::MethodNotServed, Some(Ok(id))) => Err(RpcError::new(
                codes::METHOD_NOT_FOUND,
                format!("node {id} does not support {method}"),
            )),
            (Provider::NoNode, Some(Ok(id))) => Err(RpcError::no_node(id)),
            (Provider::MethodNotServed, _) => Err(RpcError::method_not_found(method)),
            (Provider::None | Provider::NoNode, _) => {
                let message = format!("no provider for capability `{capability}`");
                Err(RpcError::new(codes::NO_PROVIDER, message))
            }
        };
        (provider, actor, node.and_then(Result::ok))
    }

    /// Find the provider of a caller's request and forward it.
    async fn forward(
        &self,
        caller: &Caller,
        request_id: &Value,
        method: &str,
        capability: &str,
        name: &str,
        params: Option<Value>,
    ) {
        let (provider, caller_actor, node) =
            self.provider(caller, method, capability, name, params.as_ref());
        // Starting and stopping agents is the person's or the operator's
        // decision, like budgets.
        let steering = [runtime::Start::NAME, runtime::Stop::NAME].contains(&method);
        let provider = match provider {
            Ok(_) if steering && !self.registry.caller(caller.id).1.steers() => Err(
                RpcError::not_allowed(format!("only the person or the operator may call {method}")),
            ),
            provider => provider,
        };
        let forwarded = params.as_ref().and_then(Value::as_object).cloned();
        let provider = match (&params, provider) {
            (Some(_), Ok(_)) if forwarded.is_none() => {
                Err(RpcError::invalid_params("must be an object"))
            }
            (_, provider) => provider,
        };
        // A malformed `_meta` fails the call; it is logged in a trace of its own.
        let (meta, provider) = match forwarded.as_ref().map(Meta::from_params).transpose() {
            Ok(meta) => (meta.unwrap_or_default(), provider),
            Err(bad) => (Meta::default(), provider.and(Err(bad))),
        };
        let on_behalf_of = meta
            .trace_id
            .as_ref()
            .and_then(|t| self.tasks.parent(caller.id, t.as_str(), Instant::now()))
            .map_or_else(|| caller_actor.clone(), |p| p.on_behalf_of);
        self.start(Outgoing {
            caller: caller.id,
            caller_actor,
            purpose: Purpose::Relay(request_id.clone()),
            method: method.into(),
            payload: params,
            params: forwarded.unwrap_or_default(),
            meta,
            on_behalf_of,
            provider,
            node,
        })
        .await;
    }

    /// Log `rpc.call`, then send to the provider, or hold an `outward` call
    /// for approval. Every outcome ends in `finish`, now (no provider, bad
    /// params, a limit) or when the provider answers, leaves or times out,
    /// or the hold is decided.
    async fn start(&self, out: Outgoing) {
        let provider_name = match &out.provider {
            Ok((p, Some(effect))) => format!("{} ({})", p.name, effect.as_str()),
            Ok((p, None)) => p.name.to_string(),
            Err(_) => "none".into(),
        };
        let appended = self
            .log
            .append(NewEvent {
                actor: out.caller_actor.clone(),
                kind: "rpc.call".into(),
                summary: format!("{} -> {provider_name}", out.method),
                payload: out.payload,
                trace_id: out.meta.trace_id.map(Into::into),
                parent_id: out.meta.parent_id,
                edge: CallEdge::Start,
                problem: None,
            })
            .await;
        let call = match (appended, &out.purpose) {
            (Ok(call), _) => call,
            (Err(e), Purpose::Relay(request_id)) => {
                let failed = crate::services::internal(format!("logging rpc.call: {e:#}"));
                if let Some(caller) = self.registry.outbox(out.caller) {
                    caller.send(Message::Response {
                        id: request_id.clone(),
                        result: Err(failed),
                    });
                }
                return;
            }
            (Err(e), Purpose::Deliver(_)) => {
                // Not delivered: the task's deadline ends it.
                tracing::error!(error = format!("{e:#}"), "logging rpc.call of a delivery");
                return;
            }
        };
        tracing::Span::current().record("trace", call.trace_id.as_str());
        let mut pending = PendingCall {
            caller: out.caller,
            caller_actor: out.caller_actor.clone(),
            purpose: out.purpose,
            provider: None,
            provider_actor: "none".into(),
            method: out.method.clone(),
            call_event_id: call.id,
            trace_id: call.trace_id.clone(),
            started: Instant::now(),
            deadline: Instant::now() + CALL_TIMEOUT,
            held: None,
        };
        let (provider, effect) = match out.provider {
            Ok(found) => found,
            Err(refused) => return self.finish(pending, Some(CORE_ACTOR), Err(refused)).await,
        };
        (pending.provider, pending.provider_actor) = (Some(provider.id), provider.actor());
        let registered = {
            let mut calls = self.calls();
            if calls.pending.len() < MAX_PENDING_CALLS {
                calls.next_id += 1;
                let forward_id = calls.next_id;
                calls.pending.insert(forward_id, pending);
                Ok(forward_id)
            } else {
                Err(pending)
            }
        };
        let forward_id = match registered {
            Ok(forward_id) => forward_id,
            Err(pending) => {
                let full = RpcError::new(codes::LIMIT_EXCEEDED, "too many calls are pending");
                return self.finish(pending, Some(CORE_ACTOR), Err(full)).await;
            }
        };
        // Events the provider emits with this `_meta` hang off the call
        // event. `from` and `for` replace whatever the caller sent.
        let mut params = out.params;
        Meta {
            // Generated or given by a peer as a `Name`, so always valid.
            trace_id: Name::new(call.trace_id.clone()).ok(),
            parent_id: Some(call.id),
            from: Some(out.caller_actor.clone()),
            on_behalf_of: Some(out.on_behalf_of.clone()),
        }
        .write_to(&mut params);
        // Ordering: the call is registered before we check the provider is
        // still connected, and `disconnect` unregisters the client before it
        // collects that client's calls. So a call can never stay pending on a
        // provider that is gone; whoever takes it from the table fails it.
        // Encoded here, once, so that a request the `_meta` makes longer
        // than the line cap fails now instead of never reaching the provider.
        let mut line = Vec::new();
        Message::Request {
            id: forward_id.into(),
            method: out.method.clone(),
            params: Some(Value::Object(params)),
        }
        .encode(&mut line);
        let failure = if line.len() > MAX_LINE_BYTES + 1 {
            RpcError::new(
                codes::LIMIT_EXCEEDED,
                format!(
                    "forwarded request of {} bytes is over the {MAX_LINE_BYTES}-byte line cap",
                    line.len() - 1
                ),
            )
        } else if effect == Some(Effect::Outward) {
            let hold = Hold {
                line,
                node: out.node,
                effect: Effect::Outward,
                on_behalf_of: out.on_behalf_of,
            };
            match self.hold(forward_id, hold, &call).await {
                Ok(()) => return,
                Err(full) => full,
            }
        } else {
            match self.send(provider.id, line) {
                Ok(()) => return,
                Err(failure) => failure,
            }
        };
        let call = self.calls().pending.remove(&forward_id);
        if let Some(call) = call {
            self.finish(call, Some(CORE_ACTOR), Err(failure)).await;
        }
    }

    /// Offer an encoded request to its provider. Never waits (ASYNC-6): a
    /// provider that is gone or whose queue is full fails the call instead
    /// of blocking the caller's connection.
    fn send(&self, provider: u64, line: Vec<u8>) -> Result<(), RpcError> {
        match self.registry.outbox(provider) {
            Some(out) if out.offer(line.into()) => Ok(()),
            Some(_busy) => Err(RpcError::new(
                codes::LIMIT_EXCEEDED,
                format!("provider {} is busy", self.registry.actor(provider)),
            )),
            None => Err(RpcError::new(
                codes::PROVIDER_GONE,
                "provider disconnected before responding",
            )),
        }
    }

    /// Log `rpc.result` and relay the outcome to the caller under its own
    /// id, or move the delivered task on. `by` is who decided the outcome:
    /// the core, a person denying it, or (`None`) the provider. A failure is
    /// a problem; one the core decided also tells the caller which call and
    /// trace it was.
    async fn finish(
        &self,
        call: PendingCall,
        by: Option<&str>,
        mut result: Result<Value, RpcError>,
    ) {
        let ms = call.started.elapsed().as_millis();
        let relay = match &call.purpose {
            Purpose::Relay(_) => Some(self.registry.outbox(call.caller)),
            Purpose::Deliver(_) => None,
        };
        let caller_gone = matches!(relay, Some(None));
        let (summary, payload, problem) = match &mut result {
            // Nobody received it: the trace must not say ok.
            Ok(value) if caller_gone => (
                format!("{} ok {ms}ms, but the caller had gone", call.method),
                Some(value.clone()).filter(|v| !v.is_null()),
                Some(Problem::new(
                    ProblemKind::CallOrphaned,
                    call.method.clone(),
                    format!(
                        "{} for {} -> {}: answered after the caller disconnected",
                        call.method, call.caller_actor, call.provider_actor
                    ),
                )),
            ),
            Ok(value) => (
                format!("{} ok {ms}ms", call.method),
                Some(value.clone()).filter(|v| !v.is_null()),
                None,
            ),
            Err(e) => {
                let kind = match e.code {
                    codes::CALL_TIMEOUT => ProblemKind::CallTimeout,
                    codes::DENIED => ProblemKind::CallDenied,
                    _ => ProblemKind::CallFailed,
                };
                let problem = Problem::new(
                    kind,
                    format!("{} {}", call.method, e.code),
                    format!(
                        "{} for {} -> {}: {} ({})",
                        call.method, call.caller_actor, call.provider_actor, e.message, e.code
                    ),
                );
                let summary = format!("{} error {ms}ms: {}", call.method, e.message);
                // The error object always serialises; `ok()` only satisfies the type.
                let payload = serde_json::to_value(&*e).ok();
                if by.is_some() {
                    e.message = format!(
                        "{} ({} for {}, trace {})",
                        e.message, call.method, call.caller_actor, call.trace_id
                    );
                }
                (summary, payload, Some(problem))
            }
        };
        self.log
            .record(NewEvent {
                payload,
                trace_id: Some(call.trace_id),
                parent_id: Some(call.call_event_id),
                edge: CallEdge::End,
                problem,
                ..NewEvent::new(by.unwrap_or(&call.provider_actor), "rpc.result", summary)
            })
            .await;
        match (call.purpose, relay) {
            (Purpose::Deliver(n), _) => self.delivered(n, &call.provider_actor, result).await,
            // If this is refused the caller's queue is full: the caller is
            // disconnected and sees its pending requests fail (outbox policy).
            (Purpose::Relay(id), Some(Some(out))) => {
                out.send(Message::Response { id, result });
            }
            (Purpose::Relay(_), _) => {}
        }
    }
}

/// Who ended a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Leave {
    /// The peer, or a write failure.
    Closed,
    /// The core, because of the client's behaviour.
    Dropped,
    /// The daemon is shutting down.
    Shutdown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbox::{Frame, Outbox, Outgoing};
    use crate::services::{BoxFuture, Reply};
    use crate::store::Store;
    use casca_proto::methods::hello::HelloParams;
    use casca_proto::{Capability, ClientKind, Filter};
    use serde_json::json;

    /// A second `Service` implementation: echoes its params.
    struct Echo;

    impl Service for Echo {
        fn namespace(&self) -> &'static str {
            "echo"
        }
        fn call<'a>(
            &'a self,
            _: &'a Caller,
            method: &'a str,
            params: Option<Value>,
        ) -> BoxFuture<'a, Result<Reply, RpcError>> {
            Box::pin(async move {
                match method {
                    "echo.say" => Ok(Reply {
                        result: params.unwrap_or(Value::Null),
                        follow_up: None,
                    }),
                    _ => Err(RpcError::method_not_found(method)),
                }
            })
        }
    }

    fn router() -> Router {
        let log = Arc::new(EventLog::start(Store::open_in_memory().unwrap()).unwrap());
        Router::new(
            log,
            Arc::new(Registry::new(vec!["echo"])),
            Arc::default(),
            vec![Box::new(Echo)],
        )
    }

    fn join(router: &Router, name: &str, capability: &str) -> (Caller, Outgoing) {
        let (out, outgoing) = Outbox::channel();
        let id = router.registry().add(out.clone());
        let capabilities = vec![Capability {
            name: casca_proto::Name::new(capability).unwrap(),
            methods: vec![],
            events: vec![],
        }];
        // The person, so that no scope hides another's nodes.
        let kind = if name == "casca" {
            ClientKind::Cli
        } else {
            ClientKind::Agent
        };
        let hello = HelloParams {
            name: casca_proto::Name::new(name).unwrap(),
            kind,
            version: String::new(),
            capabilities,
        };
        router.registry().identify(id, hello);
        (Caller { id, out }, outgoing)
    }

    /// The next queued message; panics if nothing is queued.
    fn next(outgoing: &mut Outgoing) -> Message {
        match outgoing.try_next().expect("a message is queued") {
            Frame::Message(message) => message,
            Frame::Encoded(line) => Message::parse(&line).unwrap(),
        }
    }

    fn error_reply(outgoing: &mut Outgoing) -> (Value, i64) {
        let Message::Response { id, result: Err(e) } = next(outgoing) else {
            panic!("expected an error response")
        };
        (id, e.code)
    }

    async fn call(router: &Router, caller: &Caller, id: &str, method: &str, params: Option<Value>) {
        let dispatch = router.dispatch(caller, Some(json!(id)), method, params);
        tokio::time::timeout(Duration::from_secs(5), dispatch)
            .await
            .expect("dispatch does not wait on peers");
    }

    #[test]
    fn resolves_local_namespace_remote_capability_or_nothing() {
        let router = router();
        assert!(matches!(router.resolve("echo.say"), Ok(Target::Local(_))));
        assert!(matches!(
            router.resolve("echo.unknown"),
            Ok(Target::Local(_))
        ));
        assert!(matches!(
            router.resolve("window.list.all"),
            Ok(Target::Remote {
                capability: "window",
                name: "list.all"
            })
        ));
        for method in ["bogus", "window.", ".list", ""] {
            assert_eq!(
                router.resolve(method).err().unwrap().code,
                codes::METHOD_NOT_FOUND,
                "{method}"
            );
        }
    }

    #[tokio::test]
    async fn local_and_remote_calls_both_answer_under_the_callers_id() {
        let router = router();
        let (caller, mut caller_out) = join(&router, "caller", "none");
        let (provider, mut provider_out) = join(&router, "wm", "window");

        call(&router, &caller, "a", "echo.say", Some(json!({"hi": 1}))).await;
        assert_eq!(
            next(&mut caller_out),
            Message::Response {
                id: json!("a"),
                result: Ok(json!({"hi": 1}))
            }
        );
        call(&router, &caller, "b", "echo.unknown", None).await;
        call(&router, &caller, "c", "audio.play", None).await;
        assert_eq!(
            error_reply(&mut caller_out),
            (json!("b"), codes::METHOD_NOT_FOUND)
        );
        assert_eq!(
            error_reply(&mut caller_out),
            (json!("c"), codes::NO_PROVIDER)
        );

        call(
            &router,
            &caller,
            "d",
            "window.list",
            Some(json!({"screen": 1})),
        )
        .await;
        let Message::Request {
            id: forward_id,
            method,
            params,
        } = next(&mut provider_out)
        else {
            panic!()
        };
        let params = params.unwrap();
        assert_eq!(
            (method.as_str(), &params["screen"]),
            ("window.list", &json!(1))
        );
        // A response from anyone but the provider is ignored.
        router
            .response(caller.id, &forward_id, Ok(json!("forged")))
            .await;
        router
            .response(provider.id, &forward_id, Ok(json!(["w1"])))
            .await;
        assert_eq!(
            next(&mut caller_out),
            Message::Response {
                id: json!("d"),
                result: Ok(json!(["w1"]))
            }
        );

        let trace = Filter {
            kind_prefix: None,
            trace_id: params["_meta"]["trace_id"]
                .as_str()
                .map(|t| casca_proto::Name::new(t).unwrap()),
        };
        let events = router
            .log
            .read(move |store| store.query(&trace, None, 10, false))
            .await
            .unwrap();
        assert_eq!(
            events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["rpc.call", "rpc.result"]
        );
        assert_eq!(params["_meta"]["parent_id"], events[0].id);

        // A provider that leaves fails its pending calls.
        call(&router, &caller, "e", "window.list", None).await;
        router
            .disconnect(provider.id, "closed", Leave::Closed)
            .await;
        assert_eq!(
            error_reply(&mut caller_out),
            (json!("e"), codes::PROVIDER_GONE)
        );
    }

    #[tokio::test]
    async fn notifications_reach_local_services_only_and_get_no_reply() {
        let router = router();
        let (caller, mut caller_out) = join(&router, "caller", "none");
        let (_provider, mut provider_out) = join(&router, "wm", "window");
        for method in ["echo.say", "echo.unknown", "window.list", "bogus"] {
            assert!(router.dispatch(&caller, None, method, None).await.is_none());
        }
        assert!(caller_out.try_next().is_none() && provider_out.try_next().is_none());
    }

    /// ASYNC-10: a provider that never answers no longer leaves the caller
    /// waiting and the call in the table forever.
    #[tokio::test]
    async fn unanswered_call_times_out_and_is_removed() {
        let router = router();
        let (caller, mut caller_out) = join(&router, "caller", "none");
        let (provider, mut provider_out) = join(&router, "wm", "window");
        call(&router, &caller, "slow", "window.list", None).await;
        let Message::Request { id: forward_id, .. } = next(&mut provider_out) else {
            panic!()
        };

        // `expire` is given the time, so the test does not wait 30 s.
        let deadline = Instant::now() + CALL_TIMEOUT;
        router.expire(deadline - Duration::from_secs(1)).await;
        assert!(
            caller_out.try_next().is_none(),
            "not expired before the deadline"
        );

        router.expire(deadline).await;
        assert_eq!(
            error_reply(&mut caller_out),
            (json!("slow"), codes::CALL_TIMEOUT)
        );
        assert!(router.calls().pending.is_empty());
        let only_results = Filter {
            kind_prefix: Some("rpc.result".into()),
            trace_id: None,
        };
        let results = router
            .log
            .read(move |store| store.query(&only_results, None, 10, false))
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        let summary = &results[0].summary;
        assert!(
            summary.starts_with("window.list error ")
                && summary.ends_with("provider did not answer within 30s")
        );
        assert_eq!(results[0].actor, "core");
        let problems = router
            .log
            .read(|store| store.problems(None, 20))
            .await
            .unwrap();
        let timeout = &problems.problems[0];
        assert_eq!(
            (timeout.kind.as_str(), timeout.event_id),
            ("call.timeout", results[0].id)
        );
        assert_eq!(
            timeout.summary,
            "window.list for caller#1 -> wm#2: provider did not answer within 30s (-32003)"
        );

        // The late answer is ignored: the caller gets exactly one response.
        router
            .response(provider.id, &forward_id, Ok(json!("late")))
            .await;
        assert!(caller_out.try_next().is_none());
    }

    /// ASYNC-6: forwarding and answering never wait on another client's queue.
    #[tokio::test]
    async fn a_full_queue_fails_the_call_instead_of_blocking() {
        let router = router();
        let (caller, mut caller_out) = join(&router, "caller", "none");
        let (provider, mut provider_out) = join(&router, "wm", "window");

        // The provider stops reading: once its queue is full, calls fail as
        // "busy". The provider itself is not disconnected for it.
        let mut sent = 0;
        while caller_out.try_next().is_none() {
            call(&router, &caller, "c", "window.list", None).await;
            sent += 1;
            assert!(sent <= 10_000, "the provider's queue never filled");
        }
        call(&router, &caller, "busy", "window.list", None).await;
        assert_eq!(
            error_reply(&mut caller_out),
            (json!("busy"), codes::LIMIT_EXCEEDED)
        );
        assert_eq!(
            router.calls().pending.len(),
            sent - 1,
            "refused calls are not left pending"
        );
        let overflowed = tokio::time::timeout(Duration::from_millis(50), provider.out.overflowed());
        assert!(
            overflowed.await.is_err(),
            "the provider must not be told to close"
        );
        // What was queued for the provider before that is intact.
        let Message::Request { id: forward_id, .. } = next(&mut provider_out) else {
            panic!()
        };

        // The caller stops reading: the provider's answer does not block,
        // and the caller is told to close.
        while caller.out.send(Message::Notification {
            method: "filler".into(),
            params: None,
        }) {}
        router
            .response(provider.id, &forward_id, Ok(json!("answer")))
            .await;
        tokio::time::timeout(Duration::from_secs(5), caller.out.overflowed())
            .await
            .expect("caller told to close");
        assert_eq!(
            router.calls().pending.len(),
            sent - 2,
            "the answered call left the table"
        );
    }

    /// A held call waits for approval up to `HOLD_TIMEOUT`, not the call
    /// deadline; undecided it fails as not approved.
    #[tokio::test]
    async fn a_held_call_has_its_own_deadline() {
        let router = router();
        let (caller, mut caller_out) = join(&router, "casca", "none");
        let (mail, mut mail_out) = join(&router, "mail", "unused");
        let send = casca_proto::Interface {
            name: casca_proto::Name::new("x-mail").unwrap(),
            version: 1,
            methods: vec![casca_proto::Supported {
                name: casca_proto::Name::new("send").unwrap(),
                effect: Effect::Outward,
            }],
        };
        let node = casca_proto::Node::new(
            casca_proto::Name::new("inbox").unwrap(),
            casca_proto::Name::new("mailbox").unwrap(),
            "",
        )
        .with(send);
        router.registry().publish(mail.id, vec![node]).unwrap();
        call(
            &router,
            &caller,
            "h",
            "x-mail.send",
            Some(json!({"node": "mail/inbox"})),
        )
        .await;
        let held_at = Instant::now();
        router.expire(held_at + CALL_TIMEOUT * 2).await;
        assert!(
            caller_out.try_next().is_none(),
            "still held after the call deadline"
        );
        assert!(mail_out.try_next().is_none(), "the provider never saw it");
        router.expire(held_at + HOLD_TIMEOUT).await;
        let Message::Response { id, result: Err(e) } = next(&mut caller_out) else {
            panic!("expected an error")
        };
        assert_eq!((id, e.code), (json!("h"), codes::DENIED));
        assert!(
            e.message.starts_with("not approved within 600s"),
            "{}",
            e.message
        );
    }
}
