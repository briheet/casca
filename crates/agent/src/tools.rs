//! The tools a model is given: the casca methods its manifest allows and
//! nothing else, in a stable order, and the check of each call against
//! them before anything is sent. Must not know how calls reach the core
//! (`bridge`) or how tools are offered to a model (`mcp`).

use casca_plugin::Name;
use casca_plugin::proto::NodeId;
use casca_plugin::proto::methods::task::{MAX_OPTIONS, Outlook, State};
use serde_json::{Value, json};

/// A node-addressed method a manifest may allow: its name, what it does,
/// and its arguments besides `node` (JSON Schema properties, required).
struct Known {
    method: &'static str,
    about: &'static str,
    properties: fn() -> Value,
    required: &'static [&'static str],
}

const KNOWN: &[Known] = &[
    Known {
        method: "gui.focus",
        about: "Bring the node's window, tab or terminal to the front.",
        properties: || json!({}),
        required: &[],
    },
    Known {
        method: "gui.invoke",
        about: "Run one of the app's named actions on the node (the index lists them).",
        properties: || json!({"action": {"type": "string"}}),
        required: &["action"],
    },
    Known {
        method: "gui.close",
        about: "Close the node. No confirmation.",
        properties: || json!({}),
        required: &[],
    },
    Known {
        method: "terminal.open",
        about: "Open a terminal next to the node (a window or a terminal); returns the new node.",
        properties: || {
            json!({"place": {"type": "string", "enum": ["window", "tab", "split"]},
                   "directory": {"type": "string"}, "command": {"type": "string"}})
        },
        required: &[],
    },
    Known {
        method: "terminal.send_text",
        about: "Paste text into the terminal (no key events).",
        properties: || json!({"text": {"type": "string"}}),
        required: &["text"],
    },
    Known {
        method: "terminal.send_keys",
        about: "Send key events such as `enter` or `ctrl-c`.",
        properties: || json!({"keys": {"type": "array", "items": {"type": "string"}}}),
        required: &["keys"],
    },
    Known {
        method: "terminal.commands",
        about: "Commands that ran in the terminal, newest first.",
        properties: || {
            json!({"limit": {"type": "integer"}, "failed": {"type": "boolean"},
                   "since_ms": {"type": "integer"}})
        },
        required: &[],
    },
    Known {
        method: "terminal.output",
        about: "Output of one command, or of the screen.",
        properties: || {
            json!({"command": {"type": "integer"}, "start": {"type": "integer"},
                   "max_bytes": {"type": "integer"}})
        },
        required: &[],
    },
    Known {
        method: "terminal.search",
        about: "Search the terminal's output.",
        properties: || json!({"text": {"type": "string"}, "limit": {"type": "integer"}}),
        required: &["text"],
    },
];

/// What a tool does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `node.tree`, within what the core lets the agent see.
    Tree,
    /// `task.progress` with an outlook.
    Progress,
    /// `task.question` to the requester, waiting for the answer.
    Question,
    /// `task.result`: ends the session.
    Result,
    /// One file of the agent's knowledge directory.
    Knowledge,
    /// `agent.ask` another agent.
    Ask,
    /// A node-addressed method on a node of a plugin the agent owns.
    Node(String),
}

#[derive(Debug, Clone)]
pub struct Tool {
    /// The method with `.` as `_`: `terminal_open`.
    pub name: String,
    pub action: Action,
    pub description: String,
    /// JSON Schema of the arguments.
    pub schema: Value,
}

/// A checked call, ready to be made.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Tree {
        root: Option<NodeId>,
    },
    Progress {
        text: String,
        outlook: Outlook,
    },
    Question {
        text: String,
        options: Vec<String>,
    },
    Result {
        status: State,
        summary: String,
    },
    Knowledge {
        file: String,
    },
    Ask {
        to: Option<Name>,
        about: Option<NodeId>,
        text: String,
    },
    Node {
        method: String,
        node: NodeId,
        /// The arguments, `node` included: the method's params.
        params: Value,
    },
}

/// The tools of one agent.
#[derive(Debug, Clone)]
pub struct Catalogue {
    tools: Vec<Tool>,
    owns: Vec<Name>,
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required,
           "additionalProperties": false})
}

fn node_property(mut properties: Value) -> Value {
    if let Value::Object(map) = &mut properties {
        map.insert(
            "node".into(),
            json!({"type": "string", "description": "a node id, `plugin/local`"}),
        );
    }
    properties
}

