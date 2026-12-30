//! Feeds the spool into the history: reads new report lines, republishes
//! the tree when it changes, records each finished command as an event,
//! and drops sessions whose shell exited.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use casca_plugin::proto::methods::event::EmitParams;
use casca_plugin::proto::methods::terminal::Command;
use casca_plugin::{Changes, Emitter};
use serde_json::json;

use crate::alive::alive;
use crate::plugin::{Shell, cut};
use crate::report::{Identity, Report};
use crate::spool::Spool;

/// How often the spool is read.
pub const POLL: Duration = Duration::from_millis(100);
/// How often the shells are checked for having exited.
pub const LIVENESS: Duration = Duration::from_secs(1);
/// The event kind of a finished command.
pub const COMMAND_EVENT: &str = "shell.command";
/// Longest command in an event summary (the payload has it whole).
const SUMMARY_COMMAND_BYTES: usize = 160;

#[derive(Debug)]
pub struct Watcher {
    shell: Arc<Shell>,
    spool: Arc<Mutex<Spool>>,
    changes: Changes,
    emitter: Emitter,
}

impl Watcher {
    pub fn new(
        shell: Arc<Shell>,
        spool: Arc<Mutex<Spool>>,
        changes: Changes,
        emitter: Emitter,
    ) -> Watcher {
        Watcher {
            shell,
            spool,
            changes,
            emitter,
        }
    }

    /// Run until the task is dropped or reading the spool fails (its
    /// directory was removed).
    pub async fn run(mut self) -> std::io::Result<()> {
        let mut poll = tokio::time::interval(POLL);
        let mut liveness = tokio::time::interval(LIVENESS);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        liveness.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _tick = poll.tick() => self.read().await?,
                _tick = liveness.tick() => self.sweep().await,
            }
        }
    }

    /// Read new lines on a blocking thread and apply them.
    async fn read(&mut self) -> std::io::Result<()> {
        let spool = self.spool.clone();
        let read = tokio::task::spawn_blocking(move || {
            spool.lock().unwrap_or_else(PoisonError::into_inner).read()
        })
        .await
        .map_err(std::io::Error::other)?;
        let mut changed = false;
        let mut finished = Vec::new();
        for file in read? {
            for line in file.lines {
                // A line that is not a report, or names another shell's pid, is dropped.
                let Ok(report) = Report::parse(&line) else {
                    continue;
                };
                if report.who.pid != file.pid {
                    continue;
                }
                let applied = self.shell.history().apply(report);
                changed |= applied.changed;
                finished.extend(applied.finished);
            }
        }
        if changed {
            self.changes.notify();
        }
        for (who, command) in finished {
            // The log may be unreachable for a moment; a missed record is not retried.
            let _ = self.emitter.emit(&record(&who, &command)).await;
        }
        Ok(())
    }

    /// Drop sessions whose shell is gone, and their files.
    async fn sweep(&mut self) {
        let shells: Vec<(u32, String)> = self
            .shell
            .history()
            .sessions()
            .map(|s| (s.who.pid, s.who.shell.clone()))
            .collect();
        // If `pgrep` fails, nothing is dropped this time.
        let Ok(running) = alive(&shells).await else {
            return;
        };
        let gone: Vec<u32> = shells
            .iter()
            .map(|(pid, _)| *pid)
            .filter(|pid| !running.contains(pid))
            .collect();
        if gone.is_empty() {
            return;
        }
        for pid in &gone {
            self.shell.history().remove(*pid);
        }
        self.changes.notify();
        let spool = self.spool.clone();
        // Removing the files can wait; a failure leaves a file the next start reads.
        let _ = tokio::task::spawn_blocking(move || {
            let mut spool = spool.lock().unwrap_or_else(PoisonError::into_inner);
            for pid in gone {
                spool.forget(pid);
            }
        })
        .await;
    }
}

/// The compact log record of a finished command. Its outcome is the
/// shell's business: a failed command is a plain event, not a problem.
pub fn record(who: &Identity, command: &Command) -> EmitParams {
    let node = format!("{}/{}", crate::plugin::PLUGIN_ID, Shell::local_id(who.pid));
    let first_line = command.command.lines().next().unwrap_or_default();
    let summary = format!(
        "{}: exit {} in {} ms: {}",
        node,
        command.exit_code.unwrap_or_default(),
        command.duration_ms.unwrap_or_default(),
        cut(first_line, SUMMARY_COMMAND_BYTES)
    );
    EmitParams {
        kind: COMMAND_EVENT.into(),
        summary,
        payload: Some(json!({
            "node": node,
            "shell": who.shell,
            "pid": who.pid,
            "tty": who.tty,
            "command": command.command,
            "directory": command.directory,
            "exit_code": command.exit_code,
            "duration_ms": command.duration_ms,
            "started_ms": command.started_ms,
        })),
        trace_id: None,
        parent_id: None,
    }
}
