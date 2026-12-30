//! The process-level shell: home directory, socket bind, stale-socket check,
//! file modes, the accept loop, the call-deadline sweep, and shutdown.
//! Assembles the log, registry, services and router. Must not know about
//! individual messages.

use std::future::Future;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use casca_proto::methods::status::Build;
use casca_proto::{Filter, PROTOCOL_VERSION};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::bridge::LogBridge;
use crate::connection::Connection;
use crate::crash::Crash;
use crate::log::EventLog;
use crate::manifests::Manifests;
use crate::problem::{Problem, ProblemKind};
use crate::registry::Registry;
use crate::router::Router;
use crate::services::debug::{self, DebugService};
use crate::services::event::{self, EventService};
use crate::services::manifest::{self, ManifestService};
use crate::services::node::{self, NodeService};
use crate::services::session::SessionService;
use crate::store::{CORE_ACTOR, NewEvent, Store};
use crate::tasks::Tasks;

pub use casca_proto::SOCKET_FILE;
pub const DB_FILE: &str = "casca.db";

/// Longest socket path the OS accepts: `sun_path` holds 104 bytes on macOS
/// and 108 on Linux, the terminating NUL included.
#[cfg(target_os = "macos")]
pub const MAX_SOCKET_PATH_BYTES: usize = 103;
#[cfg(not(target_os = "macos"))]
pub const MAX_SOCKET_PATH_BYTES: usize = 107;

/// Most simultaneous client connections. Each holds a few queues; a
/// machine's adapters, agents and CLI calls stay far below this.
const MAX_CONNECTIONS: usize = 256;
/// How often forwarded calls and tasks are checked against their
/// deadlines; a deadline is enforced at most this much late.
const SWEEP_INTERVAL: Duration = Duration::from_millis(250);
/// How long connections get to close on shutdown before they are aborted.
/// Longer than a connection's final flush.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// The user the daemon runs as: the only one allowed to own its home
/// directory and to connect to its socket (SEC-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner(u32);

/// Why a connection was refused before it was served.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    OtherUser(u32),
    TooMany,
    NoCredentials(String),
}

impl Owner {
    /// The uid of this process. Read from a socket pair, because std has no
    /// `getuid` and this crate forbids `unsafe`.
    fn current() -> Result<Owner> {
        let (end, _other) = UnixStream::pair().context("reading the daemon's own uid")?;
        Ok(Owner(
            end.peer_cred()
                .context("reading the daemon's own uid")?
                .uid(),
        ))
    }

    /// An existing home must belong to us and be closed to group and others.
    /// It is refused, not repaired: a wrong owner or mode means someone else
    /// may have put files there.
    fn check_home(self, home: &Path, owner: u32, mode: u32) -> Result<()> {
        let home = home.display();
        ensure!(
            owner == self.0,
            "{home} is owned by uid {owner}, not by uid {}; refusing to use it",
            self.0
        );
        let mode = mode & 0o777;
        ensure!(
            mode & 0o077 == 0,
            "{home} has mode {mode:o}, which lets other users in; run `chmod 700 {home}`"
        );
        Ok(())
    }

    /// Whether a peer with this uid may connect while `open` connections
    /// are served. SEC-4: the socket mode already keeps other users out;
    /// this holds even if the mode is changed.
    fn admit(self, peer: std::io::Result<u32>, open: usize) -> Result<(), Refusal> {
        match peer {
            Ok(uid) if uid != self.0 => Err(Refusal::OtherUser(uid)),
            Ok(_) if open >= MAX_CONNECTIONS => Err(Refusal::TooMany),
            Ok(_) => Ok(()),
            Err(e) => Err(Refusal::NoCredentials(e.to_string())),
        }
    }
}

impl Refusal {
    /// The `client.refused` event that records it.
    fn event(&self) -> NewEvent {
        let (subject, summary) = match self {
            Refusal::OtherUser(uid) => (
                "other-user",
                format!("connection refused: peer is uid {uid}, not the daemon's user"),
            ),
            Refusal::TooMany => (
                "too-many",
                format!("connection refused: {MAX_CONNECTIONS} connections already open"),
            ),
            Refusal::NoCredentials(e) => (
                "no-credentials",
                format!("connection refused: cannot read peer credentials: {e}"),
            ),
        };
        NewEvent {
            problem: Some(Problem::new(
                ProblemKind::PeerRefused,
                subject,
                summary.clone(),
            )),
            ..NewEvent::new(CORE_ACTOR, "client.refused", summary)
        }
    }
}