impl Catalogue {
    /// The tools for an agent whose manifest allows `methods` and that
    /// owns `owns`. Task tools are always there; `agent.ask` and node
    /// methods only when allowed. Patterns naming unknown methods (vendor
    /// `x-*` ones) give no tool: they are returned so they can be reported.
    pub fn new(methods: &[String], owns: &[Name]) -> (Catalogue, Vec<String>) {
        let allowed = |method: &str| {
            methods
                .iter()
                .any(|pattern| match pattern.strip_suffix(".*") {
                    Some(interface) => method.split_once('.').is_some_and(|(i, _)| i == interface),
                    None => pattern == method,
                })
        };
        let mut tools = vec![
            Tool {
                name: "node_tree".into(),
                action: Action::Tree,
                description: "The casca node tree you may see, from `root` if given.".into(),
                schema: schema(json!({"root": {"type": "string"}}), &[]),
            },
            Tool {
                name: "knowledge_read".into(),
                action: Action::Knowledge,
                description: "Read one file of your knowledge directory, by the name the index gives (`actions.md`).".into(),
                schema: schema(json!({"file": {"type": "string"}}), &["file"]),
            },
            Tool {
                name: "task_progress".into(),
                action: Action::Progress,
                description: "Report progress with an honest outlook.".into(),
                schema: schema(
                    json!({"text": {"type": "string"},
                           "outlook": {"type": "string", "enum": ["on_track", "at_risk", "cannot_reach"]}}),
                    &["text", "outlook"],
                ),
            },
            Tool {
                name: "task_question".into(),
                action: Action::Question,
                description: "Ask the requester a question and wait for the answer.".into(),
                schema: schema(
                    json!({"text": {"type": "string"},
                           "options": {"type": "array", "items": {"type": "string"}}}),
                    &["text"],
                ),
            },
            Tool {
                name: "task_result".into(),
                action: Action::Result,
                description: "End the task: `done` (the calls you made are the evidence), `failed` or `cannot_reach`, with a one-paragraph summary. Call it exactly once, last.".into(),
                schema: schema(
                    json!({"status": {"type": "string", "enum": ["done", "failed", "cannot_reach"]},
                           "summary": {"type": "string"}}),
                    &["status", "summary"],
                ),
            },
        ];
        if allowed("agent.ask") {
            tools.push(Tool {
                name: "agent_ask".into(),
                action: Action::Ask,
                description: "Ask another agent, by name (`to`) or by the node it is about (`about`); returns its task.".into(),
                schema: schema(
                    json!({"to": {"type": "string"}, "about": {"type": "string"},
                           "text": {"type": "string"}}),
                    &["text"],
                ),
            });
        }
        for known in KNOWN.iter().filter(|k| allowed(k.method)) {
            let mut required = vec!["node"];
            required.extend(known.required);
            tools.push(Tool {
                name: known.method.replace('.', "_"),
                action: Action::Node(known.method.into()),
                description: known.about.into(),
                schema: schema(node_property((known.properties)()), &required),
            });
        }
        // A vendor method named exactly becomes a tool whose arguments the
        // plugin checks; a vendor wildcard cannot be listed.
        let mut unknown = Vec::new();
        for pattern in methods {
            let standard = ["gui", "terminal", "agent"]
                .iter()
                .any(|i| pattern.split_once('.').is_some_and(|(p, _)| p == *i));
            if standard {
                continue;
            }
            if pattern.starts_with("x-") && !pattern.ends_with(".*") {
                let mut schema = schema(node_property(json!({})), &["node"]);
                if let Some(map) = schema.as_object_mut() {
                    map.insert("additionalProperties".into(), Value::Bool(true));
                }
                tools.push(Tool {
                    name: pattern.replace('.', "_"),
                    action: Action::Node(pattern.clone()),
                    description: format!("`{pattern}` on a node (the index says what it takes)."),
                    schema,
                });
            } else {
                unknown.push(pattern.clone());
            }
        }
        let catalogue = Catalogue {
            tools,
            owns: owns.to_vec(),
        };
        (catalogue, unknown)
    }

    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    /// Whether `node` belongs to a plugin the agent owns.
    pub fn owns(&self, node: &NodeId) -> bool {
        self.owns.contains(&node.plugin)
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.iter().map(|t| t.name.clone()).collect()
    }

