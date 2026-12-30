//! `agent@1`: how participants ask each other. A caller sends `agent.ask`
//! to the core, naming the agent (`to`) or what the request is about
//! (`about`); the core picks the agent (for `about`, the one whose manifest
//! owns the node's plugin), creates the task and delivers the ask to the
//! agent as `agent.ask` with `node` and `task` set. `agent.card` and
//! `agent.status` are routed to the agent's `self` node like any
//! node-addressed call. Must not know how agents are found (docs/agents.md).

use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};

use super::Method;
use super::debug::{Format, Rendered};
use super::task::{Budget, Request, State, Usage};
use crate::event::Filter;
use crate::manifest::ManifestKind;
use crate::message::RpcError;
use crate::name::Name;
use crate::node::{Effect, NodeId, Spec};
use crate::text::Escaped;

/// The local id of the node every agent publishes for itself.
pub const SELF_NODE: &str = "self";

/// The interface of an agent's `self` node.
#[derive(Debug)]
pub struct V1;

impl Spec for V1 {
    const NAME: &'static str = "agent";
    const VERSION: u32 = 1;
    const METHODS: &'static [(&'static str, Effect)] = &[
        ("ask", Effect::Act),
        ("card", Effect::Read),
        ("status", Effect::Read),
    ];
}

#[derive(Debug)]
pub struct Ask;
#[derive(Debug)]
pub struct List;
#[derive(Debug)]
pub struct Card;
#[derive(Debug)]
pub struct AgentStatus;

impl Method for Ask {
    const NAME: &'static str = "agent.ask";
    type Params = AskParams;
    type Output = AskResult;
}

impl Method for List {
    const NAME: &'static str = "agent.list";
    type Params = ListParams;
    type Output = Rendered<AgentsResult>;
}

impl Method for Card {
    const NAME: &'static str = "agent.card";
    type Params = super::gui::Target;
    type Output = CardResult;
}

impl Method for AgentStatus {
    const NAME: &'static str = "agent.status";
    type Params = super::gui::Target;
    type Output = StatusResult;
}

/// An ask as the caller sends it: exactly one of `to` and `about`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskParams {
    /// The agent's participant id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Name>,
    /// A node; the agent whose manifest owns its plugin gets the ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<NodeId>,
    pub request: Request,
    /// Only the person and the operator may set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    /// The task is `done` only if each check finds an event in its trace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub done_when: Vec<Filter>,
    /// The ask is delivered only once each check finds an event written
    /// after the ask.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub start_when: Vec<Filter>,
}

impl AskParams {
    pub fn validate(&self) -> Result<(), RpcError> {
        if self.to.is_some() == self.about.is_some() {
            return Err(RpcError::invalid_params(
                "give exactly one of `to` (an agent) and `about` (a node)",
            ));
        }
        self.request.validate()?;
        if let Some(budget) = &self.budget {
            budget.validate()?;
        }
        super::task::validate_checks(&self.done_when)?;
        super::task::validate_checks(&self.start_when)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskResult {
    pub task: NodeId,
    pub agent: Name,
    pub trace_id: String,
    pub state: State,
}

/// The ask as the core delivers it to the agent (method `agent.ask`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    /// The agent's `self` node.
    pub node: NodeId,
    pub task: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<NodeId>,
    pub request: Request,
    /// The whole budget, both fields set.
    pub budget: Budget,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub done_when: Vec<Filter>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListParams {
    #[serde(default)]
    pub format: Format,
}

/// An agent from a manifest, or connected without one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: Name,
    /// `None` for an agent without a manifest: it owns nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ManifestKind>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<Name>,
    /// Its actor while connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected: Option<String>,
    pub open_tasks: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentsResult {
    pub agents: Vec<AgentInfo>,
}

/// What the agent is for. Ownership, grants, knowledge and allowed methods
/// are not here: they are the manifests' (docs/agents.md, section 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardResult {
    pub role: String,
    /// Examples of what it can be asked.
    #[serde(default)]
    pub asks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusResult {
    pub open_tasks: usize,
    /// Over all tasks since the agent started.
    pub usage: Usage,
}

/// `agent.tmux agent owns tmux casca-agent#4 1 open "knows tmux"`
impl Display for AgentsResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.agents.is_empty() {
            f.write_str("no agents")?;
        }
        let mut newline = "";
        for a in &self.agents {
            let kind = a.kind.map_or("agent (no manifest)", ManifestKind::as_str);
            write!(f, "{newline}{} {kind}", a.name)?;
            if !a.owns.is_empty() {
                let owns: Vec<&str> = a.owns.iter().map(Name::as_str).collect();
                write!(f, " owns {}", owns.join(","))?;
            }
            match &a.connected {
                Some(actor) => write!(f, " {}", Escaped(actor))?,
                None => f.write_str(" not connected")?,
            }
            write!(f, " {} open", a.open_tasks)?;
            if !a.role.is_empty() {
                write!(f, " \"{}\"", Escaped(&a.role))?;
            }
            newline = "\n";
        }
        Ok(())
    }
}
