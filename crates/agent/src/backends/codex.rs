//! The Codex CLI backend (`codex exec`, tested with 0.177.3). One session is
//! one `codex exec --json` process with its own `CODEX_HOME` (a directory
//! under the casca home, never `~/.codex`), a `config.toml` written for the
//! session, the prompt on stdin, and the casca tool server as its only MCP
//! server. Codex's own tools are turned off unless `Builtins` allows them.
//! Its JSONL events are mapped to the seam's `Event`s.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::model::{Event, Feed, Model, Run, Session, Spent};

/// The environment variable Codex reads an API key from in `codex exec`.
pub const API_KEY_ENV: &str = "CODEX_API_KEY";
/// Longest JSONL line read from Codex; a longer one is skipped.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Most bytes of stderr kept for a failure reason.
pub const MAX_STDERR_BYTES: usize = 4096;
/// How long Codex may take to start the tool server.
const TOOL_STARTUP_SEC: u64 = 20;
/// How long one tool call may take (casca's own call deadline is 30 s).
const TOOL_TIMEOUT_SEC: u64 = 35;

/// Codex's own tools. All off by default; the adapter turns one on only
/// when the agent's manifest grants it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Builtins {
    /// Shell command execution (`features.shell_tool`), in Codex's
    /// read-only sandbox.
    pub shell: bool,
    /// Web search (`web_search = "cached"` instead of `"disabled"`).
    pub web: bool,
}

#[derive(Debug, Clone)]
pub struct Codex {
    /// The `codex` executable (the flake's).
    pub binary: PathBuf,
    /// Its `CODEX_HOME`: config, and auth if the person signed in there.
    pub home: PathBuf,
    pub builtins: Builtins,
}

impl Codex {
    pub fn new(binary: PathBuf, home: PathBuf) -> Codex {
        Codex {
            binary,
            home,
            builtins: Builtins::default(),
        }
    }

    /// The session's `config.toml`. Strings are written as JSON strings,
    /// which are valid TOML basic strings.
    pub fn config(&self, session: &Session) -> String {
        let q = |s: &str| serde_json::Value::from(s).to_string();
        let list = |items: &[String]| {
            let quoted: Vec<String> = items.iter().map(|i| q(i)).collect();
            format!("[{}]", quoted.join(", "))
        };
        let on = |b: bool| if b { "true" } else { "false" };
        let tools = &session.tools;
        let mut lines = vec![
            format!("developer_instructions = {}", q(&session.prefix)),
            "approval_policy = \"never\"".into(),
            "sandbox_mode = \"read-only\"".into(),
            format!(
                "web_search = \"{}\"",
                if self.builtins.web {
                    "cached"
                } else {
                    "disabled"
                }
            ),
            "check_for_update_on_startup = false".into(),
            // A sign-in made in this CODEX_HOME stays in it, not the keychain.
            "cli_auth_credentials_store = \"file\"".into(),
            "project_doc_max_bytes = 0".into(),
            String::new(),
            "[history]".into(),
            "persistence = \"none\"".into(),
            String::new(),
            "[analytics]".into(),
            "enabled = false".into(),
            String::new(),
            "[feedback]".into(),
            "enabled = false".into(),
            String::new(),
            "[features]".into(),
            format!("shell_tool = {}", on(self.builtins.shell)),
            // Documented as not user-disableable; set anyway, in case.
            format!("unified_exec = {}", on(self.builtins.shell)),
            "view_image = false".into(),
            "multi_agent = false".into(),
            "memories = false".into(),
            "apps = false".into(),
            "remote_plugin = false".into(),
            "goals = false".into(),
            "hooks = false".into(),
            String::new(),
            format!("[mcp_servers.{}]", tools.server),
            format!("command = {}", q(&tools.command.to_string_lossy())),
            format!("args = {}", list(&tools.args)),
            format!("enabled_tools = {}", list(&tools.names)),
            "required = true".into(),
            format!("startup_timeout_sec = {TOOL_STARTUP_SEC}"),
            format!("tool_timeout_sec = {TOOL_TIMEOUT_SEC}"),
            // The tools are casca's: the core holds outward calls for the
            // person; Codex must not ask again (there is nobody to ask).
            "default_tools_approval_mode = \"approve\"".into(),
        ];
        lines.push(String::new());
        lines.join("\n")
    }

