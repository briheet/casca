//! The real bridge: one persistent helper process (`osascript` running
//! `helper.js`, Ghostty's scripting interface) that answers one JSON line
//! per request line. One request at a time, each with a timeout; a helper
//! that times out, exits or answers garbage is killed and started again on
//! the next request, after a backoff that doubles up to a cap. Must not know
//! what the requests mean.

use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::bridge::{Bridge, BridgeError, Request};

/// The script the helper runs.
const SCRIPT: &str = include_str!("helper.js");
/// How long one request may take, opening a window included.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest answer line; a snapshot of 1000 nodes is far below.
const MAX_REPLY_BYTES: u64 = 1024 * 1024;
/// Wait before the first restart, and the longest wait.
const BACKOFF_FIRST: Duration = Duration::from_millis(100);
const BACKOFF_MAX: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub struct Helper {
    program: String,
    args: Vec<String>,
    timeout: Duration,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    running: Option<Running>,
    /// Failures in a row, and when the next start may be tried.
    failures: u32,
    retry_at: Option<Instant>,
}

#[derive(Debug)]
struct Running {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// One answer line.
#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    ok: Value,
    #[serde(default)]
    err: Option<String>,
    #[serde(default)]
    message: String,
}

impl Helper {
    /// The helper for Ghostty: `osascript -l JavaScript -e <helper.js>`.
    pub fn ghostty() -> Helper {
        let args = ["-l", "JavaScript", "-e", SCRIPT].map(String::from).into();
        Helper::new("/usr/bin/osascript", args, REQUEST_TIMEOUT)
    }

    /// Any program speaking the same line protocol (tests use `sh`).
    pub fn new(program: &str, args: Vec<String>, timeout: Duration) -> Helper {
        Helper {
            program: program.into(),
            args,
            timeout,
            state: Mutex::default(),
        }
    }

