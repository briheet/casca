//! The guard that ends an agent's process group if the runtime dies
//! without stopping it (`kill -9`, an abort). A small shell process, in its
//! own group, blocks reading a pipe that only the runtime holds open; when
//! the runtime goes away the pipe closes, and the guard sends TERM to the
//! agent's group, waits the grace period and sends KILL. Must not know
//! about agents or manifests.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, ChildStdin, Command};

use crate::group::{ProcessGroup, SHELL};

const SCRIPT: &str = r#"read -r _
kill -s TERM -- "-$1" 2>/dev/null || exit 0
sleep "$2"
kill -s KILL -- "-$1" 2>/dev/null
exit 0"#;

#[derive(Debug)]
pub(crate) struct Watchdog {
    child: Child,
    /// Closing it (by drop, or by the runtime's death) fires the guard.
    trigger: Option<ChildStdin>,
}

impl Watchdog {
    /// Guard `group`, waiting `grace` between TERM and KILL.
    pub(crate) fn spawn(group: ProcessGroup, grace: Duration) -> std::io::Result<Watchdog> {
        let mut child = Command::new(SHELL)
            .env_clear()
            .args(["-c", SCRIPT, "casca-watchdog"])
            .arg(group.0.to_string())
            .arg(grace.as_secs().max(1).to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let trigger = child.stdin.take();
        Ok(Watchdog { child, trigger })
    }

    /// The group has been ended by the runtime: end the guard without
    /// firing it.
    pub(crate) async fn disarm(mut self) {
        // It may have died already; then there is nothing to end.
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
        self.trigger.take();
    }

    /// Fire the guard as the runtime's death would.
    #[cfg(test)]
    pub(crate) fn fire(&mut self) {
        self.trigger.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::Signal;

    #[tokio::test]
    async fn a_closed_trigger_ends_the_group() {
        let mut agent = Command::new(SHELL)
            .args(["-c", "sleep 30 & sleep 30"])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let group = ProcessGroup(agent.id().unwrap());
        let mut watchdog = Watchdog::spawn(group, Duration::from_secs(1)).unwrap();
        watchdog.fire();
        let status = tokio::time::timeout(Duration::from_secs(5), agent.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(!status.success());
        // The background `sleep` got the same TERM. A process that has just
        // died is still signalled until it is reaped, so poll.
        let mut alive = true;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            alive = group.signal(Signal::Term).await;
            if !alive {
                break;
            }
        }
        assert!(!alive, "a process of the group survived");
        let _ = watchdog.child.wait().await;
    }

    #[tokio::test]
    async fn a_disarmed_guard_sends_nothing() {
        let mut agent = Command::new(SHELL)
            .args(["-c", "sleep 30"])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let group = ProcessGroup(agent.id().unwrap());
        Watchdog::spawn(group, Duration::from_secs(1))
            .unwrap()
            .disarm()
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(agent.try_wait().unwrap().is_none(), "agent was signalled");
        agent.kill().await.unwrap();
    }
}