    /// The `codex exec` arguments; the prompt goes on stdin.
    pub fn args(&self, session: &Session) -> Vec<String> {
        let mut args: Vec<String> = [
            "exec",
            "--json",
            "--ephemeral",
            "--skip-git-repo-check",
            "--ignore-rules",
            "--color",
            "never",
            "--sandbox",
            "read-only",
            "--cd",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        args.push(session.workdir.to_string_lossy().into_owned());
        if let Some(model) = &session.model {
            args.extend(["--model".to_string(), model.clone()]);
        }
        args.push("-".into());
        args
    }

    async fn write_config(&self, session: &Session) -> std::io::Result<()> {
        tokio::fs::create_dir_all(&self.home).await?;
        tokio::fs::write(self.home.join("config.toml"), self.config(session)).await
    }

    fn command(&self, session: &Session) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .args(self.args(session))
            .current_dir(&session.workdir)
            .env_clear()
            .env("CODEX_HOME", &self.home)
            // Codex never sees the person's home, so never `~/.codex`.
            .env("HOME", &self.home)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for passed in [API_KEY_ENV, "TMPDIR", "LANG"] {
            if let Some(value) = std::env::var_os(passed) {
                command.env(passed, value);
            }
        }
        command
    }
}

impl Model for Codex {
    async fn start(&self, session: Session) -> Result<Run, String> {
        if !signed_in(&self.home) {
            return Err(format!(
                "codex is not signed in: give casca-agent {API_KEY_ENV}, or sign in once with \
                 `CODEX_HOME={} codex login` (casca never runs a login)",
                self.home.display()
            ));
        }
        self.write_config(&session)
            .await
            .map_err(|e| format!("writing {}: {e}", self.home.join("config.toml").display()))?;
        let mut child = self
            .command(&session)
            .spawn()
            .map_err(|e| format!("starting {}: {e}", self.binary.display()))?;
        let mut stdin = child.stdin.take().ok_or("codex: no stdin")?;
        let stdout = child.stdout.take().ok_or("codex: no stdout")?;
        let stderr = child.stderr.take().ok_or("codex: no stderr")?;
        let prompt = session.prompt.clone();
        let wall = session.limits.wall;
        let (run, feed) = Run::new();
        tokio::spawn(async move {
            // A Codex that exits before reading the prompt shows up below.
            let _ = stdin.write_all(prompt.as_bytes()).await;
            drop(stdin);
            drive(child, stdout, stderr, feed, wall).await;
        });
        Ok(run)
    }
}

/// Read Codex's events until it exits, the run is dropped, or `wall` passes.
async fn drive(
    mut child: tokio::process::Child,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    feed: Feed,
    wall: Duration,
) {
    let errors = tokio::spawn(async move {
        let mut kept = Vec::new();
        let cap = u64::try_from(MAX_STDERR_BYTES).unwrap_or(u64::MAX);
        let _ = stderr.take(cap).read_to_end(&mut kept).await;
        String::from_utf8_lossy(&kept).trim().to_owned()
    });
    let mut parser = Parser::default();
    let mut lines = BufReader::new(stdout);
    let deadline = tokio::time::sleep(wall);
    tokio::pin!(deadline);
    let mut line = Vec::new();
    let ended = loop {
        line.clear();
        tokio::select! {
            read = capped_line(&mut lines, &mut line) => {
                match read {
                    Ok(0) | Err(_) => break None,
                    Ok(_) if line.len() > MAX_LINE_BYTES => {
                        // Skip the rest of an overlong line.
                        let mut rest = Vec::new();
                        let _ = lines.read_until(b'\n', &mut rest).await;
                    }
                    Ok(_) => {
                        for event in parser.line(&String::from_utf8_lossy(&line)) {
                            if !feed.send(event).await {
                                break;
                            }
                        }
                    }
                }
            }
            () = &mut deadline => break Some(format!("over the wall time of {} s", wall.as_secs())),
            () = feed.cancelled() => break Some("cancelled".into()),
        }
    };
    if ended.is_some() {
        let _ = child.kill().await;
    }
    let status = child.wait().await;
    let stderr = errors.await.unwrap_or_default();
    let exit = match status {
        Ok(s) if s.success() => None,
        Ok(s) => Some(format!("codex exited with {s}")),
        Err(e) => Some(format!("waiting for codex: {e}")),
    };
    let _ = feed.send(parser.end(ended.or(exit), &stderr)).await;
}

