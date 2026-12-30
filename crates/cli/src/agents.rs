//! The subcommands of the agent exchange: list agents and tasks, ask and
//! follow a task, answer its question, cancel it, and decide calls held for
//! approval. Each is a type holding its arguments with its `Run`
//! implementation, as in `commands`. Must not parse the command line or
//! decide exit codes.

use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use casca_client::{Client, Inbox};
use casca_proto::methods::agent::{self, AskParams};
use casca_proto::methods::approval::{self, DecideParams};
use casca_proto::methods::debug::Format;
use casca_proto::methods::event::{self, GetParams, QueryParams, SubscribeParams};
use casca_proto::methods::task::{
    self, AnswerParams, Budget, CancelParams, Evidence, NodeParams, Request, State, TaskInfo,
};
use casca_proto::text::Escaped;
use casca_proto::{Filter, Name, NodeId};
use serde_json::Value;

use crate::commands::{Run, print_lines};
use crate::context::Context;
use crate::output::Output;
use crate::render::{EvidenceLine, TaskSteps};

/// How often `casca ask` re-reads a followed task when no event came.
const FOLLOW_POLL: Duration = Duration::from_secs(1);

/// A task named as `task/<n>` or `<n>`.
#[derive(Debug, Clone)]
pub(crate) struct TaskRef(NodeId);

impl FromStr for TaskRef {
    type Err = String;
    fn from_str(s: &str) -> Result<TaskRef, String> {
        if s.contains('/') {
            s.parse().map(TaskRef)
        } else {
            format!("{}/{s}", task::TASK_PLUGIN).parse().map(TaskRef)
        }
    }
}

impl TaskRef {
    async fn status(&self, client: &Client) -> Result<TaskInfo> {
        let params = NodeParams {
            node: self.0.clone(),
        };
        client
            .call::<task::Status>(&params)
            .await
            .context("calling task.status")
    }

    /// `task/3 working`, after a change.
    async fn report(&self, client: &Client) -> Result<()> {
        let info = self.status(client).await?;
        Output::stdout().line(format_args!("{} {}", info.node, info.state))?;
        Ok(())
    }
}

/// `casca agents`: agents with their role, what they own and their state.
#[derive(clap::Args)]
pub(crate) struct Agents;

impl Run for Agents {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = agent::ListParams {
            format: Format::Text,
        };
        let result = client.call::<agent::List>(&params).await;
        print_lines(result.context("calling agent.list")?)
    }
}

/// `casca tasks`: open tasks, newest first.
#[derive(clap::Args)]
pub(crate) struct Tasks {
    /// Ended tasks too (the newest kept ones)
    #[arg(long)]
    all: bool,
}

impl Run for Tasks {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = task::ListParams {
            all: self.all,
            format: Format::Text,
        };
        let result = client.call::<task::List>(&params).await;
        print_lines(result.context("calling task.list")?)
    }
}

/// `casca ask`: ask an agent, then follow the task to its end.
#[derive(clap::Args)]
pub(crate) struct Ask {
    /// An agent (`agent.tmux`), or a node (`tmux/p0`) whose owner's agent is asked
    target: String,
    #[arg(required = true)]
    words: Vec<String>,
    /// JSON data for the agent, such as ids or paths
    #[arg(long)]
    data: Option<String>,
    /// Time the task may take, e.g. `2m`
    #[arg(long)]
    deadline: Option<jiff::SignedDuration>,
    /// Tokens the task may use
    #[arg(long)]
    tokens: Option<u64>,
    /// Print the task and return at once instead of following it
    #[arg(long)]
    detach: bool,
}

impl Ask {
    fn params(&self) -> Result<AskParams> {
        let data = self.data.as_deref().map(serde_json::from_str);
        let data: Option<Value> = data.transpose().context("--data is not valid JSON")?;
        let deadline_ms = match self.deadline {
            Some(d) => Some(u64::try_from(d.as_millis()).context("--deadline is negative")?),
            None => None,
        };
        let (to, about) = if self.target.contains('/') {
            (None, Some(self.target.parse().map_err(anyhow::Error::msg)?))
        } else {
            (Some(Name::new(self.target.clone())?), None)
        };
        let budget = (deadline_ms.is_some() || self.tokens.is_some()).then_some(Budget {
            deadline_ms,
            tokens: self.tokens,
        });
        Ok(AskParams {
            to,
            about,
            request: Request {
                text: self.words.join(" "),
                data,
            },
            budget,
            done_when: Vec::new(),
            start_when: Vec::new(),
        })
    }

    /// Print each step of the task until it ends; an end other than `done`
    /// is an error. Steps come from re-reading the task on each of its
    /// events, or every [`FOLLOW_POLL`].
    async fn follow(
        client: &Client,
        incoming: &mut Inbox,
        task: TaskRef,
        trace: Name,
    ) -> Result<()> {
        let filter = Filter {
            kind_prefix: Some("task.".into()),
            trace_id: Some(trace),
        };
        let params = SubscribeParams {
            filter: filter.clone(),
            since_id: None,
            tail: None,
        };
        let subscribed = client.call::<event::Subscribe>(&params).await;
        subscribed.context("calling event.subscribe")?;
        let mut out = Output::stdout();
        let mut seen: Option<TaskInfo> = None;
        loop {
            let now = task.status(client).await?;
            let steps = TaskSteps {
                seen: seen.as_ref(),
                now: &now,
            };
            print_lines(steps)?;
            if !now.state.is_open() {
                let evidence = Self::evidence(client, &filter).await;
                if !evidence.is_empty() {
                    out.line(EvidenceLine(&evidence))?;
                }
                return match now.state {
                    State::Done => Ok(()),
                    ended => bail!("{} ended {ended}", now.node),
                };
            }
            seen = Some(now);
            match tokio::time::timeout(FOLLOW_POLL, incoming.recv()).await {
                Err(_quiet) => {}
                Ok(None) => bail!("daemon closed the connection"),
                Ok(Some(_event_or_other)) => {}
            }
        }
    }

