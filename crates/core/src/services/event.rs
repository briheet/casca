//! The `event.*` methods: emit, query, get, subscribe. Translates between
//! wire params and the event log, and limits what an agent reads to its
//! scope (docs/agents.md). Must not know about routing or sockets.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use casca_proto::methods::event::{
    EVENT_NOTIFICATION, Emit, EmitResult, Get, GetResult, Query, QueryResult, Subscribe,
    SubscribeResult,
};
use casca_proto::methods::{Method, runtime};
use casca_proto::{Event, Message, Name, RpcError, codes};
use serde_json::Value;

use super::{BoxFuture, Caller, Reply, Service, internal};
use crate::log::EventLog;
use crate::problem::{Problem, ProblemKind};
use crate::registry::{Registry, Standing};
use crate::store::{CORE_ACTOR, NewEvent};
use crate::tasks::Tasks;

/// The namespace this service owns; clients cannot register it as a capability.
pub(crate) const NAMESPACE: &str = "event";

/// Rows `event.query` returns when the peer gives no limit.
const QUERY_DEFAULT_LIMIT: usize = 100;
/// Most rows `event.query` returns, whatever the peer asks for.
const QUERY_MAX_LIMIT: usize = 1000;
/// Most rows one `event.query` of an agent reads before keeping those in
/// its scope: matches further away need another query from a later id.
const MAX_SCOPED_SCAN: usize = 5000;
/// Kind prefixes only the core writes: `event.emit` refuses them.
const CORE_KINDS: [&str; 3] = ["task.", "approval.", "manifest."];

pub(crate) struct EventService {
    log: Arc<EventLog>,
    registry: Arc<Registry>,
    tasks: Arc<Tasks>,
    newest: Arc<Newest>,
}

/// What an agent may read: events by itself, what it owns and its grants,
/// and the traces of the tasks it does or asked for.
struct Scope {
    client: u64,
    names: Vec<Name>,
    traces: HashSet<String>,
}

impl Scope {
    fn sees(&self, event: &Event) -> bool {
        let name = event
            .actor
            .rsplit_once('#')
            .map_or(event.actor.as_str(), |(n, _)| n);
        self.names.iter().any(|n| n == name) || self.traces.contains(&event.trace_id)
    }

    /// Like `sees`, reading the task traces again first if the event's
    /// trace is not known yet: a live stream gains traces as tasks start.
    fn sees_now(&mut self, event: &Event, tasks: &Tasks) -> bool {
        if !self.sees(event) {
            self.traces = tasks.traces(self.client);
        }
        self.sees(event)
    }
}

impl Service for EventService {
    fn namespace(&self) -> &'static str {
        NAMESPACE
    }

    fn call<'a>(
        &'a self,
        caller: &'a Caller,
        method: &'a str,
        params: Option<Value>,
    ) -> BoxFuture<'a, Result<Reply, RpcError>> {
        Box::pin(async move {
            match method {
                Emit::NAME => Reply::of::<Emit>(self.emit(caller, params).await?),
                Query::NAME => {
                    let p = Query::decode(params)?;
                    let limit = p.limit.unwrap_or(QUERY_DEFAULT_LIMIT).min(QUERY_MAX_LIMIT);
                    let scope = self.scope(caller);
                    let read = if scope.is_some() {
                        MAX_SCOPED_SCAN
                    } else {
                        limit
                    };
                    let mut events = self
                        .log
                        .read(move |store| store.query(&p.filter, p.after_id, read, p.last))
                        .await
                        .map_err(internal)?;
                    if let Some(scope) = scope {
                        events.retain(|e| scope.sees(e));
                        let cut = if p.last {
                            events.len().saturating_sub(limit)
                        } else {
                            0
                        };
                        events.drain(..cut);
                        events.truncate(limit);
                    }
                    Reply::of::<Query>(QueryResult { events })
                }
                Get::NAME => {
                    let p = Get::decode(params)?;
                    let id = p.id;
                    let scope = self.scope(caller);
                    match self
                        .log
                        .read(move |store| store.get(id))
                        .await
                        .map_err(internal)?
                        .filter(|(event, _)| scope.is_none_or(|s| s.sees(event)))
                    {
                        Some((event, payload)) => Reply::of::<Get>(GetResult { event, payload }),
                        None => Err(RpcError::new(
                            codes::INVALID_PARAMS,
                            format!("no event with id {}", p.id),
                        )),
                    }
                }
                Subscribe::NAME => self.subscribe(caller, params).await,
                _ => Err(RpcError::method_not_found(method)),
            }
        })
    }
}

