//! `task@1` and the task exchange. A task is what an `agent.ask` becomes:
//! the core keeps it, publishes it as node `task/<n>` and writes every step
//! as a `task.*` event in the requester's trace. The requester (and the
//! person or the operator) reads and steers it through the node's methods;
//! the agent doing it reports through `task.progress`, `task.question` and
//! `task.result`, and is told of answers and of the end by notifications.
//! Must not know how tasks are stored or routed (docs/agents.md).

use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Method;
use super::debug::Format;
use crate::event::Filter;
use crate::message::RpcError;
use crate::name::Name;
use crate::node::{Effect, NodeId, Spec};
use crate::text::Escaped;

/// The plugin id of task nodes; no participant may use it.
pub const TASK_PLUGIN: &str = "task";
/// Longest request, question and answer text.
pub const MAX_TEXT_BYTES: usize = 4096;
/// Longest progress text, result summary and cancel reason.
pub const MAX_SUMMARY_BYTES: usize = 1000;
/// Largest `request.data`, as JSON.
pub const MAX_DATA_BYTES: usize = 16 * 1024;
/// Most options of a question, evidence items of a result, and checks in
/// `done_when` or `start_when`.
pub const MAX_OPTIONS: usize = 8;
pub const MAX_EVIDENCE: usize = 16;
pub const MAX_CHECKS: usize = 8;
/// Longest option and evidence string.
pub const MAX_ITEM_BYTES: usize = 200;
/// Bounds of a task deadline, and the deadline of a task the person or the
/// operator gave none.
pub const MIN_DEADLINE_MS: u64 = 500;
pub const MAX_DEADLINE_MS: u64 = 24 * 60 * 60 * 1000;
pub const DEFAULT_DEADLINE_MS: u64 = 10 * 60 * 1000;
/// Most tokens one task may be given, and what a task gets that has no
/// token budget from the person, the operator or a parent task.
pub const MAX_TOKENS: u64 = 100_000_000;
pub const DEFAULT_TOKENS: u64 = 1_000_000;

/// Notification to the agent: the requester answered a question.
pub const ANSWERED_NOTIFICATION: &str = "task.answered";
/// Notification to the agent: the task ended without its result (cancelled,
/// out of budget); stop working on it.
pub const ENDED_NOTIFICATION: &str = "task.ended";

/// The interface of every task node.
#[derive(Debug)]
pub struct V1;

impl Spec for V1 {
    const NAME: &'static str = "task";
    const VERSION: u32 = 1;
    const METHODS: &'static [(&'static str, Effect)] = &[
        ("status", Effect::Read),
        ("answer", Effect::Act),
        ("cancel", Effect::Act),
        ("budget", Effect::Act),
    ];
}

/// Where a task is. `pending`, `waiting`, `working` and `needs_answer` are
/// open; the rest are ends, reached exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Sent to the agent, which has not accepted it yet.
    Pending,
    /// Held until its `start_when` checks hold.
    Waiting,
    Working,
    NeedsAnswer,
    Done,
    Failed,
    /// The agent says it cannot reach the goal.
    CannotReach,
    Cancelled,
    /// The deadline passed or the tokens ran out.
    OutOfBudget,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Waiting => "waiting",
            State::Working => "working",
            State::NeedsAnswer => "needs_answer",
            State::Done => "done",
            State::Failed => "failed",
            State::CannotReach => "cannot_reach",
            State::Cancelled => "cancelled",
            State::OutOfBudget => "out_of_budget",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(
            self,
            State::Pending | State::Waiting | State::Working | State::NeedsAnswer
        )
    }
}

impl Display for State {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The agent's honest view of whether the task will be done in budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outlook {
    OnTrack,
    AtRisk,
    CannotReach,
}

impl Outlook {
    pub fn as_str(self) -> &'static str {
        match self {
            Outlook::OnTrack => "on_track",
            Outlook::AtRisk => "at_risk",
            Outlook::CannotReach => "cannot_reach",
        }
    }
}

