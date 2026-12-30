//! The `debug.*` methods: bounded, read-only views of what happened, read
//! from what the store keeps at write time. Owns the caps on every result
//! and the pure steps that shape a result (tree order, divergence, payload
//! truncation). Must not know about routing or sockets.

use std::collections::HashMap;
use std::sync::Arc;

use casca_proto::methods::Method;
use casca_proto::methods::debug::{
    Node, Payload, PayloadParams, PayloadResult, Problems, Rendered, Search, SearchResult, Trace,
    TraceResult,
};
use casca_proto::{Event, RpcError};
use serde_json::Value;

use super::{BoxFuture, Caller, Reply, Service, internal};
use crate::log::EventLog;
use crate::store::Store;

/// The namespace this service owns; clients cannot register it as a capability.
pub(crate) const NAMESPACE: &str = "debug";

/// Most entries `debug.problems` returns: the answer to "what went wrong?"
/// fits on one screen.
const MAX_PROBLEMS: usize = 20;
/// Most events `debug.trace` shows: with its header, one screen of one-line
/// summaries.
const MAX_TRACE_NODES: usize = 40;
/// Bytes of payload JSON `debug.payload` returns unless asked for fewer or more.
const PAYLOAD_DEFAULT_BYTES: usize = 2048;
/// Most bytes of payload JSON `debug.payload` returns, whatever is asked.
const PAYLOAD_MAX_BYTES: usize = 16 * 1024;
/// Matches `debug.search` returns when the peer gives no limit.
const SEARCH_DEFAULT_LIMIT: usize = 10;
/// Most matches `debug.search` returns, whatever is asked.
const SEARCH_MAX_LIMIT: usize = 20;
/// Longest search text and JSON pointer a peer may send.
const MAX_QUERY_BYTES: usize = 256;
/// Most bytes of any `debug.*` result as JSON. The counts above, with
/// names capped at 128 bytes and summaries at 200 characters, keep every
/// result below it (`debug_results_respect_their_caps` builds the largest);
/// this check makes that a guarantee instead of arithmetic.
pub(crate) const MAX_RESULT_BYTES: usize = 96 * 1024;

pub(crate) struct DebugService {
    pub(crate) log: Arc<EventLog>,
    pub(crate) registry: Arc<crate::registry::Registry>,
}

impl Service for DebugService {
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
            // The debug views read the whole log: not for an agent's scope.
            if self.registry.caller(caller.id).1.scope().is_some() {
                return Err(RpcError::not_allowed(
                    "debug.* reads the whole log; an agent reads its scope with event.query",
                ));
            }
            let reply = match method {
                Problems::NAME => {
                    let p = Problems::decode(params)?;
                    let since = p.since_ms;
                    let result = self
                        .log
                        .read(move |store| store.problems(since, MAX_PROBLEMS))
                        .await
                        .map_err(internal)?;
                    Reply::of::<Problems>(Rendered::new(result, p.format))
                }
                Trace::NAME => {
                    let p = Trace::decode(params)?;
                    let result = self
                        .log
                        .read(move |store| Self::trace(store, &p.id))
                        .await
                        .map_err(internal)?;
                    Reply::of::<Trace>(Rendered::new(result, p.format))
                }
                Payload::NAME => {
                    let p = Payload::decode(params)?;
                    let hash = p.hash.clone();
                    let blob = self.log.read(move |store| store.blob(&hash)).await;
                    let Some(bytes) = blob.map_err(internal)? else {
                        return Err(RpcError::invalid_params(format!("no payload {}", p.hash)));
                    };
                    Reply::of::<Payload>(Self::payload(&bytes, &p)?)
                }
                Search::NAME => {
                    let p = Search::decode(params)?;
                    if p.text.len() > MAX_QUERY_BYTES {
                        return Err(RpcError::invalid_params(format!(
                            "text is over {MAX_QUERY_BYTES} bytes"
                        )));
                    }
                    let Some(query) = Store::search_query(&p.text) else {
                        return Err(RpcError::invalid_params("search text has no words"));
                    };
                    let limit = p
                        .limit
                        .unwrap_or(SEARCH_DEFAULT_LIMIT)
                        .min(SEARCH_MAX_LIMIT);
                    let (mut events, caught_up) =
                        self.log.search(query, limit + 1).await.map_err(internal)?;
                    // Behind: the newest events may be missing, so there may be more.
                    let more = events.len() > limit || !caught_up;
                    events.truncate(limit);
                    Reply::of::<Search>(Rendered::new(SearchResult { events, more }, p.format))
                }
                _ => Err(RpcError::method_not_found(method)),
            }?;
            reply.within(MAX_RESULT_BYTES)
        })
    }
}

impl DebugService {
    /// The trace's rollup and its first events in tree order.
    fn trace(store: &Store, id: &str) -> anyhow::Result<TraceResult> {
        let Some(trace_id) = store.resolve_trace(id)? else {
            return Ok(TraceResult {
                rollup: None,
                nodes: Vec::new(),
                more: false,
            });
        };
        let mut events = store.trace_events(&trace_id, MAX_TRACE_NODES + 1)?;
        let more = events.len() > MAX_TRACE_NODES;
        events.truncate(MAX_TRACE_NODES);
        Ok(TraceResult {
            rollup: store.rollup(&trace_id)?,
            nodes: Self::tree(events),
            more,
        })
    }

