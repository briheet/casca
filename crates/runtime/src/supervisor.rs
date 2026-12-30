//! The table of agent processes and the rules of their life: at most
//! `max_agents` live at once; starting until the agent says `hello`, failed
//! if it does not within the start timeout; stopped when asked, when the
//! runtime shuts down, or past a manifest limit (wall time, reported
//! tokens); never restarted. Every change of state is a [`Report`] for
//! the event log. Must not know about the socket or the wire format.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use casca_proto::manifest::{Limits, Manifest, ManifestKind};
use casca_proto::methods::runtime::{
    FAILED_EVENT, RunState, Running, STARTED_EVENT, STOPPED_EVENT, USAGE_EVENT,
};
use casca_proto::methods::task::Usage;
use casca_proto::{Name, NodeId, RpcError, codes};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::launch::{Denial, Findings, Launch, Launcher, Start};
use crate::process::{AgentProcess, Exit, Setting};
use crate::usage::UsageBook;

/// Most agent processes alive at once.
pub const MAX_AGENTS: usize = 16;
/// Largest log file per agent run.
pub const MAX_LOG_BYTES: u64 = 1 << 20;
/// Between TERM and KILL.
pub const GRACE: Duration = Duration::from_secs(5);
/// From the start of the process to the agent's `hello`.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Ended agents kept for `runtime.list`.
const MAX_ENDED: usize = 32;
/// Reports queued for the event log before agent tasks wait.
const REPORT_QUEUE: usize = 64;

/// The caps the runtime runs with.
#[derive(Debug, Clone, Copy)]
pub struct Caps {
    pub max_agents: usize,
    pub max_log_bytes: u64,
    pub grace: Duration,
    pub start_timeout: Duration,
}

impl Default for Caps {
    fn default() -> Self {
        Caps {
            max_agents: MAX_AGENTS,
            max_log_bytes: MAX_LOG_BYTES,
            grace: GRACE,
            start_timeout: START_TIMEOUT,
        }
    }
}

/// One event for the core's log: its kind (`runtime.*`), the agent as it is
/// now, and the traces it belongs in (the start call's, an open task's).
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub kind: &'static str,
    pub running: Running,
    pub traces: Vec<Name>,
    pub detail: Detail,
}

/// What a report says beyond the agent's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detail {
    None,
    /// For `runtime.started`: which launcher, the policy file it enforces,
    /// and why that launcher.
    Launched {
        launcher: Launcher,
        policy: Option<PathBuf>,
        note: String,
    },
    /// For `runtime.denied`: one access the sandbox refused.
    Denied {
        launcher: Launcher,
        denial: Denial,
    },
}

/// An access the sandbox refused the agent, as its launcher reported it
/// after the run; the core records it as problem `sandbox.denied`.
pub use casca_proto::methods::runtime::DENIED_EVENT;

/// Why the runtime ends a process.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cause {
    Asked(String),
    Wall(u64),
    /// Why, and the trace of the task whose report passed the limit.
    Tokens(String, Option<Name>),
    NoHello,
}

#[derive(Debug)]
struct Slot {
    running: Running,
    started: Instant,
    /// Set once it ended; for evicting the oldest ended slot.
    ended: Option<Instant>,
    /// The trace of the start call, and of the agent's latest open task.
    trace: Option<Name>,
    task_trace: Option<Name>,
    book: UsageBook,
    stop: mpsc::Sender<Cause>,
    done: watch::Receiver<bool>,
}

impl Slot {
    fn live(&self) -> bool {
        self.ended.is_none()
    }

    fn snapshot(&self) -> Running {
        let mut running = self.running.clone();
        if self.live() {
            running.wall_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        }
        running
    }

    fn report(&self, kind: &'static str) -> Report {
        self.report_with(kind, Detail::None)
    }

    fn report_with(&self, kind: &'static str, detail: Detail) -> Report {
        Report {
            kind,
            running: self.snapshot(),
            traces: self.trace.iter().chain(&self.task_trace).cloned().collect(),
            detail,
        }
    }
}

/// Starts, observes and stops agent processes. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    launch: Box<dyn Launch>,
    home: PathBuf,
    socket: PathBuf,
    caps: Caps,
    table: Mutex<BTreeMap<Name, Slot>>,
    reports: mpsc::Sender<Report>,
}

