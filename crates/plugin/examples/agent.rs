//! A scripted agent, for the smoke test and for tests of the core and the
//! runtime. The first word of the request picks what it does:
//!
//! - `question`: asks "which one?" (options `a`, `b`), then is done with
//!   the answer;
//! - `long`: works until the task ends, using 1000 tokens per 100 ms and
//!   giving an outlook at each quarter of the budget, so it can be
//!   cancelled or run out of budget;
//! - `fail`: fails;
//! - `send`: makes an `outward` call (`x-example.send` on its own node),
//!   which the core holds for approval, then is done or failed;
//! - anything else: is done at once, echoing the request.
//!
//! Usage: `agent [socket] [name]`; they default to `$CASCA_SOCKET` and
//! `$CASCA_AGENT` (set by the runtime), else `casca.sock` and `agent.example`.

use std::sync::Arc;
use std::time::Duration;

use casca_plugin::proto::manifest::{AGENT_ENV, SOCKET_ENV};
use casca_plugin::proto::methods::agent::CardResult;
use casca_plugin::proto::methods::task::{Evidence, Outlook, Usage};
use casca_plugin::proto::{NodeId, Supported};
use casca_plugin::{Agent, AgentRunner, Answer, Effect, Interface, Name, Outcome, Task};
use serde_json::{Value, json};

struct Scripted;

impl Scripted {
    const SEND: &'static str = "x-example.send";

    fn on(node: &NodeId) -> Vec<Evidence> {
        vec![Evidence {
            event: None,
            node: Some(node.clone()),
            file: None,
            note: None,
        }]
    }

    async fn long(task: &Task) -> Outcome {
        let mut usage = Usage::default();
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            usage.tokens_in += 1000;
            task.used(usage);
            if task.outlook_due() && task.progress("still going", Outlook::AtRisk).await.is_err() {
                return Outcome::failed("could not report progress");
            }
        }
    }
}

impl Agent for Scripted {
    fn card(&self) -> CardResult {
        CardResult {
            role: "scripted example agent".into(),
            asks: ["question", "long", "fail", "send", "<anything>: echo"]
                .map(String::from)
                .into(),
        }
    }

    fn interfaces(&self) -> Vec<Interface> {
        let send = Supported {
            name: "send".into(),
            effect: Effect::Outward,
        };
        vec![Interface {
            name: "x-example".into(),
            version: 1,
            methods: vec![send],
        }]
    }

    fn other<'a>(&'a self, method: &'a str, _params: Value) -> Answer<'a, Value> {
        Box::pin(async move {
            match method {
                Self::SEND => Ok(json!({"sent": true})),
                _ => Err(casca_plugin::Refusal::method_not_found(method)),
            }
        })
    }

    fn work<'a>(&'a self, task: &'a Task) -> Answer<'a, Outcome> {
        Box::pin(async move {
            let me = &task.assignment.node;
            let text = task.assignment.request.text.trim();
            let outcome = match text.split_whitespace().next().unwrap_or_default() {
                "question" => match task.ask("which one?", &["a", "b"]).await {
                    Ok(answer) => Outcome::done(format!("answered: {answer}"), Self::on(me)),
                    Err(e) => Outcome::failed(format!("no answer: {e}")),
                },
                "long" => Self::long(task).await,
                "fail" => Outcome::failed("asked to fail"),
                "send" => {
                    let params = json!({"node": me});
                    match task.call::<Send>(&params).await {
                        Ok(_) => Outcome::done("sent after approval", Self::on(me)),
                        Err(e) => Outcome::failed(format!("not sent: {e}")),
                    }
                }
                _ => Outcome::done(format!("echo: {text}"), Self::on(me)),
            };
            Ok(outcome)
        })
    }
}

/// The example's one vendor method, as a typed call.
struct Send;

impl casca_plugin::proto::methods::Method for Send {
    const NAME: &'static str = Scripted::SEND;
    type Params = Value;
    type Output = Value;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let socket = args
        .next()
        .or_else(|| std::env::var(SOCKET_ENV).ok())
        .unwrap_or_else(|| "casca.sock".into());
    let name = args.next().or_else(|| std::env::var(AGENT_ENV).ok());
    let name = Name::new(name.unwrap_or_else(|| "agent.example".into()))?;
    AgentRunner::new(Arc::new(Scripted))
        .run(socket.as_ref(), name, "1")
        .await?;
    Ok(())
}
