//! A model as a casca agent: the kit's `Agent` whose work is one model
//! session per task. The session gets the stable prefix, the task, and
//! the bridge as its only tools; its events become usage reports, and its
//! `task_result` the result. Cancellation and the end of a task drop the
//! work, which drops the session. Bounded by session time and the
//! bridge's caps. Must not know which model it drives.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use casca_plugin::proto::methods::agent::CardResult;
use casca_plugin::proto::methods::task::{
    self, MAX_SUMMARY_BYTES, ProgressParams, State, Unknown, Usage,
};
use casca_plugin::{Agent, Answer, Outcome, Task};
use tokio::net::UnixListener;

use crate::bridge::{Bridge, cut};
use crate::config::Config;
use crate::mcp;
use crate::model::{Event, Limits, Model, Session, Spent, Tools};
use crate::prompt;
use crate::tools::Catalogue;

/// Longest one session may run, whatever the task's budget says.
pub const MAX_SESSION: Duration = Duration::from_secs(15 * 60);
/// Most model turns one session may take (passed to backends).
pub const MAX_TURNS: u32 = 30;
/// Longest Unix socket path macOS accepts, less a margin.
const MAX_SOCKET_PATH: usize = 100;

#[derive(Debug)]
pub struct ModelAgent<M> {
    model: M,
    config: Config,
    catalogue: Catalogue,
    prefix: String,
    /// The command that serves tools on stdio: this binary, `mcp <socket>`.
    server: PathBuf,
    sessions: AtomicU64,
}

impl<M: Model> ModelAgent<M> {
    pub fn new(model: M, config: Config, server: PathBuf) -> (ModelAgent<M>, Vec<String>) {
        let manifest = &config.manifest;
        let (catalogue, unknown) = Catalogue::new(&manifest.methods, &manifest.owns);
        let prefix = prompt::prefix(&config);
        let agent = ModelAgent {
            model,
            config,
            catalogue,
            prefix,
            server,
            sessions: AtomicU64::new(0),
        };
        (agent, unknown)
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    async fn session(&self, task: &Task) -> Outcome {
        let n = self.sessions.fetch_add(1, Ordering::Relaxed);
        let workdir = self.config.state.join(format!("w{n}"));
        let socket = workdir.join("t.sock");
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            return Outcome::failed(format!(
                "the agent's state directory {} is too long for a socket path",
                self.config.state.display()
            ));
        }
        let _ = std::fs::remove_dir_all(&workdir);
        if let Err(e) = std::fs::create_dir_all(&workdir) {
            return Outcome::failed(format!("cannot make {}: {e}", workdir.display()));
        }
        // Removed however the work ends, a cancel (drop) included.
        let _workdir = Workdir(workdir.clone());
        self.run(task, workdir, socket).await
    }

