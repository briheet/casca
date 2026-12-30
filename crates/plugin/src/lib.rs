//! The plugin kit: what a plugin author implements (`Plugin`, and one trait
//! per interface it serves) and the `Runner` that connects to the daemon,
//! publishes the tree, serves node-addressed calls and republishes on
//! change. Agents implement `Agent` and run with `AgentRunner`
//! (docs/agents.md). Must not know any app. See docs/plugins.md.

mod agent;
mod task;

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use casca_client::{Client, Error, Incoming};
use casca_proto::methods::Method;
use casca_proto::methods::gui::{Close, Focus, Invoke};
use casca_proto::methods::hello::{Hello, HelloParams};
use casca_proto::methods::node::{Publish, PublishParams};
use casca_proto::methods::terminal::{
    self, Commands, CommandsResult, OpenParams, Opened, Output, OutputParams, OutputResult, Search,
    SearchResult, SendKeys, SendText,
};
use casca_proto::{ClientKind, NodeId, RpcError};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::task::JoinSet;

pub use agent::{Agent, AgentRunner, Outcome};
pub use casca_proto as proto;
pub use casca_proto::{Effect, Interface, Name, Node, RpcError as Refusal};
pub use task::Task;

/// What a handler returns: `Box::pin(async move { ... })`.
pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send + 'a>>;

/// A plugin: its tree, and the interfaces it serves. Node ids given to the
/// handlers are local ids, as published.
pub trait Plugin: Send + Sync + 'static {
    /// The tree as it is now. Published on connect and after `Changes::notify`.
    fn tree(&self) -> Vec<Node>;
    fn gui(&self) -> Option<&dyn Gui> {
        None
    }
    fn terminal(&self) -> Option<&dyn Terminal> {
        None
    }
    /// Any other method, such as a vendor extra (`x-<plugin>.<name>`).
    fn other<'a>(&'a self, node: &'a Name, method: &'a str, params: Value) -> Answer<'a, Value> {
        let _ = (node, params);
        Box::pin(async move { Err(RpcError::method_not_found(method)) })
    }
}

/// `gui@1`. Unimplemented methods refuse; declare only what you implement.
pub trait Gui: Send + Sync {
    fn focus<'a>(&'a self, node: &'a Name) -> Answer<'a, ()> {
        refuse(node, Focus::NAME)
    }
    fn invoke<'a>(&'a self, node: &'a Name, action: &'a Name) -> Answer<'a, ()> {
        let _ = action;
        refuse(node, Invoke::NAME)
    }
    fn close<'a>(&'a self, node: &'a Name) -> Answer<'a, ()> {
        refuse(node, Close::NAME)
    }
}

/// `terminal@1`. Unimplemented methods refuse; declare only what you implement.
pub trait Terminal: Send + Sync {
    /// The local id of the new terminal.
    fn open<'a>(&'a self, node: &'a Name, params: &'a OpenParams) -> Answer<'a, Name> {
        let _ = params;
        refuse(node, terminal::Open::NAME)
    }
    fn send_text<'a>(&'a self, node: &'a Name, text: &'a str) -> Answer<'a, ()> {
        let _ = text;
        refuse(node, SendText::NAME)
    }
    fn send_keys<'a>(&'a self, node: &'a Name, keys: &'a [Name]) -> Answer<'a, ()> {
        let _ = keys;
        refuse(node, SendKeys::NAME)
    }
    /// Newest first, at most `limit`.
    fn commands<'a>(&'a self, node: &'a Name, limit: usize) -> Answer<'a, CommandsResult> {
        let _ = limit;
        refuse(node, Commands::NAME)
    }
    /// The kit cuts `text` to `max_bytes` (capped) if the handler returns more.
    fn output<'a>(&'a self, node: &'a Name, params: &'a OutputParams) -> Answer<'a, OutputResult> {
        let _ = params;
        refuse(node, Output::NAME)
    }
    fn search<'a>(
        &'a self,
        node: &'a Name,
        text: &'a str,
        limit: usize,
    ) -> Answer<'a, SearchResult> {
        let _ = (text, limit);
        refuse(node, Search::NAME)
    }
}

/// The refusal of a method a plugin does not implement. A free function:
/// the default body of every handler above, which have no `self` type to
/// put it on.
fn refuse<T>(node: &Name, method: &str) -> Answer<'static, T> {
    let error = RpcError::new(
        casca_proto::codes::METHOD_NOT_FOUND,
        format!("node {node} does not support {method}"),
    );
    Box::pin(async move { Err(error) })
}

/// Tells the runner that the tree changed. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct Changes(Arc<Notify>);

impl Changes {
    pub fn notify(&self) {
        self.0.notify_one();
    }
}

/// Connects a plugin to the daemon and serves it until the connection ends.
#[derive(Debug)]
pub struct Runner<P> {
    plugin: Arc<P>,
    changes: Changes,
}

impl<P: Plugin> Runner<P> {
    pub fn new(plugin: Arc<P>) -> Self {
        Runner {
            plugin,
            changes: Changes::default(),
        }
    }

    pub fn changes(&self) -> Changes {
        self.changes.clone()
    }

