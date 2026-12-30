//! Claude Code as a model backend: one `claude -p` process per session,
//! with every built-in tool off (`--tools ""`), only the casca MCP server
//! (`--strict-mcp-config`), no approval prompts (`dontAsk`: what is not
//! pre-allowed is denied), no settings files, no saved session. The prefix
//! is the system prompt; the task goes on stdin. Its `stream-json` output
//! becomes events; usage and cost are the CLI's own figures. Must not know
//! casca's protocol.

use std::path::PathBuf;
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::bridge::cut;
use crate::mcp::MAX_LINE_BYTES;
use crate::model::{Event, Feed, Model, Run, Session, Spent};

/// The credential the CLI is given: a long-lived token from
/// `claude setup-token`, passed to casca-agent by whoever starts it.
pub const TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// Environment variable naming the CLI to run; else `claude` on `PATH`.
pub const CLI_ENV: &str = "CASCA_CLAUDE";
/// Most stderr kept for a failure reason.
const MAX_STDERR_BYTES: usize = 2000;
/// Variables passed through from the adapter's environment; all others
/// are cleared.
const PASSED: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "NIX_SSL_CERT_FILE",
    "SSL_CERT_FILE",
    TOKEN_ENV,
];

#[derive(Debug, Clone)]
pub struct Claude {
    cli: PathBuf,
    /// CLAUDE_CONFIG_DIR: the agent's own, never `~/.claude`.
    config: PathBuf,
    tmp: PathBuf,
}

impl Claude {
    /// `state`: the agent's state directory; the CLI's config and temp
    /// directories go in it.
    pub fn new(state: &std::path::Path) -> Claude {
        let cli = std::env::var_os(CLI_ENV).map_or_else(|| PathBuf::from("claude"), PathBuf::from);
        Claude {
            cli,
            config: state.join("claude"),
            tmp: state.join("tmp"),
        }
    }

