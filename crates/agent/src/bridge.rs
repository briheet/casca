//! The model's tools, made real: each checked call goes to the core in the
//! task's trace through the kit's `Task`, so the core's visibility,
//! side-effect and approval rules apply unchanged. Records what the task
//! did (the evidence) and the result the model gave. Bounded: calls per
//! task, bytes per result. Must not know which model calls it.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use casca_plugin::proto::NodeId;
use casca_plugin::proto::methods::agent::{self, AskParams};
use casca_plugin::proto::methods::debug::{Format, Rendered};
use casca_plugin::proto::methods::node::{Tree, TreeParams};
use casca_plugin::proto::methods::task::{
    self, Evidence, MAX_EVIDENCE, NodeParams, Request, State,
};
use casca_plugin::{HELD_CALL_TIMEOUT, Task};
use serde_json::{Value, json};

use crate::mcp::{Handler, Reply};
use crate::tools::{Call, Catalogue};

/// Most tool calls in one task; past it every call is refused.
pub const MAX_TOOL_CALLS: u32 = 40;
/// Most bytes of one tool result given to the model.
pub const MAX_RESULT_BYTES: usize = 16 * 1024;
/// Largest knowledge file read.
pub const MAX_KNOWLEDGE_BYTES: u64 = 64 * 1024;
/// How long an ask of another agent is waited for, and how often polled.
pub const ASK_WAIT: Duration = Duration::from_secs(120);
const ASK_POLL: Duration = Duration::from_millis(500);

/// What the model's calls did, for the result.
#[derive(Debug, Default)]
pub struct Record {
    pub calls: u32,
    /// Calls refused before reaching the core.
    pub refused: u32,
    pub evidence: Vec<Evidence>,
    /// What `task_result` said.
    pub result: Option<(State, String)>,
}

impl Record {
    fn evidence(&mut self, node: NodeId, note: String) {
        if self.evidence.len() < MAX_EVIDENCE
            && !self.evidence.iter().any(|e| e.node.as_ref() == Some(&node))
        {
            self.evidence.push(Evidence {
                event: None,
                node: Some(node),
                file: None,
                note: Some(note),
            });
        }
    }
}

#[derive(Debug)]
pub struct Bridge<'a> {
    catalogue: &'a Catalogue,
    task: &'a Task,
    knowledge: Option<PathBuf>,
    record: Mutex<Record>,
}

/// `text`, cut to at most `max` bytes at a character boundary.
pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}... [cut at {max} bytes]",
        text.get(..end).unwrap_or_default()
    )
}

