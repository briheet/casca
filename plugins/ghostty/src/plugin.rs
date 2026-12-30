//! The Ghostty participant: polls Ghostty through a `Bridge`, publishes the
//! tree when it changed, and serves `gui@1` and `terminal@1` on its nodes by
//! turning each call into bridge requests. While Ghostty cannot be reached
//! the tree is empty and the reason is reported once per change of state:
//! `ghostty.unavailable`, which the core records as problem
//! `plugin.unavailable`, and `ghostty.available` when it is back. Must not
//! know how the bridge reaches Ghostty.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use casca_plugin::proto::RpcError;
use casca_plugin::proto::methods::event::EmitParams;
use casca_plugin::proto::methods::terminal::{OpenParams, Place};
use casca_plugin::{Answer, Changes, Emitter, Gui, Name, Node, Plugin, Terminal};
use serde_json::Value;
use tokio::sync::Notify;

use crate::bridge::{Bridge, BridgeError, Element, Kind, Request};
use crate::keys::{Key, MAX_KEYS};
use crate::snapshot::{APP_NODE, Snapshot};

/// How often Ghostty is read; it has no change events.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Kinds of the events written when Ghostty stops or starts answering.
pub const UNAVAILABLE_EVENT: &str = "ghostty.unavailable";
pub const AVAILABLE_EVENT: &str = "ghostty.available";
/// The Ghostty actions `gui.invoke` may perform: none reads or writes the
/// clipboard or types into the terminal.
const ACTIONS: &[&str] = &[
    "scroll_to_top",
    "scroll_to_bottom",
    "scroll_page_up",
    "scroll_page_down",
    "clear_screen",
    "toggle_fullscreen",
    "toggle_split_zoom",
    "equalize_splits",
    "reset_font_size",
];

#[derive(Debug)]
pub struct Ghostty<B> {
    bridge: B,
    poll: Duration,
    /// `None` while Ghostty cannot be reached.
    snapshot: Mutex<Option<Snapshot>>,
    changes: OnceLock<Changes>,
    /// Wakes the poller for an early read after a change we made.
    kick: Notify,
    published: AtomicUsize,
}

impl<B: Bridge> Ghostty<B> {
    pub fn new(bridge: B, poll: Duration) -> Ghostty<B> {
        Ghostty {
            bridge,
            poll,
            snapshot: Mutex::new(None),
            changes: OnceLock::new(),
            kick: Notify::new(),
            published: AtomicUsize::new(0),
        }
    }

    pub fn bridge(&self) -> &B {
        &self.bridge
    }

    /// How many times the tree was published.
    pub fn published(&self) -> usize {
        self.published.load(Ordering::Relaxed)
    }

    fn snapshot(&self) -> MutexGuard<'_, Option<Snapshot>> {
        self.snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Poll for ever: read, publish on change, report a change of
    /// reachability, wait for the interval or a kick. A report that could
    /// not be written is tried again at the next poll.
    pub async fn watch(&self, changes: Changes, emitter: Emitter) {
        let changes = self.changes.get_or_init(|| changes);
        // What was last reported: `None` available, `Some(why)` not.
        let mut reported: Option<Option<String>> = None;
        loop {
            let now = self.refresh(changes).await.err().map(|e| e.to_string());
            if reported.as_ref() != Some(&now) && Self::report(&emitter, &now).await {
                reported = Some(now);
            }
            tokio::select! {
                () = tokio::time::sleep(self.poll) => {}
                () = self.kick.notified() => {}
            }
        }
    }

    async fn report(emitter: &Emitter, unavailable: &Option<String>) -> bool {
        let (kind, summary) = match unavailable {
            Some(why) => (UNAVAILABLE_EVENT, why.clone()),
            None => (AVAILABLE_EVENT, "Ghostty answers".to_string()),
        };
        let params = EmitParams {
            kind: kind.into(),
            summary,
            payload: None,
            trace_id: None,
            parent_id: None,
        };
        emitter.emit(&params).await.is_ok()
    }

    /// Read Ghostty once and publish if the tree changed.
    async fn refresh(&self, changes: &Changes) -> Result<(), BridgeError> {
        let read = self.bridge.call(Request::Snapshot).await;
        let read = read.and_then(|v| {
            serde_json::from_value::<Snapshot>(v).map_err(|e| BridgeError::Failed(e.to_string()))
        });
        let now = read.as_ref().ok().cloned();
        let changed = {
            let mut snapshot = self.snapshot();
            let changed = *snapshot != now;
            *snapshot = now;
            changed
        };
        if changed {
            changes.notify();
        }
        read.map(drop)
    }

    /// The Ghostty element a local id names.
    fn element(&self, node: &Name) -> Result<Element, RpcError> {
        let found = self.snapshot().as_ref().and_then(|s| s.find(node));
        found.ok_or_else(|| BridgeError::Gone.refusal(node))
    }

