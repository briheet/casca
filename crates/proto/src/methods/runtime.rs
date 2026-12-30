//! `runtime@1`: the runtime is a participant (`hello` kind `runtime`, with a
//! runtime manifest) that starts and stops agent processes from their
//! manifests' `run`, enforces their `limits`, and reports what they use. It
//! publishes node `<runtime id>/self` with this interface; calls reach it
//! by node routing. Must not know how processes are run.

use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};

use super::Method;
use super::task::Usage;
use crate::manifest::Limits;
use crate::name::Name;
use crate::node::{Effect, NodeId, Spec};
use crate::text::Escaped;

/// Kinds of the events the runtime emits (`event.emit`).
pub const STARTED_EVENT: &str = "runtime.started";
pub const STOPPED_EVENT: &str = "runtime.stopped";
pub const USAGE_EVENT: &str = "runtime.usage";
/// A start failed, an agent exited without being asked, or a limit stopped
/// it. From a participant with a runtime manifest the core records it as
/// problem `agent.failed`, subject the agent's name.
pub const FAILED_EVENT: &str = "runtime.failed";
/// The sandbox refused something the participant tried (one per refusal
/// nono reported). From a participant with a runtime manifest the core
/// records it as problem `sandbox.denied`, subject the participant's name.
pub const DENIED_EVENT: &str = "runtime.denied";

#[derive(Debug)]
pub struct V1;

impl Spec for V1 {
    const NAME: &'static str = "runtime";
    const VERSION: u32 = 1;
    const METHODS: &'static [(&'static str, Effect)] = &[
        ("start", Effect::Act),
        ("stop", Effect::Act),
        ("list", Effect::Read),
    ];
}

#[derive(Debug)]
pub struct Start;
#[derive(Debug)]
pub struct Stop;
#[derive(Debug)]
pub struct List;

impl Method for Start {
    const NAME: &'static str = "runtime.start";
    type Params = StartParams;
    type Output = Running;
}

impl Method for Stop {
    const NAME: &'static str = "runtime.stop";
    type Params = StopParams;
    type Output = Running;
}

impl Method for List {
    const NAME: &'static str = "runtime.list";
    type Params = super::gui::Target;
    type Output = RunningResult;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartParams {
    /// The runtime's `self` node.
    pub node: NodeId,
    /// The manifest name of the agent or plugin to start; its manifest
    /// must have `run`.
    pub agent: Name,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopParams {
    pub node: NodeId,
    pub agent: Name,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Spawned; has not said `hello` yet.
    Starting,
    Running,
    Stopped,
    /// Exited on its own (crash or end).
    Exited,
    /// Could not start: spawn error, or no `hello` in time.
    Failed,
}

/// One agent process. Also the payload of the runtime's events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Running {
    pub agent: Name,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub wall_ms: u64,
    /// Summed over its tasks, from their `task.progress` and `task.result`.
    pub usage: Usage,
    pub limits: Limits,
    /// Why it stopped or exited (a limit, a stop call, the exit status).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunningResult {
    pub agents: Vec<Running>,
}

impl Display for Running {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let state = match self.state {
            RunState::Starting => "starting",
            RunState::Running => "running",
            RunState::Stopped => "stopped",
            RunState::Exited => "exited",
            RunState::Failed => "failed",
        };
        write!(f, "{} {state}", self.agent)?;
        if let Some(pid) = self.pid {
            write!(f, " pid {pid}")?;
        }
        write!(f, " {}s {} tok", self.wall_ms / 1000, self.usage.tokens())?;
        if !self.reason.is_empty() {
            write!(f, ": {}", Escaped(&self.reason))?;
        }
        Ok(())
    }
}