impl EventService {
    pub(crate) fn new(log: Arc<EventLog>, registry: Arc<Registry>, tasks: Arc<Tasks>) -> Self {
        EventService {
            log,
            registry,
            tasks,
            newest: Arc::default(),
        }
    }

    /// The caller's scope if it is an agent; `None` sees everything.
    fn scope(&self, caller: &Caller) -> Option<Scope> {
        let (_, standing) = self.registry.caller(caller.id);
        let names = standing.scope()?.to_vec();
        Some(Scope {
            client: caller.id,
            names,
            traces: self.tasks.traces(caller.id),
        })
    }

    /// The plugin id, if `kind` is `<id>.unavailable` from a plugin whose
    /// `hello` name is `<id>` or starts with `<id>.`: what it depends on
    /// (an app, a server) cannot be reached.
    fn unavailable(&self, caller: &Caller, kind: &str) -> Option<String> {
        let info = self.registry.info(caller.id)?;
        let id = kind.strip_suffix(".unavailable")?;
        let name = info.name.as_str();
        let own = name == id
            || name
                .strip_prefix(id)
                .is_some_and(|rest| rest.starts_with('.'));
        (info.kind == casca_proto::ClientKind::Plugin && own).then(|| id.to_string())
    }

    async fn emit(&self, caller: &Caller, params: Option<Value>) -> Result<EmitResult, RpcError> {
        let p = Emit::decode(params)?;
        if CORE_KINDS.iter().any(|k| p.kind.starts_with(k)) {
            return Err(RpcError::invalid_params(format!(
                "kinds {} are written by the core; report on a task with task.progress, \
                 task.question and task.result",
                CORE_KINDS.join(" ")
            )));
        }
        let (actor, standing) = self.registry.caller(caller.id);
        let unavailable = self.unavailable(caller, p.kind.as_str());
        let from_runtime = match p.kind.as_str() {
            runtime::FAILED_EVENT => Some(ProblemKind::AgentFailed),
            runtime::DENIED_EVENT => Some(ProblemKind::SandboxDenied),
            _ => None,
        }
        .filter(|_kind| standing == Standing::Runtime);
        let problem = from_runtime.map(|kind| {
            let agent = p
                .payload
                .as_ref()
                .and_then(|v| v.get("agent"))
                .and_then(Value::as_str)
                .and_then(|a| Name::new(a).ok())
                .map_or_else(|| "unknown".to_string(), String::from);
            Problem::new(kind, agent, p.summary.clone())
        });
        let problem = problem.or_else(|| {
            unavailable.map(|plugin| {
                Problem::new(ProblemKind::PluginUnavailable, plugin, p.summary.clone())
            })
        });
        let new = NewEvent {
            actor,
            problem,
            kind: p.kind.into(),
            summary: p.summary,
            payload: p.payload,
            trace_id: p.trace_id.map(Into::into),
            parent_id: p.parent_id,
            ..NewEvent::default()
        };
        let event = self.log.append(new).await.map_err(internal)?;
        Ok(EmitResult {
            id: event.id,
            trace_id: event.trace_id,
        })
    }

