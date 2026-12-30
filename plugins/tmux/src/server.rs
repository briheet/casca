//! One tmux server, kept in view: attach a control client, read a snapshot
//! on every notification (and every [`REFRESH`] for what tmux does not
//! notify, such as a pane's current command), and when the server goes
//! away, publish nothing and attach again with backoff. Implements [`Tmux`]
//! over whichever connection is current. Must not know about casca calls.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use casca_plugin::{Changes, Emitter};
use casca_proto::Name;
use casca_proto::methods::event::EmitParams;
use tokio::sync::Notify;

use crate::connection::Connection;
use crate::snapshot::Snapshot;
use crate::tmux::{Reply, Tmux, TmuxError};

/// Re-read even without a notification.
pub(crate) const REFRESH: Duration = Duration::from_secs(1);
/// Bounds of the wait between attach attempts.
pub(crate) const MIN_BACKOFF: Duration = Duration::from_millis(250);
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// Notifications arriving within this are read as one change.
const SETTLE: Duration = Duration::from_millis(20);

/// Whether the server can be reached. Each change is one event:
/// `tmux.unavailable` (with why), which the core records as problem
/// `plugin.unavailable`, or `tmux.available`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Availability {
    Available,
    Unavailable(String),
}

#[derive(Debug)]
pub(crate) struct Server {
    /// The `-L` name; `None` is tmux's default server.
    pub(crate) socket: Option<String>,
    inner: Mutex<Inner>,
    /// The runner's handles, set once it exists (it needs the plugin, which
    /// needs this; requests3.md T7).
    kit: OnceLock<(Changes, Emitter)>,
}

#[derive(Debug, Default)]
struct Inner {
    connection: Option<Arc<dyn Tmux>>,
    snapshot: Snapshot,
}

impl Server {
    pub(crate) fn new(socket: Option<String>) -> Server {
        Server {
            socket,
            inner: Mutex::new(Inner::default()),
            kit: OnceLock::new(),
        }
    }

    /// Publish through `changes` and report through `emitter`.
    pub(crate) fn use_runner(&self, changes: Changes, emitter: Emitter) {
        // Set once, by `run`; a second call keeps the first.
        let _ = self.kit.set((changes, emitter));
    }

    fn changed(&self) {
        if let Some((changes, _)) = self.kit.get() {
            changes.notify();
        }
    }

    /// Republish now and wait until the core has the tree; `false` if
    /// there is no runner.
    pub(crate) async fn publish(&self) -> bool {
        match self.kit.get() {
            Some((changes, _)) => changes.publish().await,
            None => false,
        }
    }

    /// Write `now` as an event unless it was the last one written. Before
    /// the runner has connected the emit fails and is tried again on the
    /// next call.
    async fn report(&self, now: &Availability, reported: &mut Option<Availability>) {
        if reported.as_ref() == Some(now) {
            return;
        }
        let Some((_, emitter)) = self.kit.get() else {
            return;
        };
        let (kind, summary) = match now {
            Availability::Available => ("tmux.available", "tmux server reachable".to_owned()),
            Availability::Unavailable(why) => ("tmux.unavailable", why.clone()),
        };
        let params = EmitParams {
            kind: Name::from(kind),
            summary,
            payload: None,
            trace_id: None,
            parent_id: None,
        };
        if emitter.emit(&params).await.is_ok() {
            *reported = Some(now.clone());
        }
    }

    /// A server already connected through `tmux`, which [`Server::watch`]
    /// does not replace: for tests with a fake.
    #[cfg(test)]
    pub(crate) fn with(tmux: Arc<dyn Tmux>) -> Server {
        let server = Server::new(Some("fake".into()));
        server.lock().connection = Some(tmux);
        server
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("tmux server lock poisoned")
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.lock().snapshot.clone()
    }

    /// Read the server again; publish if anything changed.
    pub(crate) async fn refresh(&self) {
        let Ok(snapshot) = Snapshot::fetch(self).await else {
            return;
        };
        let changed = {
            let mut inner = self.lock();
            let changed = inner.snapshot != snapshot;
            inner.snapshot = snapshot;
            changed
        };
        if changed {
            self.changed();
        }
    }

    /// Forever: attach, follow, and attach again when the server is gone.
    pub(crate) async fn watch(self: Arc<Self>) {
        let changed = Arc::new(Notify::new());
        let mut backoff = MIN_BACKOFF;
        let mut reported = None;
        loop {
            let connection = match Connection::attach(self.socket.as_deref(), changed.clone()).await
            {
                Ok(connection) => Arc::new(connection),
                Err(e) => {
                    self.report(&Availability::Unavailable(e.to_string()), &mut reported)
                        .await;
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            };
            backoff = MIN_BACKOFF;
            let current: Arc<dyn Tmux> = connection.clone();
            self.lock().connection = Some(current);
            loop {
                self.report(&Availability::Available, &mut reported).await;
                self.refresh().await;
                tokio::select! {
                    () = connection.closed() => break,
                    () = changed.notified() => tokio::time::sleep(SETTLE).await,
                    () = tokio::time::sleep(REFRESH) => {}
                }
            }
            *self.lock() = Inner::default();
            self.changed();
        }
    }
}

impl Tmux for Server {
    fn run<'a>(&'a self, line: &'a str) -> Reply<'a> {
        let connection = self.lock().connection.clone();
        Box::pin(async move {
            let connection = connection.ok_or_else(|| {
                TmuxError::Unavailable(match &self.socket {
                    Some(name) => format!("no tmux server on socket {name}"),
                    None => "no tmux server".into(),
                })
            })?;
            connection.run(line).await
        })
    }
}