/// What is asked: words, and optional data (ids, paths) the agent may use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Time and tokens. On an ask, absent fields take what is left of the
/// parent task, or the defaults; on `task.budget`, what to add.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

/// What the agent has used so far, cumulative over the task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default)]
    pub cached: u64,
    #[serde(default)]
    pub context_used: u64,
    #[serde(default)]
    pub context_limit: u64,
    #[serde(default)]
    pub cost_usd: f64,
    /// Fields the agent could not know (its model CLI did not report
    /// them): their zeros mean "unknown", not "none".
    #[serde(default, skip_serializing_if = "Unknown::is_none")]
    pub unknown: Unknown,
}

/// Which `Usage` fields are unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unknown {
    /// `tokens_in` and `tokens_out`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tokens: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cached: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cost: bool,
    /// `context_used` and `context_limit`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context: bool,
}

impl Unknown {
    pub fn is_none(&self) -> bool {
        *self == Unknown::default()
    }

    /// Unknown in either: what a sum of the two cannot know.
    #[must_use]
    pub fn either(self, other: Unknown) -> Unknown {
        Unknown {
            tokens: self.tokens || other.tokens,
            cached: self.cached || other.cached,
            cost: self.cost || other.cost,
            context: self.context || other.context,
        }
    }
}

impl Usage {
    /// The tokens a budget counts: in plus out.
    pub fn tokens(&self) -> u64 {
        self.tokens_in.saturating_add(self.tokens_out)
    }
}

/// Something others can check: an event, a node, a file. At least one of
/// the three is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A task with an open question: what the requester is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// One task as the core keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub node: NodeId,
    pub state: State,
    /// The participant id of the agent doing it.
    pub agent: Name,
    /// The actor that asked, and the one at the start of the chain.
    pub asked_by: String,
    #[serde(rename = "for")]
    pub on_behalf_of: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<NodeId>,
    /// The request text, cut to 200 bytes.
    pub text: String,
    pub trace_id: String,
    pub age_ms: u64,
    /// The whole budget, as extended.
    pub budget: Budget,
    pub usage: Usage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outlook: Option<Outlook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Question>,
    /// The last progress text, or for an ended task its summary or reason.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last: String,
}

#[derive(Debug)]
pub struct Status;
#[derive(Debug)]
pub struct List;
#[derive(Debug)]
pub struct Answer;
#[derive(Debug)]
pub struct Cancel;
#[derive(Debug)]
pub struct Extend;
#[derive(Debug)]
pub struct Progress;
#[derive(Debug)]
pub struct Ask;
#[derive(Debug)]
pub struct Finish;

impl Method for Status {
    const NAME: &'static str = "task.status";
    type Params = NodeParams;
    type Output = TaskInfo;
}

impl Method for List {
    const NAME: &'static str = "task.list";
    type Params = ListParams;
    type Output = super::debug::Rendered<TasksResult>;
}

impl Method for Answer {
    const NAME: &'static str = "task.answer";
    type Params = AnswerParams;
    type Output = ();
}

impl Method for Cancel {
    const NAME: &'static str = "task.cancel";
    type Params = CancelParams;
    type Output = ();
}

impl Method for Extend {
    const NAME: &'static str = "task.budget";
    type Params = ExtendParams;
    type Output = TaskInfo;
}

impl Method for Progress {
    const NAME: &'static str = "task.progress";
    type Params = ProgressParams;
    type Output = ();
}

impl Method for Ask {
    const NAME: &'static str = "task.question";
    type Params = QuestionParams;
    type Output = Asked;
}

