//! A scripted backend: plays fixed steps (tool calls, usage, text, end)
//! against the session's tool server the way a model CLI would, and keeps
//! the sessions it got and the replies it saw. For tests and the smoke
//! test; it never calls a model.

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use tokio::net::UnixStream;

use crate::mcp::{self, Reply};
use crate::model::{Event, Model, Run, Session, Spent};

#[derive(Debug, Clone)]
pub enum Step {
    Call(&'static str, Value),
    Text(&'static str),
    Usage(Spent),
    Finish,
    Fail(&'static str),
    /// Wait until cancelled.
    Hang,
}

/// What the script saw: the sessions started and each tool reply.
#[derive(Debug, Default)]
pub struct Seen {
    pub sessions: Vec<Session>,
    pub listed: Vec<String>,
    pub replies: Vec<Reply>,
}

#[derive(Debug, Clone)]
pub struct Script {
    steps: Vec<Step>,
    seen: Arc<Mutex<Seen>>,
}

impl Script {
    pub fn new(steps: Vec<Step>) -> Script {
        Script {
            steps,
            seen: Arc::default(),
        }
    }

    /// For the smoke test: read the tree, then end as done.
    pub fn smoke() -> Script {
        Script::new(vec![
            Step::Call("node_tree", json!({})),
            Step::Usage(Spent {
                tokens_in: Some(100),
                tokens_out: Some(10),
                cached: Some(0),
                cost_usd: None,
            }),
            Step::Call(
                "task_result",
                json!({"status": "done", "summary": "listed the tree"}),
            ),
            Step::Finish,
        ])
    }

    pub fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Model for Script {
    fn start(&self, session: Session) -> impl Future<Output = Result<Run, String>> + Send {
        let steps = self.steps.clone();
        let seen = self.seen.clone();
        async move {
            let (run, feed) = Run::new();
            let watch = feed.clone();
            let socket = session.tools.socket.clone();
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .sessions
                .push(session);
            let play = async move {
                let mut tools = None;
                let mut spent = Spent::default();
                for step in steps {
                    let event = match step {
                        Step::Call(name, args) => {
                            if tools.is_none() {
                                let stream = UnixStream::connect(&socket)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                let mut client = mcp::Client::start(stream).await?;
                                let listed = client.request("tools/list", json!({})).await?;
                                let names = listed
                                    .get("tools")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default();
                                seen.lock().unwrap_or_else(PoisonError::into_inner).listed = names
                                    .iter()
                                    .filter_map(|t| {
                                        t.get("name").and_then(Value::as_str).map(String::from)
                                    })
                                    .collect();
                                tools = Some(client);
                            }
                            let Some(client) = tools.as_mut() else {
                                continue;
                            };
                            let reply = client.call(name, args).await?;
                            seen.lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .replies
                                .push(reply);
                            Event::ToolCall { name: name.into() }
                        }
                        Step::Text(text) => Event::Text(text.into()),
                        Step::Usage(s) => {
                            spent = s;
                            Event::Usage(s)
                        }
                        Step::Finish => Event::Finished {
                            text: String::new(),
                            spent,
                        },
                        Step::Fail(reason) => Event::Failed {
                            reason: reason.into(),
                            spent,
                        },
                        Step::Hang => std::future::pending().await,
                    };
                    if !feed.send(event).await {
                        break;
                    }
                }
                Ok::<_, String>(())
            };
            tokio::spawn(async move {
                tokio::select! {
                    played = play => if let Err(reason) = played {
                        let _ = watch.send(Event::Failed { reason, spent: Spent::default() }).await;
                    },
                    () = watch.cancelled() => {}
                }
            });
            Ok(run)
        }
    }
}
