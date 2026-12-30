//! One task as its agent sees it: the ask, who asks, the budget, and the
//! calls the agent makes while doing it (progress with an outlook, a
//! question and its answer, any call in the task's trace). Must not know
//! how tasks are accepted or ended; that is the runner's (`agent`).

use std::sync::{Mutex, MutexGuard};

use casca_client::{Client, Error};
use casca_proto::Meta;
use casca_proto::methods::Method;
use casca_proto::methods::agent::Assignment;
use casca_proto::methods::task::{self, Answered, Outlook, ProgressParams, QuestionParams, Usage};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Long enough for a held `outward` call: the core's hold, then the call's
/// own deadline, then a margin.
pub const HELD_CALL_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(casca_proto::methods::approval::HOLD_TIMEOUT.as_secs() + 30 + 5);

/// A task being worked on. Every call made through it carries the task's
/// trace, so the core counts it to the task and `casca trace` shows it.
#[derive(Debug)]
pub struct Task {
    /// The ask as the core delivered it: the task's node, the request, what
    /// it is about, and the whole budget.
    pub assignment: Assignment,
    /// The trace, and who asks (`from`) on whose behalf (`for`), as the
    /// core stamped them.
    pub meta: Meta,
    client: Client,
    started: Instant,
    answers: tokio::sync::Mutex<mpsc::Receiver<Answered>>,
    marks: Mutex<Marks>,
}

/// What the task has used, and the last quarter of the budget an outlook
/// was given for.
#[derive(Debug, Default)]
struct Marks {
    usage: Usage,
    reported: u64,
}

impl Task {
    pub(crate) fn new(
        client: Client,
        assignment: Assignment,
        meta: Meta,
        answers: mpsc::Receiver<Answered>,
    ) -> Task {
        Task {
            assignment,
            meta,
            client,
            started: Instant::now(),
            answers: tokio::sync::Mutex::new(answers),
            marks: Mutex::default(),
        }
    }

    fn marks(&self) -> MutexGuard<'_, Marks> {
        self.marks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record what the task has used so far (cumulative, not a delta). Sent
    /// with each progress report and with the result.
    pub fn used(&self, usage: Usage) {
        self.marks().usage = usage;
    }

    pub fn usage(&self) -> Usage {
        self.marks().usage
    }

    /// The quarters of the budget used, the larger of time and tokens:
    /// 4 at the limit, more past it, so that usage over the limit is
    /// reported too.
    fn quarter(&self) -> u64 {
        let budget = self.assignment.budget;
        let part = |used: u64, of: Option<u64>| {
            of.filter(|&of| of > 0)
                .map_or(0, |of| used.saturating_mul(4) / of)
        };
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        part(elapsed, budget.deadline_ms).max(part(self.usage().tokens(), budget.tokens))
    }

    /// Whether another quarter of the budget has been used since the last
    /// outlook: the agent owes a progress report now (docs/agents.md 7).
    pub fn outlook_due(&self) -> bool {
        self.quarter() > self.marks().reported
    }

    /// Report progress with an honest outlook.
    pub async fn progress(&self, text: &str, outlook: Outlook) -> Result<(), Error> {
        let quarter = self.quarter();
        let params = ProgressParams {
            task: self.assignment.task.clone(),
            text: text.into(),
            outlook: Some(outlook),
            usage: Some(self.usage()),
        };
        self.call::<task::Progress>(&params).await?;
        let mut marks = self.marks();
        marks.reported = marks.reported.max(quarter);
        Ok(())
    }

    /// Ask the requester and wait for the answer. The wait ends with the
    /// task: if it is cancelled meanwhile, the work is dropped here.
    pub async fn ask(&self, text: &str, options: &[&str]) -> Result<String, Error> {
        let params = QuestionParams {
            task: self.assignment.task.clone(),
            text: text.into(),
            options: options.iter().map(|&o| o.into()).collect(),
        };
        let asked = self.call::<task::Ask>(&params).await?;
        let mut answers = self.answers.lock().await;
        while let Some(answer) = answers.recv().await {
            if answer.question == asked.question {
                return Ok(answer.text);
            }
        }
        Err(Error::Closed)
    }

    /// Any call, in the task's trace: typed calls on nodes, an ask of
    /// another agent (which becomes a sub-task), an `outward` call the core
    /// holds for approval.
    /// It waits the client's request timeout; use `request_within` for a
    /// call the core may hold for approval.
    pub async fn call<M: Method>(&self, params: &M::Params) -> Result<M::Output, Error> {
        let params = serde_json::to_value(params).map_err(Error::Json)?;
        serde_json::from_value(self.request(M::NAME, params).await?).map_err(Error::Json)
    }

    /// `call` by method name, for methods known only at run time (from a
    /// manifest, or vendor `x-*` methods).
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, Error> {
        self.client.request(method, self.traced(params)).await
    }

    /// `request` waiting up to `timeout`: for an `outward` call, give it
    /// `HELD_CALL_TIMEOUT` so the person has the core's whole hold to decide.
    pub async fn request_within(
        &self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Value, Error> {
        self.client
            .request_within(method, self.traced(params), timeout)
            .await
    }

    /// `params` with this task's trace context in `_meta`.
    fn traced(&self, mut params: Value) -> Value {
        if let Value::Object(map) = &mut params {
            Meta {
                trace_id: self.meta.trace_id.clone(),
                parent_id: self.meta.parent_id,
                ..Meta::default()
            }
            .write_to(map);
        }
        params
    }
}