impl Method for Finish {
    const NAME: &'static str = "task.result";
    type Params = ResultParams;
    type Output = ();
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeParams {
    pub node: NodeId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListParams {
    /// Ended tasks too (the newest kept ones), not only open ones.
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub format: Format,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TasksResult {
    /// Newest first.
    pub tasks: Vec<TaskInfo>,
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerParams {
    pub node: NodeId,
    pub question: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelParams {
    pub node: NodeId,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendParams {
    pub node: NodeId,
    pub add: Budget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressParams {
    pub task: NodeId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outlook: Option<Outlook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionParams {
    pub task: NodeId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub question: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultParams {
    pub task: NodeId,
    /// `done`, `failed` or `cannot_reach`.
    pub status: State,
    pub summary: String,
    /// Required with `done`.
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub usage: Usage,
}

/// The params of [`ANSWERED_NOTIFICATION`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    pub task: NodeId,
    pub question: u32,
    pub text: String,
}

/// The params of [`ENDED_NOTIFICATION`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub task: NodeId,
    pub state: State,
    pub reason: String,
}

/// Whether `text` is 1 to `max` bytes. Newlines are allowed; every place
/// that shows the text escapes it.
fn bounded(what: &str, text: &str, max: usize) -> Result<(), RpcError> {
    if text.is_empty() || text.len() > max {
        return Err(RpcError::invalid_params(format!(
            "{what} must be 1-{max} bytes"
        )));
    }
    Ok(())
}

fn items(what: &str, items: &[String], max: usize) -> Result<(), RpcError> {
    if items.len() > max || items.iter().any(|i| i.len() > MAX_ITEM_BYTES) {
        return Err(RpcError::invalid_params(format!(
            "at most {max} {what} of at most {MAX_ITEM_BYTES} bytes"
        )));
    }
    Ok(())
}

impl Request {
    pub fn validate(&self) -> Result<(), RpcError> {
        bounded("request.text", &self.text, MAX_TEXT_BYTES)?;
        let data = self
            .data
            .as_ref()
            .map_or(0, |d| serde_json::to_vec(d).map_or(usize::MAX, |j| j.len()));
        if data > MAX_DATA_BYTES {
            return Err(RpcError::invalid_params(format!(
                "request.data over {MAX_DATA_BYTES} bytes"
            )));
        }
        Ok(())
    }
}

impl Budget {
    /// Within the caps; a deadline of at least [`MIN_DEADLINE_MS`].
    pub fn validate(&self) -> Result<(), RpcError> {
        if self
            .deadline_ms
            .is_some_and(|d| !(MIN_DEADLINE_MS..=MAX_DEADLINE_MS).contains(&d))
        {
            return Err(RpcError::invalid_params(format!(
                "deadline_ms must be {MIN_DEADLINE_MS}-{MAX_DEADLINE_MS}"
            )));
        }
        if self.tokens.is_some_and(|t| t == 0 || t > MAX_TOKENS) {
            return Err(RpcError::invalid_params(format!(
                "tokens must be 1-{MAX_TOKENS}"
            )));
        }
        Ok(())
    }
}

/// `done_when` and `start_when`: event checks the core evaluates with a
/// store query, never a model.
pub fn validate_checks(checks: &[Filter]) -> Result<(), RpcError> {
    if checks.len() > MAX_CHECKS || checks.iter().any(|c| c.kind_prefix.is_none()) {
        return Err(RpcError::invalid_params(format!(
            "at most {MAX_CHECKS} checks, each with a kind_prefix"
        )));
    }
    Ok(())
}

impl ProgressParams {
    pub fn validate(&self) -> Result<(), RpcError> {
        bounded("text", &self.text, MAX_SUMMARY_BYTES)
    }
}

impl QuestionParams {
    pub fn validate(&self) -> Result<(), RpcError> {
        bounded("text", &self.text, MAX_TEXT_BYTES)?;
        items("options", &self.options, MAX_OPTIONS)
    }
}

impl AnswerParams {
    pub fn validate(&self) -> Result<(), RpcError> {
        bounded("text", &self.text, MAX_TEXT_BYTES)
    }
}

impl CancelParams {
    pub fn validate(&self) -> Result<(), RpcError> {
        if self.reason.len() > MAX_SUMMARY_BYTES {
            return Err(RpcError::invalid_params(format!(
                "reason over {MAX_SUMMARY_BYTES} bytes"
            )));
        }
        Ok(())
    }
}

impl ResultParams {
    /// An end the agent may report, a bounded summary, and evidence with
    /// every `done`.
    pub fn validate(&self) -> Result<(), RpcError> {
        if !matches!(
            self.status,
            State::Done | State::Failed | State::CannotReach
        ) {
            return Err(RpcError::invalid_params(
                "status must be done, failed or cannot_reach",
            ));
        }
        bounded("summary", &self.summary, MAX_SUMMARY_BYTES)?;
        if self.evidence.len() > MAX_EVIDENCE {
            return Err(RpcError::invalid_params(format!(
                "at most {MAX_EVIDENCE} evidence items"
            )));
        }
        for e in &self.evidence {
            let long = |s: &Option<String>| s.as_ref().is_some_and(|s| s.len() > MAX_ITEM_BYTES);
            if (e.event.is_none() && e.node.is_none() && e.file.is_none())
                || long(&e.file)
                || long(&e.note)
            {
                return Err(RpcError::invalid_params(format!(
                    "evidence names an event, a node or a file; strings at most {MAX_ITEM_BYTES} bytes"
                )));
            }
        }
        if self.status == State::Done && self.evidence.is_empty() {
            return Err(RpcError::invalid_params(
                "a done result needs evidence: an event, node or file others can check",
            ));
        }
        Ok(())
    }
}

/// `task/3 working agent.tmux for casca#2 4s/2m 120/5000 tok on_track "text"`
impl Display for TaskInfo {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let secs = |ms: u64| ms.div_ceil(1000);
        write!(
            f,
            "{} {} {} for {} {}s",
            self.node,
            self.state,
            self.agent,
            Escaped(&self.on_behalf_of),
            secs(self.age_ms)
        )?;
        if let Some(deadline) = self.budget.deadline_ms {
            write!(f, "/{}s", secs(deadline))?;
        }
        write!(f, " {}", self.usage.tokens())?;
        if let Some(tokens) = self.budget.tokens {
            write!(f, "/{tokens}")?;
        }
        f.write_str(" tok")?;
        if let Some(outlook) = self.outlook {
            write!(f, " {}", outlook.as_str())?;
        }
        write!(f, " \"{}\"", Escaped(&self.text))?;
        if let Some(q) = &self.question {
            write!(f, "\n  question {}: {}", q.id, Escaped(&q.text))?;
            if !q.options.is_empty() {
                let options: Vec<String> =
                    q.options.iter().map(|o| Escaped(o).to_string()).collect();
                write!(f, " [{}]", options.join(" | "))?;
            }
        }
        if !self.last.is_empty() {
            write!(f, "\n  {}", Escaped(&self.last))?;
        }
        Ok(())
    }
}

impl Display for TasksResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.tasks.is_empty() {
            f.write_str("no tasks")?;
        }
        let mut newline = "";
        for task in &self.tasks {
            write!(f, "{newline}{task}")?;
            newline = "\n";
        }
        if self.more {
            f.write_str("\n... more tasks")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn results_need_evidence_and_bounded_text() {
        let result = |status: &str, evidence: Value| {
            serde_json::from_value::<ResultParams>(json!({
                "task": "task/1", "status": status, "summary": "s", "evidence": evidence}))
            .unwrap()
            .validate()
        };
        assert!(result("done", json!([{"event": 4}])).is_ok());
        assert!(result("failed", json!([])).is_ok());
        assert!(result("done", json!([])).is_err());
        assert!(result("done", json!([{"note": "trust me"}])).is_err());
        assert!(result("cancelled", json!([])).is_err());
        let budget = |b: Value| serde_json::from_value::<Budget>(b).unwrap().validate();
        assert!(budget(json!({"deadline_ms": 1000, "tokens": 5})).is_ok());
        assert!(budget(json!({"deadline_ms": 10})).is_err());
        assert!(budget(json!({"tokens": 0})).is_err());
        assert_eq!(
            serde_json::to_value(State::NeedsAnswer).unwrap(),
            json!("needs_answer")
        );
    }
}