    /// Say `hello` as plugin `id`, publish the tree, then serve calls and
    /// republish on each change. Calls are served concurrently. Returns
    /// `Ok` when the daemon closes the connection.
    pub async fn run(self, socket: &Path, id: Name, version: &str) -> Result<(), Error> {
        let (client, mut inbox) = Client::connect(socket).await.map_err(|_io| Error::Closed)?;
        let hello = HelloParams {
            name: id.clone(),
            kind: ClientKind::Plugin,
            version: version.into(),
            capabilities: Vec::new(),
        };
        client.call::<Hello>(&hello).await?;
        self.publish(&client).await?;
        let mut calls = JoinSet::new();
        loop {
            tokio::select! {
                incoming = inbox.recv() => match incoming {
                    Some(Incoming::Request { id: request, method, params }) => {
                        let (plugin, client, id) = (self.plugin.clone(), client.clone(), id.clone());
                        calls.spawn(async move {
                            let result = Self::serve(&*plugin, &id, &method, params).await;
                            // The connection may have closed meanwhile; nothing to do then.
                            let _ = client.respond(request, result).await;
                        });
                    }
                    Some(Incoming::Notification { .. }) => {}
                    None => return Ok(()),
                },
                () = self.changes.0.notified() => self.publish(&client).await?,
                Some(_done) = calls.join_next(), if !calls.is_empty() => {}
            }
        }
    }

    async fn publish(&self, client: &Client) -> Result<(), Error> {
        let roots = self.plugin.tree();
        client
            .call::<Publish>(&PublishParams { roots })
            .await
            .map(drop)
    }

    /// Decode, check the node is ours, and run the handler.
    async fn serve(plugin: &P, id: &Name, method: &str, params: Value) -> Result<Value, RpcError> {
        let node: NodeId = params
            .get("node")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(RpcError::invalid_params)?
            .ok_or_else(|| RpcError::invalid_params("node is required"))?;
        if node.plugin != *id {
            return Err(RpcError::no_node(&node));
        }
        let local = &node.local;
        let unsupported = || RpcError::method_not_found(method);
        if !method.starts_with("gui.") && !method.starts_with("terminal.") {
            return plugin.other(local, method, params).await;
        }
        let params = Some(params);
        match method {
            Focus::NAME | Invoke::NAME | Close::NAME => {
                let gui = plugin.gui().ok_or_else(unsupported)?;
                match method {
                    Focus::NAME => reply(gui.focus(local).await),
                    Close::NAME => reply(gui.close(local).await),
                    _ => reply(gui.invoke(local, &Invoke::decode(params)?.action).await),
                }
            }
            _ => {
                let t = plugin.terminal().ok_or_else(unsupported)?;
                match method {
                    terminal::Open::NAME => {
                        let p = terminal::Open::decode(params)?;
                        let local = t.open(local, &p).await?;
                        reply(Ok(Opened {
                            node: NodeId::new(id.clone(), local),
                        }))
                    }
                    SendText::NAME => {
                        reply(t.send_text(local, &SendText::decode(params)?.text).await)
                    }
                    SendKeys::NAME => {
                        reply(t.send_keys(local, &SendKeys::decode(params)?.keys).await)
                    }
                    Commands::NAME => {
                        let limit = Commands::decode(params)?
                            .limit
                            .unwrap_or(terminal::MAX_ENTRIES)
                            .min(terminal::MAX_ENTRIES);
                        let mut result = t.commands(local, limit).await?;
                        result.more |= result.commands.len() > limit;
                        result.commands.truncate(limit);
                        reply(Ok(result))
                    }
                    Output::NAME => {
                        let p = Output::decode(params)?;
                        let max = p
                            .max_bytes
                            .unwrap_or(terminal::OUTPUT_DEFAULT_BYTES)
                            .min(terminal::OUTPUT_MAX_BYTES);
                        let mut result = t.output(local, &p).await?;
                        if result.text.len() > max {
                            let cut = (0..=max)
                                .rev()
                                .find(|&i| result.text.is_char_boundary(i))
                                .unwrap_or(0);
                            result.text.truncate(cut);
                            result.truncated = true;
                        }
                        reply(Ok(result))
                    }
                    Search::NAME => {
                        let p = Search::decode(params)?;
                        let limit = p
                            .limit
                            .unwrap_or(terminal::MAX_ENTRIES)
                            .min(terminal::MAX_ENTRIES);
                        let mut result = t.search(local, &p.text, limit).await?;
                        result.more |= result.matches.len() > limit;
                        result.matches.truncate(limit);
                        reply(Ok(result))
                    }
                    _ => Err(unsupported()),
                }
            }
        }
    }
}

/// A handler's typed result as the response value. A free function: it is
/// the one conversion from every handler's output type to the wire.
fn reply<T: Serialize>(result: Result<T, RpcError>) -> Result<Value, RpcError> {
    serde_json::to_value(result?).map_err(|_unserialisable| RpcError::internal())
}

#[cfg(test)]
mod tests {
    use super::*;
    use casca_proto::methods::gui;

    #[test]
    fn interfaces_declare_their_methods() {
        let t = Interface::of::<terminal::V1>().without(&["search"]);
        assert_eq!(
            (t.to_string().as_str(), t.supports("search")),
            ("terminal@1", None)
        );
        assert_eq!(
            Interface::of::<gui::V1>().supports("close"),
            Some(Effect::Act)
        );
    }
}