    fn start(&self) -> Result<Running, BridgeError> {
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| BridgeError::Failed(format!("cannot start {}: {e}", self.program)))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(BridgeError::Failed("helper has no pipes".into()));
        };
        Ok(Running {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// Send one line and read one line back, within the timeout.
    async fn exchange(&self, running: &mut Running, line: &[u8]) -> Result<Reply, BridgeError> {
        let io = async {
            running.stdin.write_all(line).await?;
            running.stdin.flush().await?;
            let mut reply = Vec::new();
            (&mut running.stdout)
                .take(MAX_REPLY_BYTES)
                .read_until(b'\n', &mut reply)
                .await?;
            Ok::<_, std::io::Error>(reply)
        };
        let reply = match tokio::time::timeout(self.timeout, io).await {
            Err(_elapsed) => return Err(BridgeError::Timeout),
            Ok(Err(e)) => return Err(BridgeError::Failed(format!("helper pipe: {e}"))),
            Ok(Ok(reply)) => reply,
        };
        if reply.last() != Some(&b'\n') {
            let why = if reply.is_empty() {
                "helper exited"
            } else {
                "answer too long"
            };
            return Err(BridgeError::Failed(why.into()));
        }
        serde_json::from_slice(&reply)
            .map_err(|e| BridgeError::Failed(format!("unreadable answer: {e}")))
    }

    /// The request as one line of ASCII JSON: the helper decodes its input
    /// in chunks, which must not split a character.
    fn encode(request: &Request) -> Vec<u8> {
        let json = serde_json::to_string(request).unwrap_or_default();
        let mut line = String::with_capacity(json.len() + 1);
        for c in json.chars() {
            if c.is_ascii() {
                line.push(c);
            } else {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    line.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
        line.push('\n');
        line.into_bytes()
    }

    fn backoff(failures: u32) -> Duration {
        BACKOFF_FIRST
            .saturating_mul(1 << failures.saturating_sub(1).min(16))
            .min(BACKOFF_MAX)
    }
}

impl Bridge for Helper {
    async fn call(&self, request: Request) -> Result<Value, BridgeError> {
        let mut state = self.state.lock().await;
        if state.running.is_none() {
            if let Some(at) = state.retry_at.filter(|&at| at > Instant::now()) {
                let wait = at - Instant::now();
                return Err(BridgeError::Failed(format!(
                    "helper restarts in {} ms",
                    wait.as_millis()
                )));
            }
            state.running = Some(self.start()?);
        }
        let running = state
            .running
            .as_mut()
            .ok_or_else(|| BridgeError::Failed("no helper".into()))?;
        match self.exchange(running, &Self::encode(&request)).await {
            Ok(reply) => {
                state.failures = 0;
                match reply.err.as_deref() {
                    None => Ok(reply.ok),
                    Some("not_running") => Err(BridgeError::NotRunning),
                    Some("denied") => Err(BridgeError::Denied(reply.message)),
                    Some("gone") => Err(BridgeError::Gone),
                    Some(_) => Err(BridgeError::Failed(reply.message)),
                }
            }
            Err(e) => {
                // Dropping the child kills it; the next request starts another.
                state.running = None;
                state.failures = state.failures.saturating_add(1);
                state.retry_at = Some(Instant::now() + Self::backoff(state.failures));
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A helper made of `sh`: `script` runs once per start.
    fn sh(script: &str) -> Helper {
        Helper::new(
            "/bin/sh",
            vec!["-c".into(), script.into()],
            Duration::from_millis(300),
        )
    }

    #[tokio::test]
    async fn answers_errors_and_restarts_after_a_crash_with_backoff() {
        let ok = sh(r#"while read l; do echo '{"ok": 7}'; done"#);
        assert_eq!(ok.call(Request::Snapshot).await, Ok(Value::from(7)));
        let absent = sh(r#"while read l; do echo '{"err": "not_running"}'; done"#);
        assert_eq!(
            absent.call(Request::Snapshot).await,
            Err(BridgeError::NotRunning)
        );
        // Answers once, then exits: the second call fails, the third waits
        // out the backoff, the fourth starts a new helper.
        let crashes = sh(r#"read l; echo '{"ok": 1}'"#);
        assert_eq!(crashes.call(Request::Snapshot).await, Ok(Value::from(1)));
        assert_eq!(
            crashes.call(Request::Snapshot).await,
            Err(BridgeError::Failed("helper exited".into()))
        );
        assert!(
            matches!(crashes.call(Request::Snapshot).await, Err(BridgeError::Failed(m)) if m.starts_with("helper restarts"))
        );
        tokio::time::sleep(BACKOFF_FIRST * 2).await;
        assert_eq!(crashes.call(Request::Snapshot).await, Ok(Value::from(1)));
    }

    #[tokio::test]
    async fn a_helper_that_hangs_times_out_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let starts = dir.path().join("starts");
        // The first start hangs; later starts answer.
        let script = format!(
            r#"echo x >> {0}; if [ "$(wc -l < {0})" -eq 1 ]; then exec sleep 30; fi; while read l; do echo '{{"ok": "up"}}'; done"#,
            starts.display()
        );
        let helper = sh(&script);
        assert_eq!(
            helper.call(Request::Snapshot).await,
            Err(BridgeError::Timeout)
        );
        tokio::time::sleep(BACKOFF_FIRST * 2).await;
        assert_eq!(helper.call(Request::Snapshot).await, Ok(Value::from("up")));
        assert_eq!(std::fs::read_to_string(&starts).unwrap().lines().count(), 2);
        let unreadable = sh(r#"while read l; do echo 'not json'; done"#);
        assert!(
            matches!(unreadable.call(Request::Snapshot).await, Err(BridgeError::Failed(m)) if m.starts_with("unreadable"))
        );
    }

    #[test]
    fn requests_are_one_line_of_ascii() {
        let line = Helper::encode(&Request::Input {
            terminal: "T".into(),
            text: "é\n😀".into(),
        });
        let text = String::from_utf8(line).unwrap();
        assert!(text.is_ascii() && text.ends_with('\n') && text.matches('\n').count() == 1);
        assert_eq!(
            text,
            "{\"op\":\"input\",\"terminal\":\"T\",\"text\":\"\\u00e9\\n\\ud83d\\ude00\"}\n"
        );
        assert_eq!(Helper::backoff(1), BACKOFF_FIRST);
        assert_eq!(Helper::backoff(40), BACKOFF_MAX);
    }
}