impl Supervisor {
    /// A supervisor for agents of the casca home `home`, whose core listens
    /// on `socket`. Its reports arrive on the receiver, which must be read.
    pub fn new(
        launch: Box<dyn Launch>,
        home: PathBuf,
        socket: PathBuf,
        caps: Caps,
    ) -> (Supervisor, mpsc::Receiver<Report>) {
        let (reports, receiver) = mpsc::channel(REPORT_QUEUE);
        let inner = Inner {
            launch,
            home,
            socket,
            caps,
            table: Mutex::new(BTreeMap::new()),
            reports,
        };
        (
            Supervisor {
                inner: Arc::new(inner),
            },
            receiver,
        )
    }

    fn table(&self) -> MutexGuard<'_, BTreeMap<Name, Slot>> {
        self.inner
            .table
            .lock()
            .expect("agent table mutex poisoned: a thread panicked while holding it")
    }

    async fn send(&self, report: Option<Report>) {
        if let Some(report) = report {
            // Closed only when the runtime is ending; nothing to log to then.
            let _ = self.inner.reports.send(report).await;
        }
    }

    /// Start the agent of `manifest`. A process that cannot be started is
    /// returned (and reported) as `failed`; a refusal is an error.
    pub async fn start(
        &self,
        manifest: &Manifest,
        trace: Option<Name>,
    ) -> Result<Running, RpcError> {
        let run = match (&manifest.run, manifest.kind) {
            (Some(run), ManifestKind::Agent | ManifestKind::Operator | ManifestKind::Plugin) => {
                run.clone()
            }
            _ => {
                return Err(RpcError::invalid_params(format!(
                    "{} is not an agent or plugin with `run` in its manifest",
                    manifest.name
                )));
            }
        };
        let agent = manifest.name.clone();
        let (stop, stops) = mpsc::channel(1);
        let (done_tx, done) = watch::channel(false);
        {
            let mut table = self.table();
            if table.get(&agent).is_some_and(Slot::live) {
                return Err(RpcError::not_allowed(format!("{agent} is already running")));
            }
            if table.values().filter(|s| s.live()).count() >= self.inner.caps.max_agents {
                return Err(RpcError::new(
                    codes::LIMIT_EXCEEDED,
                    format!(
                        "{} agents are running, the most allowed",
                        self.inner.caps.max_agents
                    ),
                ));
            }
            let running = Running {
                agent: agent.clone(),
                state: RunState::Starting,
                pid: None,
                wall_ms: 0,
                usage: Usage::default(),
                limits: run.limits,
                reason: String::new(),
            };
            let slot = Slot {
                running,
                started: Instant::now(),
                ended: None,
                trace,
                task_trace: None,
                book: UsageBook::default(),
                stop,
                done,
            };
            table.insert(agent.clone(), slot);
        }
        // In a task of its own, so that a caller that goes away mid-start
        // cannot leave a slot that never ends.
        let start = Start {
            name: agent,
            manifest: manifest.clone(),
            run,
            home: self.inner.home.clone(),
            socket: self.inner.socket.clone(),
        };
        let launched = tokio::spawn(self.clone().launch(start, stops, done_tx));
        launched.await.map_err(|_panicked| RpcError::internal())?
    }

    /// Prepare and spawn the process of a reserved slot and hand it to its
    /// watcher.
    async fn launch(
        self,
        start: Start,
        stops: mpsc::Receiver<Cause>,
        done: watch::Sender<bool>,
    ) -> Result<Running, RpcError> {
        let agent = start.name.clone();
        let limits = start.run.limits;
        let supervisor = self.clone();
        // The launcher reads and writes files: on a blocking thread.
        let prepared = tokio::task::spawn_blocking(move || supervisor.inner.launch.prepare(&start))
            .await
            .unwrap_or_else(|_panicked| Err("its launcher panicked".into()));
        let setting = Setting {
            home: &self.inner.home,
            socket: &self.inner.socket,
            max_log_bytes: self.inner.caps.max_log_bytes,
            grace: self.inner.caps.grace,
        };
        let spawned = match prepared {
            Ok(prepared) => {
                let detail = Detail::Launched {
                    launcher: prepared.launcher,
                    policy: prepared.policy.clone(),
                    note: prepared.note.clone(),
                };
                AgentProcess::spawn(prepared, agent.as_str(), setting)
                    .await
                    .map(|process| (process, detail))
            }
            Err(why) => Err(format!("not started: {why}")),
        };
        let (report, process) = match spawned {
            Ok((process, detail)) => {
                let report = self.update(&agent, |slot| {
                    slot.running.pid = Some(process.pid());
                    slot.started = Instant::now();
                    slot.report_with(STARTED_EVENT, detail.clone())
                });
                let launcher = match detail {
                    Detail::Launched { launcher, .. } => launcher,
                    _ => Launcher::Direct,
                };
                (report, Some((process, launcher)))
            }
            Err(why) => {
                let report = self.end(&agent, RunState::Failed, why, FAILED_EVENT, None);
                let _ = done.send(true);
                (report, None)
            }
        };
        let running = report.as_ref().map(|r| r.running.clone());
        // Sent before the watcher starts, so that `started` is logged before
        // any end.
        self.send(report).await;
        if let Some((process, launcher)) = process {
            tokio::spawn(
                self.clone()
                    .supervise(agent, process, launcher, limits, stops, done),
            );
        }
        running.ok_or_else(RpcError::internal)
    }

    /// Change the slot of `agent` while it is live.
    fn update<T>(&self, agent: &Name, change: impl FnOnce(&mut Slot) -> T) -> Option<T> {
        self.table().get_mut(agent).filter(|s| s.live()).map(change)
    }

    /// Record the end of `agent`, reported also in the trace `cause` if
    /// given, and drop the oldest ended slots past the cap.
    fn end(
        &self,
        agent: &Name,
        state: RunState,
        reason: String,
        kind: &'static str,
        cause: Option<Name>,
    ) -> Option<Report> {
        let mut table = self.table();
        let report = table.get_mut(agent).map(|slot| {
            slot.running.wall_ms =
                u64::try_from(slot.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            slot.running.state = state;
            slot.running.reason = reason;
            slot.ended = Some(Instant::now());
            if cause.is_some() {
                slot.task_trace = cause;
            }
            slot.report(kind)
        });
        while table.values().filter(|s| !s.live()).count() > MAX_ENDED {
            let oldest = table
                .iter()
                .filter_map(|(name, slot)| Some((slot.ended?, name.clone())))
                .min()
                .map(|(_, name)| name);
            if let Some(name) = oldest {
                table.remove(&name);
            }
        }
        report
    }

    /// Watch one process until it ends, then record why.
    async fn supervise(
        self,
        agent: Name,
        mut process: AgentProcess,
        launcher: Launcher,
        limits: Limits,
        mut stops: mpsc::Receiver<Cause>,
        done: watch::Sender<bool>,
    ) {
        let started = Instant::now();
        let wall = limits.wall_ms.map(|ms| started + Duration::from_millis(ms));
        let mut hello_by = Some(started + self.inner.caps.start_timeout);
        let mut quarter = 1u32;
        let stopped = loop {
            let next_quarter = limits
                .wall_ms
                .filter(|_| quarter < 4)
                .map(|ms| started + Duration::from_millis(ms) * quarter / 4);
            tokio::select! {
                exit = process.wait() => break Err(exit),
                Some(cause) = stops.recv() => break Ok(cause),
                () = Deadline(wall).reached() => break Ok(Cause::Wall(limits.wall_ms.unwrap_or(0))),
                () = Deadline(hello_by).reached() => {
                    hello_by = None;
                    if self.state(&agent) == Some(RunState::Starting) {
                        break Ok(Cause::NoHello);
                    }
                }
                () = Deadline(next_quarter).reached() => {
                    quarter += 1;
                    let report = self.update(&agent, |slot| slot.report(USAGE_EVENT));
                    self.send(report).await;
                }
            }
        };
        let cause_trace = match &stopped {
            Ok(Cause::Tokens(_, trace)) => trace.clone(),
            _ => None,
        };
        let (state, reason, kind) = match stopped {
            Err(exit) => {
                let kind = if exit.clean() {
                    STOPPED_EVENT
                } else {
                    FAILED_EVENT
                };
                (RunState::Exited, exit.to_string(), kind)
            }
            Ok(cause) => {
                let (exit, killed) = process.stop(self.inner.caps.grace).await;
                let how = Self::how(exit, killed, self.inner.caps.grace);
                match cause {
                    Cause::Asked(why) => (
                        RunState::Stopped,
                        format!("stopped: {why}; {how}"),
                        STOPPED_EVENT,
                    ),
                    Cause::Wall(ms) => (
                        RunState::Stopped,
                        format!("over its wall-time limit of {ms}ms; {how}"),
                        FAILED_EVENT,
                    ),
                    Cause::Tokens(why, _) => (
                        RunState::Stopped,
                        format!("over its token limit: {why}; {how}"),
                        FAILED_EVENT,
                    ),
                    Cause::NoHello => (
                        RunState::Failed,
                        format!(
                            "did not say hello within {}s; {how}",
                            self.inner.caps.start_timeout.as_secs_f32()
                        ),
                        FAILED_EVENT,
                    ),
                }
            }
        };
        if let Some(findings) = process.finish().await {
            self.report_denials(&agent, launcher, findings).await;
        }
        let report = self.end(&agent, state, reason, kind, cause_trace);
        self.send(report).await;
        let _ = done.send(true);
    }

    /// One `runtime.denied` report for each access the launcher says it
    /// refused, before the end is reported.
    async fn report_denials(&self, agent: &Name, launcher: Launcher, findings: Box<dyn Findings>) {
        // Reads the launcher's files: on a blocking thread.
        let denials = tokio::task::spawn_blocking(move || findings.denials())
            .await
            .unwrap_or_default();
        for denial in denials {
            let report = self.update(agent, |slot| {
                slot.report_with(DENIED_EVENT, Detail::Denied { launcher, denial })
            });
            self.send(report).await;
        }
    }

    /// `exited with code 0` or `killed by signal 9 after a 5s grace`.
    fn how(exit: Exit, killed: bool, grace: Duration) -> String {
        if killed {
            format!("{exit} after a {}s grace", grace.as_secs_f32())
        } else {
            exit.to_string()
        }
    }

    fn state(&self, agent: &Name) -> Option<RunState> {
        self.table().get(agent).map(|s| s.running.state)
    }

    /// The agent said `hello`: it is running.
    pub fn connected(&self, agent: &Name) {
        self.update(agent, |slot| {
            if slot.running.state == RunState::Starting {
                slot.running.state = RunState::Running;
            }
        });
    }

    /// The agent reported `usage`, cumulative for `task` (whose trace is
    /// `trace`); `ended` for the task's result. Past the token limit the
    /// agent is stopped.
    pub async fn usage(
        &self,
        agent: &Name,
        task: NodeId,
        usage: Usage,
        ended: bool,
        trace: Option<Name>,
    ) {
        let outcome = self.update(agent, |slot| {
            let recorded = slot.book.record(task, usage, ended, &slot.running.limits);
            slot.running.usage = slot.book.total();
            slot.task_trace = trace;
            let report = (recorded.quarter || ended).then(|| slot.report(USAGE_EVENT));
            if ended {
                slot.task_trace = None;
            }
            if let Some(why) = recorded.over {
                // Full only if a stop is already on its way.
                let _ = slot
                    .stop
                    .try_send(Cause::Tokens(why, slot.task_trace.clone()));
            }
            report
        });
        self.send(outcome.flatten()).await;
    }

    /// Every agent the runtime knows, live ones first, by name.
    pub fn list(&self) -> Vec<Running> {
        let table = self.table();
        let mut agents: Vec<(bool, Running)> =
            table.values().map(|s| (!s.live(), s.snapshot())).collect();
        agents.sort_by(|a, b| (a.0, &a.1.agent).cmp(&(b.0, &b.1.agent)));
        agents.into_iter().map(|(_, r)| r).collect()
    }

    /// Stop `agent` and wait until it has ended.
    pub async fn stop(&self, agent: &Name, reason: &str) -> Result<Running, RpcError> {
        let done = {
            let table = self.table();
            let slot = table.get(agent).ok_or_else(|| {
                RpcError::invalid_params(format!("{agent} was not started by this runtime"))
            })?;
            // Full only if a stop is already on its way; then wait for that one.
            let _ = slot.stop.try_send(Cause::Asked(reason.to_owned()));
            slot.done.clone()
        };
        Self::ended(done).await;
        self.table()
            .get(agent)
            .map(Slot::snapshot)
            .ok_or_else(RpcError::internal)
    }

    /// Stop every live agent and wait until all have ended.
    pub async fn stop_all(&self, reason: &str) {
        let dones: Vec<_> = self
            .table()
            .values()
            .filter(|s| s.live())
            .map(|slot| {
                let _ = slot.stop.try_send(Cause::Asked(reason.to_owned()));
                slot.done.clone()
            })
            .collect();
        for done in dones {
            Self::ended(done).await;
        }
    }

    async fn ended(mut done: watch::Receiver<bool>) {
        // An error means the task ended, which it does only after setting it.
        let _ = done.wait_for(|ended| *ended).await;
    }
}

/// A point in time that may not be set; an unset one is never reached.
#[derive(Debug, Clone, Copy)]
struct Deadline(Option<Instant>);

impl Deadline {
    async fn reached(self) {
        match self.0 {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    }
}
