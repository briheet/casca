//! One agent process: started with only the listed environment, in its own
//! process group, its output captured and a watchdog guarding the group;
//! waited for; stopped with TERM and, after the grace period, KILL; and
//! cleaned up so that nothing of its group outlives it. Must not know
//! about the protocol, limits or other agents.

use std::fmt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use casca_proto::manifest::{AGENT_ENV, SOCKET_ENV};
use tokio::process::Child;
use tokio::task::JoinHandle;

use crate::group::{ProcessGroup, Signal};
use crate::launch::{Findings, Prepared};
use crate::output::AgentLog;
use crate::watchdog::Watchdog;

/// The casca home, for a participant that expands `<home>/...` paths.
pub const HOME_ENV: &str = "CASCA_HOME";
/// The agents' working directory, under the casca home.
pub const WORK_DIR: &str = "runtime";
/// How long output still in the pipe is copied after the group has ended.
const DRAIN: Duration = Duration::from_secs(1);

/// Where an agent runs and what it may write.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Setting<'a> {
    pub(crate) home: &'a Path,
    pub(crate) socket: &'a Path,
    pub(crate) max_log_bytes: u64,
    pub(crate) grace: Duration,
}

#[derive(Debug)]
pub(crate) struct AgentProcess {
    child: Child,
    group: ProcessGroup,
    watchdog: Watchdog,
    copier: JoinHandle<()>,
    findings: Option<Box<dyn Findings>>,
}

/// How a process ended, for people: `exited with code 3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Exit(pub(crate) ExitStatus);

impl Exit {
    /// Ended with code 0.
    pub(crate) fn clean(self) -> bool {
        self.0.success()
    }
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.0.code(), self.0.signal()) {
            (Some(code), _) => write!(f, "exited with code {code}"),
            (None, Some(signal)) => write!(f, "killed by signal {signal}"),
            (None, None) => f.write_str("ended"),
        }
    }
}

impl AgentProcess {
    /// Start `agent` as prepared by its launcher. The error is one line,
    /// for the report.
    pub(crate) async fn spawn(
        prepared: Prepared,
        agent: &str,
        setting: Setting<'_>,
    ) -> Result<AgentProcess, String> {
        let Prepared {
            mut command,
            env,
            cwd,
            stderr,
            findings,
            ..
        } = prepared;
        let program = Path::new(command.get_program()).to_owned();
        if !program.is_absolute() {
            return Err(format!(
                "{} is not an absolute path; agents get no PATH",
                program.display()
            ));
        }
        // The launcher's own standard error, apart from the agent's log.
        let own_stderr = match stderr {
            Some(path) => Some(
                tokio::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&path)
                    .await
                    .map_err(|e| format!("cannot open {}: {e}", path.display()))?
                    .into_std()
                    .await,
            ),
            None => None,
        };
        let capture = AgentLog::capture(setting.home, agent, setting.max_log_bytes)
            .await
            .map_err(|e| format!("cannot open its log: {e}"))?;
        // Only the listed environment: the launcher's, the socket, the home
        // and the agent's name.
        command
            .env_clear()
            .envs(env)
            .env(SOCKET_ENV, setting.socket)
            .env(HOME_ENV, setting.home)
            .env(AGENT_ENV, agent)
            .current_dir(cwd)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(capture.stdout);
        match own_stderr {
            Some(file) => command.stderr(file),
            None => command.stderr(capture.stderr),
        };
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let child = command
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", program.display()));
        // The command held the pipe's write ends; only the child has them now.
        drop(command);
        let child = match child {
            Ok(child) => child,
            Err(e) => {
                capture.copier.abort();
                return Err(e);
            }
        };
        let Some(pid) = child.id() else {
            return Err("ended before its pid was read".into());
        };
        let group = ProcessGroup(pid);
        let watchdog = match Watchdog::spawn(group, setting.grace) {
            Ok(watchdog) => watchdog,
            Err(e) => {
                group.signal(Signal::Kill).await;
                return Err(format!("cannot start its watchdog: {e}"));
            }
        };
        Ok(AgentProcess {
            child,
            group,
            watchdog,
            copier: capture.copier,
            findings,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.group.0
    }

    /// Until the agent's first process ends. Cancel-safe.
    pub(crate) async fn wait(&mut self) -> Exit {
        match self.child.wait().await {
            Ok(status) => Exit(status),
            // Only if the child was already reaped, which this type never does twice.
            Err(_reaped) => Exit(ExitStatus::from_raw(0)),
        }
    }

    /// TERM to the group, then KILL if the first process has not ended
    /// within `grace`. Also says whether KILL was needed.
    pub(crate) async fn stop(&mut self, grace: Duration) -> (Exit, bool) {
        self.group.signal(Signal::Term).await;
        if let Ok(exit) = tokio::time::timeout(grace, self.wait()).await {
            return (exit, false);
        }
        self.group.signal(Signal::Kill).await;
        (self.wait().await, true)
    }

    /// After the first process ended: KILL what is left of its group (its
    /// children), end the watchdog, and let the log catch up. Gives what
    /// its launcher can tell about the run.
    pub(crate) async fn finish(self) -> Option<Box<dyn Findings>> {
        self.group.signal(Signal::Kill).await;
        self.watchdog.disarm().await;
        let mut copier = self.copier;
        if tokio::time::timeout(DRAIN, &mut copier).await.is_err() {
            // A process outside the group still holds the pipe.
            copier.abort();
        }
        self.findings
    }
}
