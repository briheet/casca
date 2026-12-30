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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use casca_client::{Client, Error, Incoming};
use casca_proto::methods::Method;
use casca_proto::methods::event::{Emit, EmitParams, EmitResult};
use casca_proto::methods::gui::{Close, Focus, Invoke};
use casca_proto::methods::hello::{Hello, HelloParams};
use casca_proto::methods::node::{Publish, PublishParams};
use casca_proto::methods::terminal::{
    self, Commands, CommandsParams, CommandsResult, OpenParams, Opened, Output, OutputParams,
    OutputResult, Search, SearchResult, SendKeys, SendText,
};
use casca_proto::{ClientKind, NodeId, RpcError};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;

pub use agent::{Agent, AgentRunner, Outcome};
pub use casca_proto as proto;
pub use casca_proto::{Effect, Interface, Name, Node, RpcError as Refusal};
pub use task::{HELD_CALL_TIMEOUT, Task};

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
    /// Newest first, at most `limit` (`params.limit`, capped), honouring
    /// the filters in `params`.
    fn commands<'a>(
        &'a self,
        node: &'a Name,
        params: &'a CommandsParams,
        limit: usize,
    ) -> Answer<'a, CommandsResult> {
        let _ = (params, limit);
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
#[derive(Debug, Clone)]
pub struct Changes(Arc<ChangeState>);

#[derive(Debug)]
struct ChangeState {
    wake: Notify,
    /// Changes asked for so far, and the newest one whose tree the core
    /// has accepted.
    asked: AtomicU64,
    published: watch::Sender<u64>,
}

impl Default for Changes {
    fn default() -> Self {
        Changes(Arc::new(ChangeState {
            wake: Notify::new(),
            asked: AtomicU64::new(0),
            published: watch::Sender::new(0),
        }))
    }
}

impl Changes {
    /// Republish soon; does not wait.
    pub fn notify(&self) {
        self.0.asked.fetch_add(1, Ordering::SeqCst);
        self.0.wake.notify_one();
    }

    /// Republish, and return once the core has accepted a tree that
    /// includes this change: a node added before this call can be named
    /// in a reply right after. `false` if the runner stopped first.
    pub async fn publish(&self) -> bool {
        let wanted = self.0.asked.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.wake.notify_one();
        let mut published = self.0.published.subscribe();
        match published.wait_for(|&done| done >= wanted).await {
            Ok(done) => *done != STOPPED,
            Err(_closed) => false,
        }
    }
}

/// The `published` value once the runner has stopped.
const STOPPED: u64 = u64::MAX;

/// Writes events to the log over the runner's connection. Cheap to clone;
/// fails with `Error::Closed` until `Runner::run` has connected and after
/// it ends.
#[derive(Debug, Clone, Default)]
pub struct Emitter(Arc<Mutex<Option<Client>>>);

impl Emitter {
    pub async fn emit(&self, params: &EmitParams) -> Result<EmitResult, Error> {
        let client = self
            .0
            .lock()
            .map_err(|_poisoned| Error::Closed)?
            .clone()
            .ok_or(Error::Closed)?;
        client.call::<Emit>(params).await
    }

    fn set(&self, client: Option<Client>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = client;
        }
    }
}

/// Connects a plugin to the daemon and serves it until the connection ends.
#[derive(Debug)]
pub struct Runner<P> {
    plugin: Arc<P>,
    changes: Changes,
    emitter: Emitter,
}

impl<P: Plugin> Runner<P> {
    pub fn new(plugin: Arc<P>) -> Self {
        Runner {
            plugin,
            changes: Changes::default(),
            emitter: Emitter::default(),
        }
    }

    /// Like `new`, with a `Changes` and an `Emitter` made beforehand
    /// (`Changes::default()`, `Emitter::default()`), for a plugin whose
    /// state holds them.
    pub fn with(plugin: Arc<P>, changes: Changes, emitter: Emitter) -> Self {
        Runner {
            plugin,
            changes,
            emitter,
        }
    }

    pub fn changes(&self) -> Changes {
        self.changes.clone()
    }

    pub fn emitter(&self) -> Emitter {
        self.emitter.clone()
    }

    /// Say `hello` as plugin `id`, publish the tree, then serve calls and
    /// republish on each change. Calls are served concurrently. Returns
    /// `Ok` when the daemon closes the connection.
    pub async fn run(self, socket: &Path, id: Name, version: &str) -> Result<(), Error> {
        let (client, mut inbox) = match Client::connect(socket).await {
            Ok(connected) => connected,
            Err(_io) => {
                self.changes.0.published.send_replace(STOPPED);
                return Err(Error::Closed);
            }
        };
        let hello = HelloParams {
            name: id.clone(),
            kind: ClientKind::Plugin,
            version: version.into(),
            capabilities: Vec::new(),
        };
        let joined = match client.call::<Hello>(&hello).await {
            Ok(_) => self.publish(&client).await,
            Err(e) => Err(e),
        };
        self.emitter.set(Some(client.clone()));
        let served = match joined {
            Ok(()) => self.serve_all(&client, &mut inbox, &id).await,
            Err(e) => Err(e),
        };
        self.emitter.set(None);
        self.changes.0.published.send_replace(STOPPED);
        served
    }

    async fn serve_all(
        &self,
        client: &Client,
        inbox: &mut casca_client::Inbox,
        id: &Name,
    ) -> Result<(), Error> {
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
                () = self.changes.0.wake.notified() => self.publish(client).await?,
                Some(_done) = calls.join_next(), if !calls.is_empty() => {}
            }
        }
    }

    async fn publish(&self, client: &Client) -> Result<(), Error> {
        // Read before the tree: every change asked for by now is in it.
        let asked = self.changes.0.asked.load(Ordering::SeqCst);
        let roots = self.plugin.tree();
        client.call::<Publish>(&PublishParams { roots }).await?;
        self.changes.0.published.send_replace(asked);
        Ok(())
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
                        let p = Commands::decode(params)?;
                        let limit = p
                            .limit
                            .unwrap_or(terminal::MAX_ENTRIES)
                            .min(terminal::MAX_ENTRIES);
                        let mut result = t.commands(local, &p, limit).await?;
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
