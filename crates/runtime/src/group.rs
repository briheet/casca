//! Signals to a whole process group. Sent by `/bin/sh`'s `kill` builtin:
//! the workspace denies `unsafe` and has no crate for `kill(2)`, and the
//! standard library only kills one process. Must not know about agents.

use std::process::Stdio;

use tokio::process::Command;

/// The shell that sends the signals; present on every Unix.
pub(crate) const SHELL: &str = "/bin/sh";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signal {
    /// Asks the processes to end.
    Term,
    Kill,
}

impl Signal {
    fn as_str(self) -> &'static str {
        match self {
            Signal::Term => "TERM",
            Signal::Kill => "KILL",
        }
    }
}

/// A process group, by its id (the pid of its first process).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcessGroup(pub(crate) u32);

impl ProcessGroup {
    /// Send `signal` to every process of the group. `true` if at least one
    /// process received it.
    pub(crate) async fn signal(self, signal: Signal) -> bool {
        Command::new(SHELL)
            .env_clear()
            .args(["-c", r#"kill -s "$1" -- "-$2" 2>/dev/null"#, "casca-kill"])
            .arg(signal.as_str())
            .arg(self.0.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    }
}