    /// Events (ascending id) in depth-first order, each after its parent.
    /// An event whose parent is not among them is a root.
    fn tree(events: Vec<Event>) -> Vec<Node> {
        let index: HashMap<i64, usize> =
            events.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); events.len()];
        let mut roots = Vec::new();
        for (i, event) in events.iter().enumerate() {
            match event.parent_id.and_then(|p| index.get(&p)) {
                // A parent always has a smaller id, so no cycle can form.
                Some(&parent) if parent < i => {
                    if let Some(siblings) = children.get_mut(parent) {
                        siblings.push(i);
                    }
                }
                _ => roots.push(i),
            }
        }
        let mut order = Vec::with_capacity(events.len());
        let mut stack: Vec<(usize, usize)> = roots.into_iter().rev().map(|i| (i, 0)).collect();
        while let Some((i, depth)) = stack.pop() {
            order.push((i, depth));
            if let Some(kids) = children.get(i) {
                stack.extend(kids.iter().rev().map(|&k| (k, depth + 1)));
            }
        }
        let mut events: Vec<Option<Event>> = events.into_iter().map(Some).collect();
        order
            .into_iter()
            .filter_map(|(i, depth)| {
                let event = events.get_mut(i)?.take()?;
                Some(Node { depth, event })
            })
            .collect()
    }

    /// The value at `params.path` of the stored payload `bytes`, as compact
    /// JSON cut to the byte limit.
    fn payload(bytes: &[u8], params: &PayloadParams) -> Result<PayloadResult, RpcError> {
        let limit = params
            .max_bytes
            .unwrap_or(PAYLOAD_DEFAULT_BYTES)
            .min(PAYLOAD_MAX_BYTES);
        let json = match params.path.as_deref().filter(|p| !p.is_empty()) {
            None => String::from_utf8_lossy(bytes).into_owned(),
            Some(path) => {
                let value: Value = serde_json::from_slice(bytes).map_err(internal)?;
                let selected = value
                    .pointer(path)
                    .ok_or_else(|| RpcError::invalid_params(format!("no value at {path}")))?;
                selected.to_string()
            }
        };
        let size = json.len();
        if size <= limit {
            return Ok(PayloadResult {
                size,
                json,
                truncated: false,
            });
        }
        let cut = (0..=limit)
            .rev()
            .find(|&i| json.is_char_boundary(i))
            .unwrap_or(0);
        let shown = json.get(..cut).unwrap_or_default();
        Ok(PayloadResult {
            size,
            json: format!("{shown}…[truncated: {cut} of {size} bytes shown]"),
            truncated: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: i64, parent_id: Option<i64>, summary: &str) -> Event {
        Event {
            id,
            ts_ms: 0,
            trace_id: "t".into(),
            parent_id,
            actor: "a#1".into(),
            kind: "k".into(),
            summary: summary.into(),
            payload_hash: None,
            payload_size: None,
        }
    }

    #[test]
    fn tree_puts_children_under_parents_and_orphans_at_the_root() {
        let events = vec![
            event(1, None, ""),
            event(2, Some(1), ""),
            event(3, Some(99), ""),
            event(4, Some(2), ""),
            event(5, Some(1), ""),
        ];
        let order: Vec<(i64, usize)> = DebugService::tree(events)
            .iter()
            .map(|n| (n.event.id, n.depth))
            .collect();
        assert_eq!(order, [(1, 0), (2, 1), (4, 2), (5, 1), (3, 0)]);
    }

    #[test]
    fn payload_is_selected_and_cut_at_the_limit_with_a_marker() {
        let bytes =
            serde_json::to_vec(&serde_json::json!({"a": ["é".repeat(5000)], "b": 1})).unwrap();
        let params = |path: Option<&str>, max| PayloadParams {
            hash: "h".into(),
            path: path.map(Into::into),
            max_bytes: max,
        };
        let b = DebugService::payload(&bytes, &params(Some("/b"), None)).unwrap();
        assert_eq!((b.json.as_str(), b.truncated), ("1", false));
        // `"` then two-byte characters: a cut at 102 bytes falls inside one
        // and moves back to 101.
        let cut = DebugService::payload(&bytes, &params(Some("/a/0"), Some(102))).unwrap();
        assert!(cut.truncated && cut.size > 10_000);
        assert!(
            cut.json
                .ends_with(&format!("…[truncated: 101 of {} bytes shown]", cut.size)),
            "{}",
            cut.json
        );
        let capped = DebugService::payload(&bytes, &params(None, Some(usize::MAX))).unwrap();
        assert!(capped.json.len() < PAYLOAD_MAX_BYTES + 64);
        assert!(DebugService::payload(&bytes, &params(Some("/nope"), None)).is_err());
    }
}
