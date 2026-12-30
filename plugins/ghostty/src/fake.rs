//! A Ghostty that exists only in memory, behind the same `Bridge`: for the
//! tests and for `casca-ghostty --fake` in the smoke test, which must not
//! touch the real Ghostty. It starts with one window, tab and terminal,
//! keeps every request it got, and can be told to be absent or to fail.

use std::sync::{Mutex, MutexGuard};

use casca_plugin::proto::methods::terminal::Place;
use serde_json::Value;

use crate::bridge::{Bridge, BridgeError, Kind, Request};
use crate::snapshot::{Snapshot, Tab, Terminal, Window};

/// Most requests the fake keeps.
const MAX_LOG: usize = 1000;

#[derive(Debug)]
pub struct FakeGhostty(Mutex<Fake>);

#[derive(Debug)]
struct Fake {
    snapshot: Snapshot,
    /// What every request answers instead, while set.
    failure: Option<BridgeError>,
    log: Vec<Request>,
    next: u32,
}

impl Default for FakeGhostty {
    fn default() -> Self {
        let mut fake = Fake {
            snapshot: Snapshot {
                version: "1.4.0".into(),
                windows: Vec::new(),
            },
            failure: None,
            log: Vec::new(),
            next: 0,
        };
        fake.window();
        FakeGhostty(Mutex::new(fake))
    }
}

impl FakeGhostty {
    fn lock(&self) -> MutexGuard<'_, Fake> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Make every request fail with `failure`, or work again (`None`).
    pub fn fail(&self, failure: Option<BridgeError>) {
        self.lock().failure = failure;
    }

    /// The requests so far, oldest first, without the snapshots.
    pub fn requests(&self) -> Vec<Request> {
        let fake = self.lock();
        fake.log
            .iter()
            .filter(|r| **r != Request::Snapshot)
            .cloned()
            .collect()
    }

    pub fn snapshots(&self) -> usize {
        self.lock()
            .log
            .iter()
            .filter(|r| **r == Request::Snapshot)
            .count()
    }

    /// Rename the first terminal, as a running command would.
    pub fn retitle(&self, name: &str) {
        let mut fake = self.lock();
        let first = fake
            .snapshot
            .windows
            .first_mut()
            .and_then(|w| w.tabs.first_mut());
        if let Some(t) = first.and_then(|t| t.terminals.first_mut()) {
            t.name = name.into();
        }
    }
}

impl Fake {
    fn terminal(&mut self) -> Terminal {
        self.next += 1;
        Terminal {
            id: format!("00000000-0000-0000-0000-{:012}", self.next),
            name: "zsh".into(),
            tty: format!("/dev/fake{}", self.next),
        }
    }

    /// A new tab, and its terminal's id.
    fn tab(&mut self) -> (Tab, String) {
        let terminal = self.terminal();
        let id = terminal.id.clone();
        let tab = Tab {
            id: format!("tab-{:x}", self.next),
            name: "zsh".into(),
            terminals: vec![terminal],
        };
        (tab, id)
    }

    /// A new window; answers its terminal's id.
    fn window(&mut self) -> String {
        let (tab, terminal) = self.tab();
        let id = format!("tab-group-{:x}", self.next);
        self.snapshot.windows.push(Window {
            id,
            name: "zsh".into(),
            tabs: vec![tab],
        });
        terminal
    }

    fn serve(&mut self, request: &Request) -> Result<Value, BridgeError> {
        let windows = &mut self.snapshot.windows;
        let gone = || BridgeError::Gone;
        match request {
            Request::Snapshot => {
                serde_json::to_value(&self.snapshot).map_err(|e| BridgeError::Failed(e.to_string()))
            }
            Request::Open {
                place: Place::Window,
                ..
            } => Ok(self.window().into()),
            Request::Open {
                place: Place::Tab,
                window,
                ..
            } => {
                let (tab, id) = self.tab();
                let w = self
                    .snapshot
                    .windows
                    .iter_mut()
                    .find(|w| Some(&w.id) == window.as_ref())
                    .ok_or_else(gone)?;
                w.tabs.push(tab);
                Ok(id.into())
            }
            Request::Open {
                place: Place::Split,
                terminal,
                ..
            } => {
                let new = self.terminal();
                let id = new.id.clone();
                let tab = self
                    .snapshot
                    .windows
                    .iter_mut()
                    .flat_map(|w| &mut w.tabs)
                    .find(|t| t.terminals.iter().any(|x| Some(&x.id) == terminal.as_ref()))
                    .ok_or_else(gone)?;
                tab.terminals.push(new);
                Ok(id.into())
            }
            Request::Close(e) => {
                let before = Self::count(windows);
                match e.kind {
                    Kind::Window => windows.retain(|w| w.id != e.id),
                    Kind::Tab => windows
                        .iter_mut()
                        .for_each(|w| w.tabs.retain(|t| t.id != e.id)),
                    Kind::Terminal => windows
                        .iter_mut()
                        .flat_map(|w| &mut w.tabs)
                        .for_each(|t| t.terminals.retain(|x| x.id != e.id)),
                }
                windows
                    .iter_mut()
                    .for_each(|w| w.tabs.retain(|t| !t.terminals.is_empty()));
                windows.retain(|w| !w.tabs.is_empty());
                if Self::count(windows) == before {
                    return Err(gone());
                }
                Ok(Value::Null)
            }
            Request::Action { .. } => Ok(Value::Bool(true)),
            Request::Focus(_) | Request::Input { .. } | Request::Key { .. } => Ok(Value::Null),
        }
    }

    fn count(windows: &[Window]) -> usize {
        windows
            .iter()
            .flat_map(|w| &w.tabs)
            .map(|t| 1 + t.terminals.len())
            .sum::<usize>()
            + windows.len()
    }
}

impl Bridge for FakeGhostty {
    async fn call(&self, request: Request) -> Result<Value, BridgeError> {
        let mut fake = self.lock();
        if fake.log.len() < MAX_LOG {
            fake.log.push(request.clone());
        }
        if let Some(failure) = fake.failure.clone() {
            return Err(failure);
        }
        fake.serve(&request)
    }
}
