//! The seam between a participant's manifest and the process that runs:
//! which program, arguments, extra environment and working directory a
//! manifest becomes, under which launcher, and what the launcher can say
//! afterwards about what it refused. Must not know about process groups,
//! output capture, limits or the protocol.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::Command;

use casca_proto::Name;
use casca_proto::manifest::{Manifest, Run};

use crate::process::WORK_DIR;

/// What a launcher is given: the participant's manifest and `run`, and
/// where the casca home and its socket are.
#[derive(Debug, Clone)]
pub struct Start {
    pub name: Name,
    pub manifest: Manifest,
    pub run: Run,
    pub home: PathBuf,
    pub socket: PathBuf,
}

/// Which launcher started a process, for the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launcher {
    /// The plain executable, unconfined.
    Direct,
    /// Inside the nono sandbox, with a policy generated from the manifest.
    Nono,
}

impl Launcher {
    pub fn as_str(self) -> &'static str {
        match self {
            Launcher::Direct => "direct",
            Launcher::Nono => "nono",
        }
    }
}

/// One access the sandbox refused, as its launcher reported it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Denial {
    /// `read`, `write`, `connect`, `exec`, ... as the launcher names it.
    pub access: String,
    /// The path, socket or `host:port`.
    pub target: String,
}

impl fmt::Display for Denial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} of {}", self.access, self.target)
    }
}

/// What a launcher can tell after its process ended. Called once, on a
/// blocking thread: it may read files.
pub trait Findings: Send + Sync + fmt::Debug {
    fn denials(&self) -> Vec<Denial>;
}

/// A process ready to be spawned. The runtime clears the environment, sets
/// `env`, then `CASCA_SOCKET` and `CASCA_AGENT`, the working directory, a
/// new process group and the output.
#[derive(Debug)]
pub struct Prepared {
    pub command: Command,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: PathBuf,
    pub launcher: Launcher,
    /// The policy file the sandbox enforces; `None` when unconfined.
    pub policy: Option<PathBuf>,
    /// Where the launcher's own standard error goes, apart from the
    /// participant's output; `None`: into the participant's log.
    pub stderr: Option<PathBuf>,
    pub findings: Option<Box<dyn Findings>>,
    /// One line for the `runtime.started` event: why this launcher.
    pub note: String,
}

/// How a manifest becomes a process. `prepare` may block (files, `PATH`
/// lookups); the runtime calls it on a blocking thread. An error is one
/// line, for the `runtime.failed` event.
///
/// Implementations: [`Direct`], the sandbox (`Nono`), and the choice
/// between them (`Choice`).
pub trait Launch: Send + Sync + fmt::Debug {
    fn prepare(&self, start: &Start) -> Result<Prepared, String>;
}

/// The plain executable with its arguments, in `<home>/runtime`, with no
/// environment beyond what the runtime sets.
#[derive(Debug, Clone, Copy, Default)]
pub struct Direct;

impl Direct {
    /// `run` as it is, in `cwd`.
    pub(crate) fn prepared(run: &Run, cwd: PathBuf, note: String) -> Prepared {
        let mut command = Command::new(&run.command);
        command.args(&run.args);
        Prepared {
            command,
            env: Vec::new(),
            cwd,
            launcher: Launcher::Direct,
            policy: None,
            stderr: None,
            findings: None,
            note,
        }
    }
}

impl Launch for Direct {
    fn prepare(&self, start: &Start) -> Result<Prepared, String> {
        Ok(Self::prepared(
            &start.run,
            start.home.join(WORK_DIR),
            "unconfined: the runtime was built with the direct launcher".into(),
        ))
    }
}