/// The core, assembled around one event store.
pub struct Daemon {
    log: Arc<EventLog>,
    router: Arc<Router>,
    started: Instant,
    build: Build,
    /// Where to look for a crash file at start; `None` for a store without
    /// a home.
    home: Option<PathBuf>,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Daemon")
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

/// Most traces `recover` closes after an unclean end; older ones stay open.
const MAX_ABANDONED_TRACES: usize = 100;

impl Daemon {
    /// Run the daemon in `home` until `shutdown` resolves; removes the socket
    /// on exit. While it runs, `bridge` copies its warnings and errors into
    /// its event log.
    pub async fn run(
        home: &Path,
        shutdown: impl Future<Output = ()>,
        bridge: &LogBridge,
    ) -> Result<()> {
        let listener = Self::bind(home).await?;
        let result = match Self::open(home) {
            Ok(daemon) => {
                bridge.connect(&daemon.log);
                daemon.serve(listener, shutdown).await
            }
            Err(e) => Err(e),
        };
        // Startup/shutdown path, not the accept loop (ASYNC-1 exception). A
        // failure leaves a stale socket, which the next start replaces.
        let _ = std::fs::remove_file(home.join(SOCKET_FILE));
        result
    }

    /// What this binary was built from.
    pub fn build() -> Build {
        Build {
            version: env!("CARGO_PKG_VERSION").into(),
            git_rev: Some(env!("CASCA_GIT_REV"))
                .filter(|rev| !rev.is_empty())
                .map(Into::into),
            rustc: env!("CASCA_RUSTC").into(),
            protocol_version: PROTOCOL_VERSION,
        }
    }

    /// Whether `home` exists, belongs to this user and is closed to others.
    pub fn check_home(home: &Path) -> Result<()> {
        let existing =
            std::fs::metadata(home).with_context(|| format!("reading {}", home.display()))?;
        Owner::current()?.check_home(home, existing.uid(), existing.mode())
    }

    /// Create `home` (0700) if missing, check it if not, and bind the socket
    /// (0600). Fails if a daemon already accepts connections on it; a stale
    /// socket file is replaced.
    pub async fn bind(home: &Path) -> Result<UnixListener> {
        let socket = home.join(SOCKET_FILE);
        let length = socket.as_os_str().len();
        ensure!(
            length <= MAX_SOCKET_PATH_BYTES,
            "socket path {} is {length} bytes, over the OS limit of {MAX_SOCKET_PATH_BYTES}; \
             use a shorter home (--home)",
            socket.display()
        );
        match std::fs::metadata(home) {
            Ok(existing) => Owner::current()?.check_home(home, existing.uid(), existing.mode())?,
            Err(_missing) => std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(home)
                .with_context(|| format!("creating {}", home.display()))?,
        }
        if socket.symlink_metadata().is_ok() {
            if UnixStream::connect(&socket).await.is_ok() {
                bail!("daemon is already running on {}", socket.display());
            }
            std::fs::remove_file(&socket)
                .with_context(|| format!("removing stale {}", socket.display()))?;
        }
        let listener =
            UnixListener::bind(&socket).with_context(|| format!("binding {}", socket.display()))?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting mode of {}", socket.display()))?;
        Ok(listener)
    }

    /// Assemble the core around the event log in `home`, which must exist
    /// (`bind` creates it). A crash file there is reported when it serves.
    pub fn open(home: &Path) -> Result<Self> {
        let db = home.join(DB_FILE);
        let store =
            Store::open(&db).with_context(|| format!("opening event log {}", db.display()))?;
        let mut daemon = Self::assemble(store, Some(home))?;
        daemon.home = Some(home.to_owned());
        Ok(daemon)
    }

    /// Assemble the core around `store`, which moves to its own thread,
    /// with no home: no manifests.
    pub fn new(store: Store) -> Result<Self> {
        Self::assemble(store, None)
    }

