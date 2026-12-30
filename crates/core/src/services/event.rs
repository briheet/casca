//! The `event.*` methods: emit, query, get, subscribe. Translates between
//! wire params and the event log. Must not know about routing or sockets.

use std::sync::{Arc, Mutex};

use casca_proto::methods::Method;
use casca_proto::methods::event::{
    EVENT_NOTIFICATION, Emit, EmitResult, Get, GetResult, Query, QueryResult, Subscribe,
    SubscribeResult,
};
use casca_proto::{Event, Message, RpcError, codes};
use serde_json::Value;

use super::{BoxFuture, Caller, Reply, Service, internal};
use crate::log::EventLog;
use crate::problem::{Problem, ProblemKind};
use crate::registry::Registry;
use crate::store::{CORE_ACTOR, NewEvent};

/// The namespace this service owns; clients cannot register it as a capability.
pub(crate) const NAMESPACE: &str = "event";

/// Rows `event.query` returns when the peer gives no limit.
const QUERY_DEFAULT_LIMIT: usize = 100;
/// Most rows `event.query` returns, whatever the peer asks for.
const QUERY_MAX_LIMIT: usize = 1000;

pub(crate) struct EventService {
    log: Arc<EventLog>,
    registry: Arc<Registry>,
    newest: Arc<Newest>,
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
                    let events = self
                        .log
                        .read(move |store| store.query(&p.filter, p.after_id, limit, p.last))
                        .await
                        .map_err(internal)?;
                    Reply::of::<Query>(QueryResult { events })
                }
                Get::NAME => {
                    let p = Get::decode(params)?;
                    let id = p.id;
                    match self
                        .log
                        .read(move |store| store.get(id))
                        .await
                        .map_err(internal)?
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
    pub(crate) fn new(log: Arc<EventLog>, registry: Arc<Registry>) -> Self {
        EventService {
            log,
            registry,
            newest: Arc::default(),
        }
    }

    async fn emit(&self, caller: &Caller, params: Option<Value>) -> Result<EmitResult, RpcError> {
        let p = Emit::decode(params)?;
        let new = NewEvent {
            actor: self.registry.actor(caller.id),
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
        reply.follow_up = Some(Box::pin(async move {
            let mut reported = false;
            while let Some(event) = subscription.next().await {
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
