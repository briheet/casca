//! `node.*`: plugins publish their trees, anyone reads the merged tree.
//! Every change is logged as a `node.changed` event, which is how callers
//! watch the tree (`event.subscribe` with kind prefix `node.`). Must not
//! know what any interface means.

use std::sync::Arc;

use casca_proto::methods::Method;
use casca_proto::methods::debug::{Format, Rendered};
use casca_proto::methods::node::{Publish, PublishResult, Tree};
use casca_proto::{Node, RpcError};
use serde_json::Value;

use super::debug::MAX_RESULT_BYTES;
use super::{BoxFuture, Caller, Reply, Service};
use crate::log::EventLog;
use crate::registry::Registry;
use crate::router::Router;
use crate::tasks::Tasks;

pub(crate) const NAMESPACE: &str = "node";

pub(crate) struct NodeService {
    pub(crate) log: Arc<EventLog>,
    pub(crate) registry: Arc<Registry>,
    pub(crate) tasks: Arc<Tasks>,
}

impl Service for NodeService {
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
                Publish::NAME => {
                    let p = Publish::decode(params)?;
                    let nodes = Node::validate_tree(&p.roots)?;
                    if let Some(changed) = self.registry.publish(caller.id, p.roots)? {
                        let actor = self.registry.actor(caller.id);
                        self.log
                            .record(Router::node_changed(&actor, &changed))
                            .await;
                    }
                    Reply::of::<Publish>(PublishResult { nodes })
                }
                Tree::NAME => {
                    let p = Tree::decode(params)?;
                    let seen_by = self.registry.caller(caller.id).1.scope().map(|_| caller.id);
                    let tasks = self.tasks.nodes(seen_by);
                    let mut tree = self.registry.tree(caller.id, &p, tasks);
                    // Interfaces make JSON nodes large: cut to the byte cap.
                    // The text form shows only their names and fits.
                    while p.format == Format::Json
                        && serde_json::to_vec(&tree).map_or(0, |j| j.len()) > MAX_RESULT_BYTES
                    {
                        tree.nodes.truncate(tree.nodes.len() * 3 / 4);
                        tree.more = true;
                    }
                    Reply::of::<Tree>(Rendered::new(tree, p.format))?.within(MAX_RESULT_BYTES)
                }
                _ => Err(RpcError::method_not_found(method)),
            }
        })
    }
}