/// One line into `line`, at most `MAX_LINE_BYTES + 1` bytes of it.
async fn capped_line(
    lines: &mut BufReader<tokio::process::ChildStdout>,
    line: &mut Vec<u8>,
) -> std::io::Result<usize> {
    let cap = u64::try_from(MAX_LINE_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    lines.take(cap).read_until(b'\n', line).await
}

/// Codex `--json` lines to seam events. Pure: tested with recorded output.
#[derive(Debug, Default)]
pub struct Parser {
    spent: Spent,
    last_text: String,
    completed: bool,
    failure: Option<String>,
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    item: Option<Item>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    error: Option<Message>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cached_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    message: String,
}

impl Parser {
    /// The events for one line; unknown or unparsable lines give none.
    pub fn line(&mut self, line: &str) -> Vec<Event> {
        let Ok(parsed) = serde_json::from_str::<Line>(line.trim()) else {
            return Vec::new();
        };
        match (parsed.kind.as_str(), parsed.item) {
            ("item.started", Some(item)) => match item.kind.as_str() {
                "mcp_tool_call" => vec![Event::ToolCall {
                    name: format!(
                        "{}.{}",
                        item.server.unwrap_or_default(),
                        item.tool.unwrap_or_default()
                    ),
                }],
                // Only possible when `Builtins::shell` is on.
                "command_execution" => vec![Event::ToolCall {
                    name: format!("shell: {}", item.command.unwrap_or_default()),
                }],
                _ => Vec::new(),
            },
            ("item.completed", Some(item)) if item.kind == "agent_message" => {
                let text = item.text.unwrap_or_default();
                self.last_text.clone_from(&text);
                vec![Event::Text(text)]
            }
            ("item.completed", Some(item))
                if item.kind == "command_execution"
                    && item.status.as_deref() == Some("declined") =>
            {
                Vec::new()
            }
            ("turn.completed", _) => {
                self.completed = true;
                let Some(u) = parsed.usage else {
                    return Vec::new();
                };
                let add = |a: Option<u64>, b: u64| Some(a.unwrap_or(0).saturating_add(b));
                self.spent.tokens_in = add(self.spent.tokens_in, u.input_tokens);
                self.spent.cached = add(self.spent.cached, u.cached_input_tokens);
                self.spent.tokens_out = add(self.spent.tokens_out, u.output_tokens);
                vec![Event::Usage(self.spent)]
            }
            ("turn.failed", _) => {
                self.failure = Some(
                    parsed
                        .error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "turn failed".into()),
                );
                Vec::new()
            }
            ("error", _) => {
                self.failure = parsed.message.or(Some("codex reported an error".into()));
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The last event, once Codex has exited: `ended` says why it stopped
    /// early, `stderr` is what it printed there.
    pub fn end(self, ended: Option<String>, stderr: &str) -> Event {
        let spent = self.spent;
        let reason = self.failure.or(ended).or_else(|| {
            (!self.completed).then(|| "codex ended without finishing a turn".to_string())
        });
        match reason {
            None => Event::Finished {
                text: self.last_text,
                spent,
            },
            Some(reason) if stderr.is_empty() => Event::Failed { reason, spent },
            Some(reason) => Event::Failed {
                reason: format!("{reason}: {}", last_line(stderr)),
                spent,
            },
        }
    }
}

fn last_line(text: &str) -> &str {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(text)
}

/// Whether `home` holds a sign-in Codex can use without a dialog: an
/// `auth.json` there, or an API key in the environment. Never reads the
/// file's content.
pub fn signed_in(home: &Path) -> bool {
    home.join("auth.json").is_file() || std::env::var_os(API_KEY_ENV).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Limits, Tools};

    fn session() -> Session {
        Session {
            prefix: "You are \"agent.demo\".\nBe brief.".into(),
            prompt: "list the tree".into(),
            tools: Tools {
                server: "casca".into(),
                command: "/bin/casca-agent".into(),
                args: vec!["tools".into(), "--socket".into(), "/h/casca.sock".into()],
                names: vec!["node_tree".into(), "terminal_commands".into()],
                socket: "/h/casca.sock".into(),
            },
            model: Some("gpt-5".into()),
            workdir: "/h/agents/demo/work".into(),
            limits: Limits {
                turns: 4,
                wall: Duration::from_secs(60),
                cost_usd: None,
            },
        }
    }

    /// Recorded shape of `codex exec --json` (0.177.x), shortened.
    const RECORDED: &str = r#"{"type":"thread.started","thread_id":"0199a213-81c0-7800-8aa1-bbab2a035a53"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"**Listing**"}}
{"type":"item.started","item":{"id":"item_1","type":"mcp_tool_call","server":"casca","tool":"node_tree","arguments":{},"status":"in_progress"}}
{"type":"item.completed","item":{"id":"item_1","type":"mcp_tool_call","server":"casca","tool":"node_tree","status":"completed"}}
{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"demo/t1 is a terminal."}}
not json
{"type":"turn.completed","usage":{"input_tokens":24763,"cached_input_tokens":24448,"output_tokens":122,"reasoning_output_tokens":64}}
"#;

    #[tokio::test]
    async fn without_a_sign_in_the_session_does_not_start() {
        if std::env::var_os(API_KEY_ENV).is_some() {
            return; // a real credential is set: this would start a paid run
        }
        let home = tempfile::tempdir().expect("temp dir");
        let codex = Codex::new("/nonexistent/codex".into(), home.path().join("codex"));
        let refused = codex.start(session()).await;
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("codex is not signed in")),
            "{:?}",
            refused.err()
        );
    }

    #[test]
    fn maps_a_recorded_run() {
        let mut parser = Parser::default();
        let events: Vec<Event> = RECORDED.lines().flat_map(|l| parser.line(l)).collect();
        let spent = Spent {
            tokens_in: Some(24763),
            tokens_out: Some(122),
            cached: Some(24448),
            cost_usd: None,
        };
        assert_eq!(
            events,
            [
                Event::ToolCall {
                    name: "casca.node_tree".into()
                },
                Event::Text("demo/t1 is a terminal.".into()),
                Event::Usage(spent),
            ]
        );
        assert_eq!(
            parser.end(None, ""),
            Event::Finished {
                text: "demo/t1 is a terminal.".into(),
                spent
            }
        );
    }

    #[test]
    fn failures_carry_the_reason() {
        let mut parser = Parser::default();
        parser.line(r#"{"type":"turn.started"}"#);
        parser.line(r#"{"type":"turn.failed","error":{"message":"usage limit reached"}}"#);
        assert!(
            matches!(parser.end(None, ""), Event::Failed { reason, .. } if reason == "usage limit reached")
        );
        let quiet = Parser::default();
        assert!(matches!(
            quiet.end(Some("codex exited with exit status: 1".into()), "warn\nNot logged in\n"),
            Event::Failed { reason, .. } if reason == "codex exited with exit status: 1: Not logged in"
        ));
        let mut erred = Parser::default();
        erred.line(r#"{"type":"error","message":"stream disconnected"}"#);
        assert!(
            matches!(erred.end(None, ""), Event::Failed { reason, .. } if reason == "stream disconnected")
        );
    }

    #[test]
    fn the_config_turns_builtins_off_and_offers_only_casca() {
        let codex = Codex::new("codex".into(), "/h/agents/demo/codex".into());
        let config = codex.config(&session());
        for line in [
            r#"developer_instructions = "You are \"agent.demo\".\nBe brief.""#,
            "approval_policy = \"never\"",
            "sandbox_mode = \"read-only\"",
            "web_search = \"disabled\"",
            "shell_tool = false",
            "[mcp_servers.casca]",
            r#"command = "/bin/casca-agent""#,
            r#"args = ["tools", "--socket", "/h/casca.sock"]"#,
            r#"enabled_tools = ["node_tree", "terminal_commands"]"#,
            "required = true",
            "persistence = \"none\"",
        ] {
            assert!(
                config.lines().any(|l| l == line),
                "missing {line:?} in\n{config}"
            );
        }
        let granted = Codex {
            builtins: Builtins {
                shell: true,
                web: true,
            },
            ..codex.clone()
        };
        let config = granted.config(&session());
        assert!(config.contains("shell_tool = true") && config.contains("web_search = \"cached\""));
        let args = codex.args(&session());
        assert_eq!(args.first().map(String::as_str), Some("exec"));
        for flag in [
            "--json",
            "--ephemeral",
            "--ignore-rules",
            "read-only",
            "gpt-5",
        ] {
            assert!(args.iter().any(|a| a == flag), "{flag} in {args:?}");
        }
        assert_eq!(
            args.last().map(String::as_str),
            Some("-"),
            "prompt on stdin"
        );
    }

    #[test]
    fn a_shell_call_is_recorded_when_one_happens() {
        let mut parser = Parser::default();
        let events = parser.line(
            r#"{"type":"item.started","item":{"id":"i","type":"command_execution","command":"bash -lc ls","status":"in_progress"}}"#,
        );
        assert_eq!(
            events,
            [Event::ToolCall {
                name: "shell: bash -lc ls".into()
            }]
        );
    }
}