    /// The evidence in the payload of the trace's `task.result` event;
    /// none if it has no readable evidence.
    async fn evidence(client: &Client, trace: &Filter) -> Vec<Evidence> {
        let params = QueryParams {
            filter: Filter {
                kind_prefix: Some("task.result".into()),
                trace_id: trace.trace_id.clone(),
            },
            after_id: None,
            limit: Some(1),
            last: true,
        };
        let Some(result) = client
            .call::<event::Query>(&params)
            .await
            .ok()
            .and_then(|q| q.events.into_iter().next())
        else {
            return Vec::new();
        };
        let Ok(got) = client
            .call::<event::Get>(&GetParams { id: result.id })
            .await
        else {
            return Vec::new();
        };
        got.payload
            .and_then(|mut p| p.get_mut("evidence").map(Value::take))
            .and_then(|e| serde_json::from_value(e).ok())
            .unwrap_or_default()
    }
}

impl Run for Ask {
    async fn run(self, ctx: &Context) -> Result<()> {
        let params = self.params()?;
        let (client, mut incoming) = ctx.connect().await?;
        let asked = client
            .call::<agent::Ask>(&params)
            .await
            .context("calling agent.ask")?;
        Output::stdout().line(format_args!(
            "{} {} {} trace {}",
            asked.task,
            asked.agent,
            asked.state,
            Escaped(&asked.trace_id)
        ))?;
        if self.detach {
            return Ok(());
        }
        let trace = Name::new(asked.trace_id).context("trace id from the daemon")?;
        Self::follow(&client, &mut incoming, TaskRef(asked.task), trace).await
    }
}

/// `casca answer`: answer the open question of a task.
#[derive(clap::Args)]
pub(crate) struct Answer {
    task: TaskRef,
    #[arg(required = true)]
    words: Vec<String>,
}

impl Run for Answer {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let info = self.task.status(&client).await?;
        let Some(question) = info.question else {
            bail!("{} has no open question (it is {})", info.node, info.state);
        };
        let params = AnswerParams {
            node: info.node,
            question: question.id,
            text: self.words.join(" "),
        };
        let answered = client.call::<task::Answer>(&params).await;
        answered.context("calling task.answer")?;
        self.task.report(&client).await
    }
}

/// `casca cancel`: end a task; its agent stops working on it.
#[derive(clap::Args)]
pub(crate) struct Cancel {
    task: TaskRef,
    /// Why, for the agent and the log
    #[arg(long, default_value = "")]
    reason: String,
}

impl Run for Cancel {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = CancelParams {
            node: self.task.0.clone(),
            reason: self.reason,
        };
        let cancelled = client.call::<task::Cancel>(&params).await;
        cancelled.context("calling task.cancel")?;
        self.task.report(&client).await
    }
}

/// `casca approvals`: calls held until someone decides.
#[derive(clap::Args)]
pub(crate) struct Approvals;

impl Run for Approvals {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = approval::ListParams {
            format: Format::Text,
        };
        let result = client.call::<approval::List>(&params).await;
        print_lines(result.context("calling approval.list")?)
    }
}

/// `casca approve` and `casca deny`: let a held call go on, or fail it.
#[derive(clap::Args)]
pub(crate) struct Decide {
    /// The id from `casca approvals`
    id: u64,
    /// Why, for the caller and the log
    #[arg(long, default_value = "")]
    reason: String,
}

impl Decide {
    pub(crate) async fn decide(self, ctx: &Context, allow: bool) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = DecideParams {
            id: self.id,
            allow,
            reason: self.reason,
        };
        let decided = client.call::<approval::Decide>(&params).await;
        decided.context("calling approval.decide")?;
        let verdict = if allow { "allowed" } else { "denied" };
        Output::stdout().line(format_args!("approval {} {verdict}", self.id))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_are_named_with_or_without_their_plugin() {
        let id = |s: &str| s.parse::<TaskRef>().map(|t| t.0.to_string());
        assert_eq!(id("7"), Ok("task/7".into()));
        assert_eq!(id("task/7"), Ok("task/7".into()));
        assert!(id("bad id").is_err());
    }

    #[test]
    fn ask_targets_an_agent_or_a_node_and_sets_a_budget_only_when_given() {
        let ask = |target: &str, deadline: Option<&str>| Ask {
            target: target.into(),
            words: vec!["why".into(), "now".into()],
            data: Some(r#"{"id": 4}"#.into()),
            deadline: deadline.map(|d| d.parse().unwrap()),
            tokens: None,
            detach: false,
        };
        let to = ask("agent.tmux", None).params().unwrap();
        assert_eq!(
            (
                to.to.as_deref(),
                to.about,
                to.budget,
                to.request.text.as_str()
            ),
            (Some("agent.tmux"), None, None, "why now")
        );
        let about = ask("tmux/p0", Some("2m")).params().unwrap();
        assert_eq!(
            about.about.as_ref().map(ToString::to_string),
            Some("tmux/p0".into())
        );
        assert_eq!(about.budget.and_then(|b| b.deadline_ms), Some(120_000));
        assert!(about.validate().is_ok());
        assert!(ask("bad name", None).params().is_err());
    }
}