    fn terminal_id(&self, node: &Name) -> Result<String, RpcError> {
        let element = self.element(node)?;
        match element.kind {
            Kind::Terminal => Ok(element.id),
            _ => Err(RpcError::method_not_found(node)),
        }
    }

    async fn request(&self, node: &Name, request: Request) -> Result<Value, RpcError> {
        self.bridge.call(request).await.map_err(|e| e.refusal(node))
    }

    /// A request that changed what exists: read again now.
    fn changed(&self) {
        self.kick.notify_one();
    }
}

impl<B: Bridge> Plugin for Ghostty<B> {
    fn tree(&self) -> Vec<Node> {
        self.published.fetch_add(1, Ordering::Relaxed);
        self.snapshot()
            .as_ref()
            .map(Snapshot::tree)
            .unwrap_or_default()
    }

    fn gui(&self) -> Option<&dyn Gui> {
        Some(self)
    }

    fn terminal(&self) -> Option<&dyn Terminal> {
        Some(self)
    }
}

impl<B: Bridge> Gui for Ghostty<B> {
    fn focus<'a>(&'a self, node: &'a Name) -> Answer<'a, ()> {
        Box::pin(async move {
            let element = self.element(node)?;
            self.request(node, Request::Focus(element)).await.map(drop)
        })
    }

    fn invoke<'a>(&'a self, node: &'a Name, action: &'a Name) -> Answer<'a, ()> {
        Box::pin(async move {
            if !ACTIONS.contains(&action.as_str()) {
                let allowed = ACTIONS.join(", ");
                return Err(RpcError::invalid_params(format!(
                    "action `{action}` is not one of: {allowed}"
                )));
            }
            let terminal = self.terminal_id(node)?;
            let action = action.to_string();
            let done = self
                .request(node, Request::Action { terminal, action })
                .await?;
            match done {
                Value::Bool(false) => Err(RpcError::invalid_params(
                    "Ghostty did not perform the action",
                )),
                _ => Ok(()),
            }
        })
    }

    fn close<'a>(&'a self, node: &'a Name) -> Answer<'a, ()> {
        Box::pin(async move {
            let element = self.element(node)?;
            self.request(node, Request::Close(element)).await?;
            self.changed();
            Ok(())
        })
    }
}

impl<B: Bridge> Terminal for Ghostty<B> {
    /// On the app: a window. On a window: a tab in it, or a window. On a
    /// terminal: a tab in its window, a split of it, or a window.
    fn open<'a>(&'a self, node: &'a Name, params: &'a OpenParams) -> Answer<'a, Name> {
        Box::pin(async move {
            let (mut window, mut terminal, mut place) = (None, None, params.place);
            if node.as_str() == APP_NODE {
                place = Place::Window;
            } else {
                let element = self.element(node)?;
                match (element.kind, place) {
                    (Kind::Window, Place::Split) => {
                        return Err(RpcError::invalid_params("split needs a terminal node"));
                    }
                    (Kind::Terminal, _) => terminal = Some(element.id),
                    _ => {}
                }
                window = Some(element.window);
            }
            let request = Request::Open {
                place,
                window,
                terminal,
                directory: params.directory.clone(),
                command: params.command.clone(),
            };
            let opened = self.request(node, request).await?;
            let id = opened
                .as_str()
                .and_then(|id| Name::new(id).ok())
                .ok_or_else(|| {
                    RpcError::new(
                        casca_plugin::proto::codes::INTERNAL_ERROR,
                        "Ghostty answered no terminal id",
                    )
                })?;
            if let Some(changes) = self.changes.get() {
                // Read the new terminal and answer once the core has it.
                // Errors are reported by the poller; the id is answered either way.
                let _ = self.refresh(changes).await;
                changes.publish().await;
            }
            Ok(id)
        })
    }

    fn send_text<'a>(&'a self, node: &'a Name, text: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let terminal = self.terminal_id(node)?;
            let text = text.into();
            self.request(node, Request::Input { terminal, text })
                .await
                .map(drop)
        })
    }

    fn send_keys<'a>(&'a self, node: &'a Name, keys: &'a [Name]) -> Answer<'a, ()> {
        Box::pin(async move {
            if keys.len() > MAX_KEYS {
                return Err(RpcError::invalid_params(format!("at most {MAX_KEYS} keys")));
            }
            let parsed: Vec<Key> = keys
                .iter()
                .map(|k| Key::parse(k))
                .collect::<Result<_, _>>()
                .map_err(RpcError::invalid_params)?;
            let terminal = self.terminal_id(node)?;
            for Key { key, modifiers } in parsed {
                let request = Request::Key {
                    terminal: terminal.clone(),
                    key,
                    modifiers,
                };
                self.request(node, request).await?;
            }
            Ok(())
        })
    }
}