    /// Check a call against the tools before anything is sent: the tool
    /// must be listed, its arguments must have the right shape, and a node
    /// method must name a node of a plugin the agent owns.
    pub fn check(&self, name: &str, arguments: Value) -> Result<Call, String> {
        let tool = self
            .tools
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| format!("no tool `{name}`: you may use only the listed tools"))?;
        let Value::Object(args) = arguments else {
            return Err("arguments must be an object".into());
        };
        let text = |key: &str| -> Result<String, String> {
            match args.get(key) {
                Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
                _ => Err(format!("`{key}` must be a non-empty string")),
            }
        };
        let node = |key: &str| -> Result<Option<NodeId>, String> {
            match args.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => s
                    .parse::<NodeId>()
                    .map(Some)
                    .map_err(|_e| format!("`{key}` is not a node id `plugin/local`")),
                Some(_) => Err(format!("`{key}` must be a string")),
            }
        };
        match &tool.action {
            Action::Tree => Ok(Call::Tree {
                root: node("root")?,
            }),
            Action::Knowledge => {
                let file = text("file")?;
                let plain = !file.starts_with('.')
                    && file
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
                if !plain {
                    return Err("give a file name from the index, without directories".into());
                }
                Ok(Call::Knowledge { file })
            }
            Action::Progress => Ok(Call::Progress {
                text: text("text")?,
                outlook: serde_json::from_value(args.get("outlook").cloned().unwrap_or_default())
                    .map_err(|_e| "`outlook` must be on_track, at_risk or cannot_reach")?,
            }),
            Action::Question => {
                let options = match args.get("options") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(o) => serde_json::from_value::<Vec<String>>(o.clone())
                        .ok()
                        .filter(|o| o.len() <= MAX_OPTIONS)
                        .ok_or_else(|| format!("`options`: at most {MAX_OPTIONS} strings"))?,
                };
                Ok(Call::Question {
                    text: text("text")?,
                    options,
                })
            }
            Action::Result => {
                let status = match args.get("status").and_then(Value::as_str) {
                    Some("done") => State::Done,
                    Some("failed") => State::Failed,
                    Some("cannot_reach") => State::CannotReach,
                    _ => return Err("`status` must be done, failed or cannot_reach".into()),
                };
                Ok(Call::Result {
                    status,
                    summary: text("summary")?,
                })
            }
            Action::Ask => {
                let to = match args.get("to") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => {
                        Some(Name::new(s.clone()).map_err(|_e| "`to` is not an agent name")?)
                    }
                    Some(_) => return Err("`to` must be a string".into()),
                };
                let about = node("about")?;
                if to.is_some() == about.is_some() {
                    return Err("give exactly one of `to` and `about`".into());
                }
                Ok(Call::Ask {
                    to,
                    about,
                    text: text("text")?,
                })
            }
            Action::Node(method) => {
                let node = node("node")?.ok_or("`node` is required")?;
                if !self.owns(&node) {
                    return Err(format!(
                        "{node} is not yours: you may act only on nodes of {}",
                        self.owned()
                    ));
                }
                let properties = tool.schema.get("properties").and_then(Value::as_object);
                let open = tool.schema.get("additionalProperties") == Some(&Value::Bool(true));
                if !open
                    && args
                        .keys()
                        .any(|k| !properties.is_some_and(|p| p.contains_key(k)))
                {
                    return Err("unknown arguments".into());
                }
                Ok(Call::Node {
                    method: method.clone(),
                    node,
                    params: Value::Object(args),
                })
            }
        }
    }

    fn owned(&self) -> String {
        let names: Vec<&str> = self.owns.iter().map(Name::as_str).collect();
        if names.is_empty() {
            "no plugin".into()
        } else {
            names.join(", ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ghostty() -> Catalogue {
        let methods = ["gui.*".to_string(), "terminal.open".to_string()];
        Catalogue::new(&methods, &[Name::new("ghostty").unwrap()]).0
    }

    #[test]
    fn only_allowed_methods_are_listed_in_a_stable_order() {
        let names = ghostty().names();
        assert_eq!(
            names,
            [
                "node_tree",
                "knowledge_read",
                "task_progress",
                "task_question",
                "task_result",
                "gui_focus",
                "gui_invoke",
                "gui_close",
                "terminal_open"
            ]
        );
        let (vendor, unknown) =
            Catalogue::new(&["x-ghostty.send".into(), "x-ghostty.*".into()], &[]);
        assert_eq!(
            vendor.names().last().map(String::as_str),
            Some("x-ghostty_send")
        );
        assert_eq!(unknown, ["x-ghostty.*"]);
        let (asks, _) = Catalogue::new(&["agent.ask".into()], &[]);
        assert!(asks.names().contains(&"agent_ask".to_string()));
    }

    #[test]
    fn disallowed_calls_are_refused_before_anything_is_sent() {
        let c = ghostty();
        for (name, args, why) in [
            (
                "terminal_send_text",
                json!({"node": "ghostty/t1", "text": "ls"}),
                "no tool",
            ),
            ("Bash", json!({"command": "ls"}), "no tool"),
            ("terminal_open", json!({"node": "tmux/s1"}), "not yours"),
            ("terminal_open", json!({"node": "nonsense"}), "node id"),
            ("terminal_open", json!({}), "required"),
            (
                "gui_focus",
                json!({"node": "ghostty/t1", "extra": 1}),
                "unknown arguments",
            ),
            (
                "task_result",
                json!({"status": "cancelled", "summary": "x"}),
                "status",
            ),
            (
                "task_progress",
                json!({"text": "x", "outlook": "fine"}),
                "outlook",
            ),
        ] {
            let refused = c.check(name, args).unwrap_err();
            assert!(refused.contains(why), "{name}: {refused}");
        }
        let call = c
            .check(
                "terminal_open",
                json!({"node": "ghostty/w1", "place": "tab"}),
            )
            .unwrap();
        assert!(matches!(call, Call::Node { method, .. } if method == "terminal.open"));
    }
}