    fn command(&self, session: &Session) -> Command {
        let tools = &session.tools;
        let mcp = json!({"mcpServers": {tools.server.as_str(): {
            "type": "stdio",
            "command": tools.command,
            "args": tools.args,
        }}});
        let allowed: Vec<String> = tools
            .names
            .iter()
            .map(|n| format!("mcp__{}__{n}", tools.server))
            .collect();
        let mut command = Command::new(&self.cli);
        command
            .args(["-p", "--output-format", "stream-json", "--verbose"])
            .args(["--input-format", "text"])
            .args(["--system-prompt", &session.prefix])
            .args(["--tools", ""])
            .args(["--strict-mcp-config", "--mcp-config", &mcp.to_string()])
            .args(["--allowedTools", &allowed.join(",")])
            .args([
                "--permission-mode",
                "dontAsk",
                "--permission-prompts",
                "none",
            ])
            .args(["--setting-sources", ""])
            .args(["--no-session-persistence", "--disable-slash-commands"]);
        if let Some(model) = &session.model {
            command.args(["--model", model]);
        }
        if let Some(cost) = session.limits.cost_usd {
            command.args(["--max-budget-usd", &cost.to_string()]);
        }
        command.env_clear();
        for name in PASSED {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("CLAUDE_CONFIG_DIR", &self.config)
            .env("TMPDIR", &self.tmp)
            .env("CLAUDE_CODE_TMPDIR", &self.tmp)
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_TELEMETRY", "1")
            .env("DISABLE_ERROR_REPORTING", "1")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .current_dir(&session.workdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }
}

/// Usage as the CLI reports it in one `usage` object.
fn spent(usage: &Value, cost: Option<f64>) -> Spent {
    let n = |key: &str| usage.get(key).and_then(Value::as_u64);
    let tokens_in = match (
        n("input_tokens"),
        n("cache_creation_input_tokens"),
        n("cache_read_input_tokens"),
    ) {
        (Some(a), b, c) => Some(a + b.unwrap_or(0) + c.unwrap_or(0)),
        _ => None,
    };
    Spent {
        tokens_in,
        tokens_out: n("output_tokens"),
        cached: n("cache_read_input_tokens"),
        cost_usd: cost,
    }
}

/// The running state of one session's output.
#[derive(Default)]
struct Stream {
    /// Usage per assistant message id; a message comes in several events.
    messages: Vec<(String, Spent)>,
    text: String,
}

impl Stream {
    fn sum(&self) -> Spent {
        let add = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
        };
        self.messages
            .iter()
            .fold(Spent::default(), |s, (_, m)| Spent {
                tokens_in: add(s.tokens_in, m.tokens_in),
                tokens_out: add(s.tokens_out, m.tokens_out),
                cached: add(s.cached, m.cached),
                cost_usd: None,
            })
    }

    /// The events one output line gives.
    fn line(&mut self, line: &Value) -> Vec<Event> {
        let mut events = Vec::new();
        match line.get("type").and_then(Value::as_str) {
            Some("system") if line.get("subtype").and_then(Value::as_str) == Some("init") => {
                // Defence in depth: refuse a session that has any tool not
                // from the casca server.
                let foreign: Vec<&str> = line["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|t| !t.starts_with("mcp__casca__"))
                    .collect();
                let connected = line["mcp_servers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|s| s["name"] == "casca" && s["status"] == "connected");
                if !foreign.is_empty() {
                    events.push(Event::Failed {
                        reason: format!(
                            "the CLI offered tools other than casca's: {}",
                            foreign.join(",")
                        ),
                        spent: Spent::default(),
                    });
                } else if !connected {
                    events.push(Event::Failed {
                        reason: "the casca tool server did not connect".into(),
                        spent: Spent::default(),
                    });
                }
            }
            Some("assistant") => {
                let message = &line["message"];
                for block in message["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().unwrap_or_default().to_string();
                            self.text = text.clone();
                            events.push(Event::Text(text));
                        }
                        Some("tool_use") => events.push(Event::ToolCall {
                            name: block["name"].as_str().unwrap_or_default().into(),
                        }),
                        _ => {}
                    }
                }
                if let (Some(id), Some(usage)) = (message["id"].as_str(), message.get("usage")) {
                    let s = spent(usage, None);
                    match self.messages.iter_mut().find(|(m, _)| m == id) {
                        Some(entry) => entry.1 = s,
                        None => self.messages.push((id.into(), s)),
                    }
                    events.push(Event::Usage(self.sum()));
                }
            }
            Some("result") => {
                let cost = line["total_cost_usd"].as_f64();
                let spent = line
                    .get("usage")
                    .map_or_else(|| self.sum(), |u| spent(u, cost));
                let text = line["result"].as_str().unwrap_or_default();
                if line["is_error"].as_bool().unwrap_or(true) {
                    let why = line["api_error"]
                        .as_str()
                        .or(line["subtype"].as_str())
                        .unwrap_or("error");
                    events.push(Event::Failed {
                        reason: format!("{why}: {}", cut(text, 300)),
                        spent,
                    });
                } else {
                    events.push(Event::Finished {
                        text: text.to_string(),
                        spent,
                    });
                }
            }
            _ => {}
        }
        events
    }
}

async fn drive(
    mut child: tokio::process::Child,
    prompt: String,
    feed: &Feed,
) -> Result<(), String> {
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    stdin
        .write_all(prompt.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    drop(stdin);
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let mut stderr = child.stderr.take().ok_or("no stderr")?;
    let errors = tokio::spawn(async move {
        let mut buf = Vec::new();
        let cap = u64::try_from(MAX_STDERR_BYTES).unwrap_or(u64::MAX);
        let _ = (&mut stderr).take(cap).read_to_end(&mut buf).await;
        // Drain the rest so the CLI never blocks on a full pipe.
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let mut lines = BufReader::new(stdout);
    let mut stream = Stream::default();
    let mut buf = Vec::new();
    let mut ended = false;
    loop {
        buf.clear();
        let cap = u64::try_from(MAX_LINE_BYTES).unwrap_or(u64::MAX);
        let n = (&mut lines)
            .take(cap)
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&buf) else {
            continue;
        };
        for event in stream.line(&value) {
            let last = matches!(event, Event::Finished { .. } | Event::Failed { .. });
            if !feed.send(event).await {
                return Ok(());
            }
            if last {
                ended = true;
            }
        }
        if ended {
            break;
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if !ended {
        let errors = errors.await.unwrap_or_default();
        let _ = feed
            .send(Event::Failed {
                reason: format!(
                    "the CLI exited ({status}) without a result: {}",
                    cut(errors.trim(), 500)
                ),
                spent: stream.sum(),
            })
            .await;
    }
    Ok(())
}

impl Model for Claude {
    fn start(&self, session: Session) -> impl Future<Output = Result<Run, String>> + Send {
        let this = self.clone();
        async move {
            // The agent's own config directory has no sign-in, and the
            // sandbox grants no keychain: a token is the only credential.
            if std::env::var_os(TOKEN_ENV).is_none_or(|t| t.is_empty()) {
                return Err(format!(
                    "no credential: {TOKEN_ENV} is not set for casca-agent (casca never signs \
                     in and grants no keychain access; see docs/agents.md, model-backed agents)"
                ));
            }
            for dir in [&this.config, &this.tmp] {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            let child = this
                .command(&session)
                .spawn()
                .map_err(|e| format!("cannot run {}: {e}", this.cli.display()))?;
            let (run, feed) = Run::new();
            tokio::spawn(async move {
                // Dropping `drive` on cancel kills the child (kill_on_drop).
                tokio::select! {
                    driven = drive(child, session.prompt, &feed) => if let Err(reason) = driven {
                        let _ = feed.send(Event::Failed { reason, spent: Spent::default() }).await;
                    },
                    () = feed.cancelled() => {}
                }
            });
            Ok(run)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_a_token_the_session_does_not_start() {
        if std::env::var_os(TOKEN_ENV).is_some() {
            return; // a real credential is set: this would start a paid run
        }
        let state = tempfile::tempdir().expect("temp dir");
        let session = Session {
            prefix: String::new(),
            prompt: "x".into(),
            tools: crate::model::Tools {
                server: "casca".into(),
                command: "/bin/false".into(),
                args: vec![],
                names: vec![],
                socket: state.path().join("s"),
            },
            model: None,
            workdir: state.path().to_owned(),
            limits: crate::model::Limits {
                turns: 1,
                wall: std::time::Duration::from_secs(5),
                cost_usd: None,
            },
        };
        let refused = Claude::new(state.path()).start(session).await;
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("no credential: CLAUDE_CODE_OAUTH_TOKEN")),
            "{:?}",
            refused.err()
        );
    }

    #[test]
    fn usage_is_summed_per_message_and_the_result_is_authoritative() {
        let mut s = Stream::default();
        let msg = |id: &str, out: u64| {
            json!({"type": "assistant", "message": {"id": id, "content": [{"type": "text", "text": "hi"}],
                   "usage": {"input_tokens": 10, "cache_read_input_tokens": 100, "output_tokens": out}}})
        };
        s.line(&msg("a", 1));
        s.line(&msg("a", 5));
        let events = s.line(&msg("b", 2));
        assert_eq!(
            events.last(),
            Some(&Event::Usage(Spent {
                tokens_in: Some(220),
                tokens_out: Some(7),
                cached: Some(200),
                cost_usd: None
            }))
        );
        let done = s.line(&json!({"type": "result", "is_error": false, "result": "ok", "total_cost_usd": 0.5,
            "usage": {"input_tokens": 1, "cache_creation_input_tokens": 2, "cache_read_input_tokens": 3, "output_tokens": 4}}));
        assert_eq!(
            done,
            [Event::Finished {
                text: "ok".into(),
                spent: Spent {
                    tokens_in: Some(6),
                    tokens_out: Some(4),
                    cached: Some(3),
                    cost_usd: Some(0.5)
                }
            }]
        );
        let no_cost = s.line(
            &json!({"type": "result", "is_error": true, "api_error": "no_credential",
            "result": "Not logged in"}),
        );
        assert!(
            matches!(&no_cost[..], [Event::Failed { reason, .. }] if reason.starts_with("no_credential"))
        );
    }

    #[test]
    fn a_session_with_built_in_tools_is_refused() {
        let mut s = Stream::default();
        let servers = json!([{"name": "casca", "status": "connected"}]);
        let ok = s.line(
            &json!({"type": "system", "subtype": "init", "tools": ["mcp__casca__node_tree"],
                                "mcp_servers": servers}),
        );
        assert!(ok.is_empty());
        let down =
            s.line(&json!({"type": "system", "subtype": "init", "tools": [], "mcp_servers": []}));
        assert!(
            matches!(&down[..], [Event::Failed { reason, .. }] if reason.contains("did not connect"))
        );
        let bad = s.line(&json!({"type": "system", "subtype": "init", "tools": ["Bash", "mcp__casca__node_tree"]}));
        assert!(matches!(&bad[..], [Event::Failed { reason, .. }] if reason.contains("Bash")));
    }
}