    /// The reply reports the replay size; the follow-up then streams replayed
    /// and live events to the caller as `event` notifications.
    async fn subscribe(&self, caller: &Caller, params: Option<Value>) -> Result<Reply, RpcError> {
        let p = Subscribe::decode(params)?;
        if !self.registry.add_subscription(caller.id) {
            return Err(RpcError::new(
                codes::LIMIT_EXCEEDED,
                "too many subscriptions on this connection",
            ));
        }
        let mut subscription = self
            .log
            .subscribe(self.registry.actor(caller.id), p.filter, p.since_id, p.tail)
            .await
            .map_err(internal)?;
        let mut reply = Reply::of::<Subscribe>(SubscribeResult {
            replayed: subscription.replayed(),
        })?;
        let (out, newest, log) = (caller.out.clone(), self.newest.clone(), self.log.clone());
        let actor = self.registry.actor(caller.id);
        let (mut scope, tasks) = (self.scope(caller), self.tasks.clone());
        reply.follow_up = Some(Box::pin(async move {
            let mut reported = false;
            while let Some(event) = subscription.next().await {
                if scope.as_mut().is_some_and(|s| !s.sees_now(&event, &tasks)) {
                    continue;
                }
                let send = out.stream(newest.line(&event));
                tokio::pin!(send);
                let sent = match tokio::time::timeout(STUCK_AFTER, &mut send).await {
                    Ok(sent) => sent,
                    Err(_stuck) => {
                        // Reported once per subscription; it keeps waiting,
                        // which holds only this subscription (ASYNC-6).
                        if !reported {
                            reported = true;
                            log.record(stuck(&actor, event.id)).await;
                        }
                        send.await
                    }
                };
                if !sent {
                    return;
                }
            }
        }));
        Ok(reply)
    }
}

/// How long a subscriber's stream may stay full before it is reported.
const STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

/// The event that reports a subscriber not reading its stream.
fn stuck(actor: &str, waiting: i64) -> NewEvent {
    let summary = format!(
        "subscriber {actor} has not read its stream for {}s; event #{waiting} is waiting",
        STUCK_AFTER.as_secs()
    );
    NewEvent {
        problem: Some(Problem::new(
            ProblemKind::SubscriberStuck,
            actor,
            summary.clone(),
        )),
        ..NewEvent::new(CORE_ACTOR, "subscriber.stuck", summary)
    }
}

/// The newest event's `event` notification line, so that every subscriber
/// that is caught up shares one encoding. Older events (replay, lag
/// recovery) are encoded per subscriber and leave the cache alone.
#[derive(Default)]
struct Newest(Mutex<Option<(i64, Arc<[u8]>)>>);

impl Newest {
    fn line(&self, event: &Event) -> Arc<[u8]> {
        let encode = || {
            let mut line = Vec::new();
            Message::encode_notification(EVENT_NOTIFICATION, event, &mut line);
            Arc::<[u8]>::from(line)
        };
        let mut newest = self
            .0
            .lock()
            .expect("newest-event mutex poisoned: a thread panicked while holding it");
        match &*newest {
            Some((id, line)) if *id == event.id => line.clone(),
            Some((id, _)) if *id > event.id => encode(),
            _ => {
                // Encoded under the lock so that concurrent subscribers wait
                // for this encoding instead of each making their own.
                let line = encode();
                *newest = Some((event.id, line.clone()));
                line
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_event_is_encoded_once_and_older_ones_do_not_evict_it() {
        let event = |id| Event {
            id,
            ts_ms: 0,
            trace_id: "t".into(),
            parent_id: None,
            actor: "a#1".into(),
            kind: "k".into(),
            summary: "s".into(),
            payload_hash: None,
            payload_size: None,
        };
        let newest = Newest::default();
        let first = newest.line(&event(5));
        assert!(Arc::ptr_eq(&first, &newest.line(&event(5))));
        let Message::Notification { method, params } = Message::parse(&first).unwrap() else {
            panic!("not a notification");
        };
        assert_eq!(
            (method.as_str(), params.unwrap()["id"].as_i64()),
            (EVENT_NOTIFICATION, Some(5))
        );
        // A replayed older event gets its own encoding and leaves 5 cached.
        assert!(!Arc::ptr_eq(&first, &newest.line(&event(3))));
        assert!(Arc::ptr_eq(&first, &newest.line(&event(5))));
        assert!(!Arc::ptr_eq(&first, &newest.line(&event(6))));
    }
}