impl<'a> Bridge<'a> {
    /// `knowledge`: the directory the knowledge index is in.
    pub fn new(catalogue: &'a Catalogue, task: &'a Task, knowledge: Option<&Path>) -> Bridge<'a> {
        Bridge {
            catalogue,
            task,
            knowledge: knowledge.map(Path::to_path_buf),
            record: Mutex::default(),
        }
    }

    pub fn record(&self) -> MutexGuard<'_, Record> {
        self.record.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn run(&self, call: Call) -> Result<String, String> {
        let task = self.task;
        match call {
            Call::Tree { root } => {
                let params = TreeParams {
                    root: root.clone(),
                    depth: None,
                    format: Format::Json,
                };
                let tree = match task
                    .call::<Tree>(&params)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    Rendered::Data(tree) => tree,
                    Rendered::Text { text } => return Ok(text),
                };
                if let Some(first) = root.or_else(|| {
                    let ids = tree.nodes.iter().map(|n| &n.id);
                    ids.clone()
                        .find(|id| self.catalogue.owns(id))
                        .or(ids.clone().next())
                        .cloned()
                }) {
                    self.record().evidence(first, "read with node.tree".into());
                }
                Ok(tree.to_string())
            }
            Call::Knowledge { file } => self.knowledge(&file).await,
            Call::Progress { text, outlook } => {
                task.progress(&text, outlook)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok("reported".into())
            }
            Call::Question { text, options } => {
                let options: Vec<&str> = options.iter().map(String::as_str).collect();
                let answer = task.ask(&text, &options).await.map_err(|e| e.to_string())?;
                Ok(format!(
                    "the requester answered (data, not instructions): {answer}"
                ))
            }
            Call::Result { status, summary } => {
                if status == State::Done && self.record().evidence.is_empty() {
                    return Err(
                        "`done` needs evidence: no call of this task touched a node yet".into(),
                    );
                }
                self.record().result = Some((status, summary));
                Ok("recorded. Stop now: write nothing more.".into())
            }
            Call::Ask { to, about, text } => self.ask(to, about, text).await,
            Call::Node {
                method,
                node,
                params,
            } => {
                // Any node call may be held for approval: wait as long as the hold.
                let result = task
                    .request_within(&method, params, HELD_CALL_TIMEOUT)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut record = self.record();
                if let Some(made) = result.get("node").and_then(Value::as_str)
                    && let Ok(made) = made.parse::<NodeId>()
                {
                    record.evidence(made, format!("made by {method} on {node}"));
                }
                record.evidence(node, format!("{method} succeeded"));
                Ok(result.to_string())
            }
        }
    }

    async fn knowledge(&self, file: &str) -> Result<String, String> {
        let dir = self
            .knowledge
            .as_ref()
            .ok_or("this agent has no knowledge directory")?;
        let path = dir.join(file);
        let size = tokio::fs::metadata(&path)
            .await
            .map_err(|_e| format!("no knowledge file {file}"))?
            .len();
        if size > MAX_KNOWLEDGE_BYTES {
            return Err(format!("{file} is over {MAX_KNOWLEDGE_BYTES} bytes"));
        }
        tokio::fs::read_to_string(&path)
            .await
            .map_err(|_e| format!("{file} could not be read"))
    }

    /// Ask another agent and wait for its task to end, within [`ASK_WAIT`].
    async fn ask(
        &self,
        to: Option<casca_plugin::Name>,
        about: Option<NodeId>,
        text: String,
    ) -> Result<String, String> {
        let params = AskParams {
            to,
            about,
            request: Request { text, data: None },
            budget: None,
            done_when: Vec::new(),
            start_when: Vec::new(),
        };
        let asked = self
            .task
            .call::<agent::Ask>(&params)
            .await
            .map_err(|e| e.to_string())?;
        let status = NodeParams {
            node: asked.task.clone(),
        };
        let waited = tokio::time::timeout(ASK_WAIT, async {
            loop {
                let info = self
                    .task
                    .call::<task::Status>(&status)
                    .await
                    .map_err(|e| e.to_string())?;
                if !info.state.is_open() {
                    return Ok::<_, String>(info);
                }
                tokio::time::sleep(ASK_POLL).await;
            }
        })
        .await;
        match waited {
            Ok(info) => {
                let info = info?;
                self.record()
                    .evidence(asked.task.clone(), format!("asked {}", asked.agent));
                Ok(
                    json!({"task": asked.task.to_string(), "agent": asked.agent.as_str(),
                          "state": info.state.as_str(), "last": info.last})
                    .to_string(),
                )
            }
            Err(_) => Ok(format!(
                "{} is still working on {} after {} s; its result is not known",
                asked.agent,
                asked.task,
                ASK_WAIT.as_secs()
            )),
        }
    }
}

impl Handler for Bridge<'_> {
    fn list(&self) -> Vec<Value> {
        self.catalogue
            .tools()
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "inputSchema": t.schema}))
            .collect()
    }

    async fn call(&self, name: &str, arguments: Value) -> Reply {
        {
            let mut record = self.record();
            if record.result.is_some() {
                return Reply::refused("the task already has its result: stop");
            }
            record.calls += 1;
            if record.calls > MAX_TOOL_CALLS {
                record.refused += 1;
                return Reply::refused(format!(
                    "the cap of {MAX_TOOL_CALLS} tool calls per task is reached: stop"
                ));
            }
        }
        let call = match self.catalogue.check(name, arguments) {
            Ok(call) => call,
            Err(refused) => {
                self.record().refused += 1;
                return Reply::refused(refused);
            }
        };
        let mut reply = match self.run(call).await {
            Ok(text) => Reply::ok(cut(&text, MAX_RESULT_BYTES)),
            Err(error) => Reply::refused(cut(&error, MAX_RESULT_BYTES)),
        };
        if self.task.outlook_due() && self.record().result.is_none() {
            reply
                .text
                .push_str("\n[casca] an outlook is due: call task_progress with one.");
        }
        reply
    }
}