    fn assemble(store: Store, home: Option<&Path>) -> Result<Self> {
        let started = Instant::now();
        let build = Self::build();
        let log = Arc::new(EventLog::start(store)?);
        let registry = Arc::new(Registry::new(vec![
            event::NAMESPACE,
            debug::NAMESPACE,
            node::NAMESPACE,
            manifest::NAMESPACE,
            "agent",
            "task",
            "approval",
        ]));
        let manifests = home.map(|h| h.join(casca_proto::manifest::MANIFEST_DIR));
        if let Some(dir) = &manifests {
            registry.set_manifests(Manifests::load(dir));
        }
        let tasks = Arc::new(Tasks::default());
        let services: Vec<Box<dyn crate::services::Service>> = vec![
            Box::new(EventService::new(
                log.clone(),
                registry.clone(),
                tasks.clone(),
            )),
            Box::new(SessionService {
                log: log.clone(),
                registry: registry.clone(),
                started,
                build: build.clone(),
            }),
            Box::new(DebugService {
                log: log.clone(),
                registry: registry.clone(),
            }),
            Box::new(NodeService {
                log: log.clone(),
                registry: registry.clone(),
                tasks: tasks.clone(),
            }),
            Box::new(ManifestService {
                log: log.clone(),
                registry: registry.clone(),
                dir: manifests,
            }),
        ];
        let router = Arc::new(Router::new(log.clone(), registry, tasks, services));
        Ok(Daemon {
            log,
            router,
            started,
            build,
            home: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn router(&self) -> &Arc<Router> {
        &self.router
    }

    #[cfg(test)]
    pub(crate) fn log(&self) -> &EventLog {
        &self.log
    }

    /// Before `core.started`: report what the previous run left behind, a
    /// crash file, and a `core.started` with no `core.stopped` after it.
    /// Close the traces whose calls were open when the previous run died,
    /// so they read as failed instead of running forever.
    async fn abandon_open_calls(&self, started: i64) {
        let open = self
            .log
            .read(|store| store.open_traces(MAX_ABANDONED_TRACES))
            .await;
        let open = match open {
            Ok(open) => open,
            Err(e) => {
                tracing::error!(error = format!("{e:#}"), "listing open traces");
                return;
            }
        };
        for (trace_id, calls) in open {
            let summary = format!(
                "{calls} calls open when the run started at event #{started} ended without core.stopped"
            );
            let problem = Problem::new(ProblemKind::CallAbandoned, "previous run", summary.clone());
            self.log
                .record(NewEvent {
                    trace_id: Some(trace_id),
                    problem: Some(problem),
                    ..NewEvent::new(CORE_ACTOR, "call.abandoned", summary)
                })
                .await;
        }
    }

    async fn recover(&self) {
        let crashed = match &self.home {
            Some(home) => match Crash::take(home) {
                Ok(crash) => crash,
                Err(e) => {
                    tracing::error!(
                        error = format!("{e:#}"),
                        "reading the crash file of the previous run"
                    );
                    None
                }
            },
            None => None,
        };
        if let Some(crash) = crashed {
            let summary = format!("previous run panicked: {}", crash.headline);
            // The path first: summaries are cut at 200 characters.
            let problem = Problem::new(
                ProblemKind::Panic,
                &crash.headline,
                format!("report {}: {summary}", crash.archived.display()),
            );
            self.log
                .record(NewEvent {
                    payload: Some(serde_json::json!({"report": crash.text, "file": crash.archived.display().to_string()})),
                    problem: Some(problem),
                    ..NewEvent::new(CORE_ACTOR, "core.crashed", summary)
                })
                .await;
        }
        let last = |kind: &'static str| async move {
            let filter = Filter {
                kind_prefix: Some(kind.into()),
                trace_id: None,
            };
            let found = self
                .log
                .read(move |store| store.query(&filter, None, 1, true))
                .await;
            found.map(|mut events| events.pop())
        };
        match (last("core.started").await, last("core.stopped").await) {
            (Ok(Some(started)), Ok(stopped))
                if stopped.as_ref().is_none_or(|s| s.id < started.id) =>
            {
                let summary = format!(
                    "previous run (started at event #{}: {}) ended without core.stopped",
                    started.id, started.summary
                );
                let problem = Problem::new(
                    ProblemKind::UncleanShutdown,
                    "previous run",
                    summary.clone(),
                );
                self.log
                    .record(NewEvent {
                        parent_id: Some(started.id),
                        problem: Some(problem),
                        ..NewEvent::new(CORE_ACTOR, "core.unclean", summary)
                    })
                    .await;
                self.abandon_open_calls(started.id).await;
            }
            (Err(e), _) | (_, Err(e)) => {
                tracing::error!(
                    error = format!("{e:#}"),
                    "checking how the previous run ended"
                );
            }
            _ => {}
        }
    }

    /// Serve clients on `listener` until `shutdown` resolves, then close
    /// every connection, record `core.stopped` as the last event, and stop
    /// the storage thread once everything is committed.
    pub async fn serve(
        self,
        listener: UnixListener,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()> {
        self.recover().await;
        let Daemon {
            log,
            router,
            started,
            build,
            home: _,
        } = self;
        let summary = format!("{build} pid {}", std::process::id());
        log.record(NewEvent {
            // The build always serialises; `ok()` only satisfies the type.
            payload: serde_json::to_value(&build).ok(),
            ..NewEvent::new(CORE_ACTOR, "core.started", summary)
        })
        .await;
        for event in ManifestService::events(&router.registry().manifests(), "start") {
            log.record(event).await;
        }
        let owner = Owner::current()?;

        let (stop, stopping) = watch::channel(false);
        let mut connections = JoinSet::new();
        let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                // A connection task ended; its result is `()`.
                Some(_) = connections.join_next() => {}
                _ = sweep.tick() => router.tick(tokio::time::Instant::now()).await,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let peer = stream.peer_cred().map(|peer| peer.uid());
                        match owner.admit(peer, connections.len()) {
                            Ok(()) => {
                                connections.spawn(Connection::serve(router.clone(), stream, stopping.clone()));
                            }
                            Err(refusal) => log.record(refusal.event()).await,
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "accepting a connection on the socket failed; retrying in 100ms");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                },
            }
        }

        // ASYNC-9: stop accepting, tell connections to close, wait for them
        // with a bound, then write the final event.
        drop(listener);
        // No receiver left means no connection is open.
        let _ = stop.send(true);
        let closed = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout(SHUTDOWN_GRACE, closed).await.is_err() {
            tracing::warn!(
                remaining = connections.len(),
                "connections did not close within the shutdown grace; aborting them"
            );
            connections.shutdown().await;
        }
        let summary = format!("uptime {}s", started.elapsed().as_secs());
        log.record(NewEvent::new(CORE_ACTOR, "core.stopped", summary))
            .await;
        // ASYNC-8: the storage thread commits what is queued, then is joined.
        log.close().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-4: a home of another user, or open to group or others, is refused.
    #[tokio::test]
    async fn home_with_wrong_owner_or_mode_is_refused_and_not_changed() {
        let me = Owner::current().unwrap();
        let home = Path::new("/h");
        assert!(me.check_home(home, me.0, 0o40700).is_ok());
        let foreign = me
            .check_home(home, me.0 + 1, 0o40700)
            .unwrap_err()
            .to_string();
        assert!(foreign.contains("is owned by uid"), "{foreign}");

        let dir = tempfile::tempdir().unwrap();
        let mode =
            |m| std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(m)).unwrap();
        for open in [0o750, 0o705, 0o755] {
            mode(open);
            let error = Daemon::bind(dir.path()).await.unwrap_err().to_string();
            assert!(
                error.contains("lets other users in") && error.contains("chmod 700"),
                "{error}"
            );
            assert_eq!(
                std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
                open
            );
            assert!(!dir.path().join(SOCKET_FILE).exists());
        }
        mode(0o700);
        assert!(Daemon::bind(dir.path()).await.is_ok());
    }

    /// SEC-4 and the connection cap, decided without a second user or 256
    /// sockets: a foreign uid, a full table and unreadable credentials are
    /// each refused, and each refusal is a `peer.refused` problem.
    #[test]
    fn peers_are_admitted_only_as_the_owner_and_below_the_cap() {
        let me = Owner(501);
        assert_eq!(me.admit(Ok(501), 0), Ok(()));
        assert_eq!(me.admit(Ok(502), 0), Err(Refusal::OtherUser(502)));
        assert_eq!(me.admit(Ok(501), MAX_CONNECTIONS), Err(Refusal::TooMany));
        let unreadable = std::io::Error::other("no creds");
        assert!(matches!(
            me.admit(Err(unreadable), 0),
            Err(Refusal::NoCredentials(_))
        ));
        let event = Refusal::OtherUser(502).event();
        let problem = event.problem.unwrap();
        assert_eq!(
            (event.kind.as_str(), problem.kind),
            ("client.refused", ProblemKind::PeerRefused)
        );
        assert!(problem.summary.contains("uid 502"), "{}", problem.summary);
    }
}