    async fn run(&self, task: &Task, workdir: PathBuf, socket: PathBuf) -> Outcome {
        let listener = match UnixListener::bind(&socket) {
            Ok(l) => l,
            Err(e) => return Outcome::failed(format!("cannot listen for tools: {e}")),
        };
        let wall = task
            .assignment
            .budget
            .deadline_ms
            .map_or(MAX_SESSION, Duration::from_millis)
            .min(MAX_SESSION);
        let session = Session {
            prefix: self.prefix.clone(),
            prompt: prompt::task(task),
            tools: Tools {
                server: "casca".into(),
                command: self.server.clone(),
                args: vec!["mcp".into(), socket.display().to_string()],
                names: self.catalogue.names(),
                socket,
            },
            model: self
                .config
                .manifest
                .model
                .as_ref()
                .and_then(|m| m.model.clone()),
            workdir,
            limits: Limits {
                turns: MAX_TURNS,
                wall,
                cost_usd: None,
            },
        };
        let bridge = Bridge::new(&self.catalogue, task, self.config.knowledge.as_deref());
        let mut run = match self.model.start(session).await {
            Ok(run) => run,
            Err(e) => return Outcome::failed(format!("the model did not start: {}", cut(&e, 500))),
        };
        let serve = async {
            loop {
                if let Ok((stream, _)) = listener.accept().await {
                    // A broken tool connection ends only that connection.
                    let _ = mcp::serve(stream, &bridge).await;
                }
            }
        };
        let drive = async {
            let mut reports = Reports::default();
            loop {
                match run.next().await {
                    Some(Event::Usage(spent)) => reports.used(task, spent).await,
                    Some(Event::Finished { spent, .. }) => {
                        task.used(usage(spent));
                        return None;
                    }
                    Some(Event::Failed { reason, spent }) => {
                        task.used(usage(spent));
                        return Some(reason);
                    }
                    Some(Event::Text(_) | Event::ToolCall { .. }) => {}
                    None => return Some("the model session ended without finishing".into()),
                }
            }
        };
        let failure = tokio::select! {
            failure = drive => failure,
            () = serve => None,
            () = tokio::time::sleep(wall) => Some(format!("session time cap of {} s reached", wall.as_secs())),
        };
        drop(run);
        let record = bridge.record();
        let refused = match record.refused {
            0 => String::new(),
            n => format!(" ({n} tool calls refused)"),
        };
        match (&record.result, failure) {
            (Some((State::Done, summary)), _) => Outcome::done(
                cut(&format!("{summary}{refused}"), MAX_SUMMARY_BYTES),
                record.evidence.clone(),
            ),
            (Some((State::CannotReach, summary)), _) => {
                Outcome::cannot_reach(cut(&format!("{summary}{refused}"), MAX_SUMMARY_BYTES))
            }
            (Some((_, summary)), _) => {
                Outcome::failed(cut(&format!("{summary}{refused}"), MAX_SUMMARY_BYTES))
            }
            (None, Some(reason)) => Outcome::failed(cut(
                &format!("model failed: {reason}{refused}"),
                MAX_SUMMARY_BYTES,
            )),
            (None, None) => Outcome::failed(format!(
                "the model stopped without calling task_result{refused}"
            )),
        }
    }
}

/// A session's directory, removed when dropped.
struct Workdir(PathBuf);

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Spent as the kit's usage; what the backend did not say is marked
/// unknown, never guessed. Context is never reported by a backend.
fn usage(spent: Spent) -> Usage {
    Usage {
        tokens_in: spent.tokens_in.unwrap_or(0),
        tokens_out: spent.tokens_out.unwrap_or(0),
        cached: spent.cached.unwrap_or(0),
        cost_usd: spent.cost_usd.unwrap_or(0.0),
        unknown: Unknown {
            tokens: spent.tokens_in.is_none() || spent.tokens_out.is_none(),
            cached: spent.cached.is_none(),
            cost: spent.cost_usd.is_none(),
            context: true,
        },
        ..Usage::default()
    }
}

/// Usage reports to the core, so the task's token budget is counted while
/// the session runs. At most [`MAX_USAGE_REPORTS`] per task.
#[derive(Default)]
struct Reports {
    sent: u32,
    last: u64,
}

const MAX_USAGE_REPORTS: u32 = 32;

impl Reports {
    async fn used(&mut self, task: &Task, spent: Spent) {
        let usage = usage(spent);
        task.used(usage);
        if usage.tokens() == self.last || self.sent >= MAX_USAGE_REPORTS {
            return;
        }
        self.sent += 1;
        self.last = usage.tokens();
        let params = ProgressParams {
            task: task.assignment.task.clone(),
            text: "model usage".into(),
            outlook: None,
            usage: Some(usage),
        };
        // A refused report shows in the trace; the work goes on.
        let _ = task.call::<task::Progress>(&params).await;
    }
}

impl<M: Model> Agent for ModelAgent<M> {
    fn card(&self) -> CardResult {
        self.config.card.clone()
    }

    fn work<'a>(&'a self, task: &'a Task) -> Answer<'a, Outcome> {
        Box::pin(async move { Ok(self.session(task).await) })
    }
}
