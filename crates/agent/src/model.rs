//! The seam between the adapter and a model backend (Claude Code, Codex, the
//! scripted fake): a session is started with a stable prefix, the task's
//! prompt and the tools; it streams events until it finishes or fails; it
//! is cancelled by dropping its `Run`. Must not know casca's protocol or any
//! backend's command line.

use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;

/// Everything one session needs.
#[derive(Debug, Clone)]
pub struct Session {
    /// The agent's profile and knowledge index: byte-identical for every
    /// task of this agent, so a backend can send it first and cache it.
    pub prefix: String,
    /// This task: who asks, what, the budget. Sent after the prefix.
    pub prompt: String,
    pub tools: Tools,
    /// The backend's model name; `None` for its default.
    pub model: Option<String>,
    /// An empty directory to run in. The backend gives the model no access
    /// to files through it unless told to.
    pub workdir: PathBuf,
    pub limits: Limits,
}

/// The tools: an MCP server speaking JSON-RPC on stdio, which the backend
/// starts as a child and offers to the model as its only tools.
#[derive(Debug, Clone)]
pub struct Tools {
    /// The server's name, as the model sees it (`casca`).
    pub server: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    /// The tool names, in a stable order, for allowlists.
    pub names: Vec<String>,
    /// The Unix socket the server relays to: a backend that speaks MCP
    /// itself (the fake) may connect here instead of starting `command`.
    pub socket: PathBuf,
}

/// Caps on one session. The adapter enforces the wall time too; a backend
/// passes the rest to its CLI when the CLI has such a flag.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub turns: u32,
    pub wall: Duration,
    pub cost_usd: Option<f64>,
}

/// What a session has used so far, cumulative. `None`: the backend did not
/// say, and nothing is guessed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Spent {
    /// Every input token, cached ones included.
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    /// Input tokens read from the prompt cache.
    pub cached: Option<u64>,
    pub cost_usd: Option<f64>,
}

/// One thing a session did.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Text the model wrote.
    Text(String),
    /// The model called a tool (it runs through the tool server; this is
    /// for the record).
    ToolCall {
        name: String,
    },
    Usage(Spent),
    /// The session ended normally, with the model's last text.
    Finished {
        text: String,
        spent: Spent,
    },
    /// The session could not go on: the CLI failed, refused, or hit a cap.
    Failed {
        reason: String,
        spent: Spent,
    },
}

/// A session's events. Dropping it cancels the session.
#[derive(Debug)]
pub struct Run {
    events: mpsc::Receiver<Event>,
}

/// The backend's side of a `Run`.
#[derive(Debug, Clone)]
pub struct Feed {
    events: mpsc::Sender<Event>,
}

/// Most events buffered between a backend and the adapter.
const EVENT_QUEUE: usize = 64;

impl Run {
    pub fn new() -> (Run, Feed) {
        let (events, receiver) = mpsc::channel(EVENT_QUEUE);
        (Run { events: receiver }, Feed { events })
    }

    /// The next event; `None` once the backend is done.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }
}

impl Feed {
    /// Send an event; `false` once the run was dropped.
    pub async fn send(&self, event: Event) -> bool {
        self.events.send(event).await.is_ok()
    }

    /// Resolves when the run is dropped: stop and clean up.
    pub async fn cancelled(&self) {
        self.events.closed().await;
    }
}

/// A model backend.
pub trait Model: Send + Sync + 'static {
    /// Start a session; events follow on the `Run`. An `Err` means it did
    /// not start (the reason is shown in the task's result).
    fn start(&self, session: Session) -> impl Future<Output = Result<Run, String>> + Send;
}
