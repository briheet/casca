//! The task book: every task an `agent.ask` created, open or recently
//! ended, with the rules of its life: who may report on it, what a report
//! may change, when its budget runs out and when an outlook is due. Plain
//! state under one lock; the router writes the events and sends the
//! messages. Must not know about connections or the event log
//! (docs/agents.md).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use casca_proto::methods::task::{
    self, AnswerParams, Budget, Outlook, ProgressParams, Question, QuestionParams, Request, State,
    TASK_PLUGIN, TaskInfo, Usage,
};
use casca_proto::{Filter, Interface, Name, Node, NodeId, RpcError, codes};
use tokio::time::Instant;

/// Most open tasks, daemon-wide, and per agent.
pub(crate) const MAX_OPEN_TASKS: usize = 64;
pub(crate) const MAX_OPEN_PER_AGENT: usize = 8;
/// Ended tasks kept for `task.list` and the tree; older ones are only in
/// the event log.
pub(crate) const MAX_ENDED_TASKS: usize = 64;
/// Most questions one task may ask.
pub(crate) const MAX_QUESTIONS: u32 = 16;
/// Bytes of request text a task's node label and `TaskInfo` show.
const SHOWN_TEXT_BYTES: usize = 200;

/// One task.
#[derive(Debug, Clone)]
pub(crate) struct Task {
    pub(crate) n: u64,
    pub(crate) state: State,
    pub(crate) agent: Name,
    pub(crate) agent_client: u64,
    pub(crate) asked_by: String,
    pub(crate) asked_by_client: u64,
    pub(crate) on_behalf_of: String,
    pub(crate) about: Option<NodeId>,
    pub(crate) request: Request,
    /// Both fields set.
    pub(crate) budget: Budget,
    pub(crate) usage: Usage,
    pub(crate) done_when: Vec<Filter>,
    pub(crate) start_when: Vec<Filter>,
    /// Set once `task.created` is written.
    pub(crate) trace_id: String,
    pub(crate) created_event: i64,
    pub(crate) started: Instant,
    question: Option<Question>,
    questions: u32,
    outlook: Option<Outlook>,
    /// Quarters of the budget passed, and whether an outlook came in the
    /// current quarter.
    marks: u8,
    outlook_in_quarter: bool,
    pub(crate) last: String,
}

/// What a new task starts from.
#[derive(Debug)]
pub(crate) struct NewTask {
    pub(crate) agent: Name,
    pub(crate) agent_client: u64,
    pub(crate) asked_by: String,
    pub(crate) asked_by_client: u64,
    pub(crate) on_behalf_of: String,
    pub(crate) about: Option<NodeId>,
    pub(crate) request: Request,
    pub(crate) budget: Budget,
    pub(crate) done_when: Vec<Filter>,
    pub(crate) start_when: Vec<Filter>,
}

/// The open task on a trace that a sub-ask continues.
#[derive(Debug)]
pub(crate) struct Parent {
    pub(crate) on_behalf_of: String,
    /// What is left of its budget: time from now, tokens unused.
    pub(crate) left: Budget,
}

/// Something the sweep found.
#[derive(Debug)]
pub(crate) enum Due {
    /// The deadline passed: the task has been ended `out_of_budget`.
    Deadline(Task),
    /// A quarter of the budget passed without an outlook.
    OutlookMissing(Task, u8),
    /// A waiting task whose `start_when` should be checked.
    Waiting(Task),
}

#[derive(Debug, Default)]
pub(crate) struct Tasks(Mutex<Book>);

#[derive(Debug, Default)]
struct Book {
    next: u64,
    tasks: BTreeMap<u64, Task>,
    /// Ended tasks, oldest first.
    ended: VecDeque<u64>,
}

impl Task {
    fn deadline(&self) -> Instant {
        let ms = self.budget.deadline_ms.unwrap_or(task::DEFAULT_DEADLINE_MS);
        self.started + Duration::from_millis(ms)
    }

    pub(crate) fn node_id(&self) -> NodeId {
        NodeId::new(TASK_PLUGIN.into(), Self::local(self.n))
    }

    fn local(n: u64) -> Name {
        // Digits are always a valid name.
        Name::new(n.to_string()).unwrap_or_else(|_digits| "0".into())
    }

    /// The actor of the agent's connection.
    pub(crate) fn agent_actor(&self) -> String {
        format!("{}#{}", self.agent, self.agent_client)
    }

    /// The text cut to `max` bytes at a character boundary.
    pub(crate) fn cut(text: &str, max: usize) -> String {
        let end = (0..=max.min(text.len()))
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        text.get(..end).unwrap_or_default().to_string()
    }

    pub(crate) fn info(&self, now: Instant) -> TaskInfo {
        TaskInfo {
            node: self.node_id(),
            state: self.state,
            agent: self.agent.clone(),
            asked_by: self.asked_by.clone(),
            on_behalf_of: self.on_behalf_of.clone(),
            about: self.about.clone(),
            text: Self::cut(&self.request.text, SHOWN_TEXT_BYTES),
            trace_id: self.trace_id.clone(),
            age_ms: u64::try_from(now.duration_since(self.started).as_millis()).unwrap_or(u64::MAX),
            budget: self.budget,
            usage: self.usage,
            outlook: self.outlook,
            question: self.question.clone(),
            last: self.last.clone(),
        }
    }

    /// The node `task/<n>`; its label is one escaped-safe line.
    fn node(&self) -> Node {
        let text: String = self
            .request
            .text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let label = format!("{} {}: {text}", self.state, self.agent);
        Node::new(Self::local(self.n), "task".into(), Self::cut(&label, 120))
            .with(Interface::of::<task::V1>())
    }

    /// `NOT_ALLOWED` unless `client` is the agent doing this task, and
    /// `TASK_ENDED` once it has ended.
    pub(crate) fn reporter(&self, client: u64) -> Result<(), RpcError> {
        if client != self.agent_client {
            return Err(RpcError::not_allowed(format!(
                "{} is {}'s task",
                self.node_id(),
                self.agent
            )));
        }
        self.open()
    }

    fn open(&self) -> Result<(), RpcError> {
        if !self.state.is_open() {
            return Err(RpcError::new(
                codes::TASK_ENDED,
                format!("{} has ended: {}", self.node_id(), self.state),
            ));
        }
        Ok(())
    }

    /// Whether `client` may answer, cancel: the asker, or a steerer.
    pub(crate) fn steerable_by(&self, client: u64, steerer: bool) -> Result<(), RpcError> {
        if !steerer && client != self.asked_by_client {
            return Err(RpcError::not_allowed(format!(
                "only {} (who asked), the person or the operator may steer {}",
                self.asked_by,
                self.node_id()
            )));
        }
        self.open()
    }

    /// Why the task is over budget, if it is.
    fn over_budget(&self) -> Option<String> {
        let budget = self.budget.tokens?;
        (self.usage.tokens() > budget).then(|| {
            format!(
                "used {} tokens of a budget of {budget}",
                self.usage.tokens()
            )
        })
    }

    /// The quarter of the budget reached: the larger of time and tokens,
    /// at most 3 (the fourth ends the task).
    fn quarter(&self, now: Instant) -> u8 {
        let total = self
            .deadline()
            .duration_since(self.started)
            .as_millis()
            .max(1);
        let time = 4 * now.duration_since(self.started).as_millis() / total;
        let tokens = self.budget.tokens.map_or(0, |budget| {
            u128::from(self.usage.tokens()) * 4 / u128::from(budget.max(1))
        });
        u8::try_from(time.max(tokens).min(3)).unwrap_or(3)
    }

    /// The quarter that just ended without an outlook, if one did. Each
    /// quarter of the budget must contain at least one outlook.
    fn outlook_check(&mut self, now: Instant) -> Option<u8> {
        let quarter = self.quarter(now);
        if quarter <= self.marks {
            return None;
        }
        let missed = !self.outlook_in_quarter;
        self.marks = quarter;
        self.outlook_in_quarter = false;
        missed.then_some(quarter)
    }

    /// Apply a progress report. Returns the quarter missed without an
    /// outlook, if this report shows one passed, and why the task is now
    /// over budget, if it is.
    pub(crate) fn progress(
        &mut self,
        p: &ProgressParams,
        now: Instant,
    ) -> (Option<u8>, Option<String>) {
        if let Some(usage) = p.usage {
            self.usage = usage;
        }
        if let Some(outlook) = p.outlook {
            self.outlook = Some(outlook);
            self.outlook_in_quarter = true;
        }
        self.last = Self::cut(&p.text, SHOWN_TEXT_BYTES);
        (self.outlook_check(now), self.over_budget())
    }

    pub(crate) fn question(&mut self, p: &QuestionParams) -> Result<u32, RpcError> {
        if self.state == State::NeedsAnswer {
            return Err(RpcError::invalid_params(
                "a question is already open; wait for its answer",
            ));
        }
        if self.questions == MAX_QUESTIONS {
            return Err(RpcError::new(
                codes::LIMIT_EXCEEDED,
                format!("a task may ask at most {MAX_QUESTIONS} questions"),
            ));
        }
        self.questions += 1;
        self.question = Some(Question {
            id: self.questions,
            text: p.text.clone(),
            options: p.options.clone(),
        });
        self.state = State::NeedsAnswer;
        Ok(self.questions)
    }

    pub(crate) fn answer(&mut self, p: &AnswerParams) -> Result<(), RpcError> {
        match &self.question {
            Some(q) if q.id == p.question && self.state == State::NeedsAnswer => {
                self.question = None;
                self.state = State::Working;
                Ok(())
            }
            _ => Err(RpcError::invalid_params(format!(
                "{} has no open question {}",
                self.node_id(),
                p.question
            ))),
        }
    }

    /// The usage a result reports, and why that is over budget if it is.
    pub(crate) fn final_usage(&mut self, usage: Usage) -> Option<String> {
        self.usage = usage;
        self.over_budget()
    }

    fn end(&mut self, state: State, last: &str) {
        self.state = state;
        self.question = None;
        self.last = Self::cut(last, SHOWN_TEXT_BYTES);
    }
}

impl Tasks {
    fn lock(&self) -> MutexGuard<'_, Book> {
        self.0
            .lock()
            .expect("task-book mutex poisoned: a thread panicked while holding it")
    }

    /// Add a task (`pending`, or `waiting` with `start_when`), within the caps.
    pub(crate) fn create(&self, new: NewTask, now: Instant) -> Result<Task, RpcError> {
        let mut book = self.lock();
        let open: Vec<&Task> = book.tasks.values().filter(|t| t.state.is_open()).collect();
        let full = |what: String| Err(RpcError::new(codes::LIMIT_EXCEEDED, what));
        if open.len() >= MAX_OPEN_TASKS {
            return full(format!("{MAX_OPEN_TASKS} tasks are open"));
        }
        if open
            .iter()
            .filter(|t| t.agent_client == new.agent_client)
            .count()
            >= MAX_OPEN_PER_AGENT
        {
            return full(format!("{} has {MAX_OPEN_PER_AGENT} open tasks", new.agent));
        }
        book.next += 1;
        let state = if new.start_when.is_empty() {
            State::Pending
        } else {
            State::Waiting
        };
        let task = Task {
            n: book.next,
            state,
            agent: new.agent,
            agent_client: new.agent_client,
            asked_by: new.asked_by,
            asked_by_client: new.asked_by_client,
            on_behalf_of: new.on_behalf_of,
            about: new.about,
            request: new.request,
            budget: new.budget,
            usage: Usage::default(),
            done_when: new.done_when,
            start_when: new.start_when,
            trace_id: String::new(),
            created_event: 0,
            started: now,
            question: None,
            questions: 0,
            outlook: None,
            marks: 0,
            outlook_in_quarter: false,
            last: String::new(),
        };
        book.tasks.insert(task.n, task.clone());
        Ok(task)
    }

    /// Record where `task.created` was written.
    pub(crate) fn attach(&self, n: u64, trace_id: String, event: i64) {
        if let Some(task) = self.lock().tasks.get_mut(&n) {
            task.trace_id = trace_id;
            task.created_event = event;
        }
    }

    /// Forget a task whose `task.created` could not be written.
    pub(crate) fn discard(&self, n: u64) {
        self.lock().tasks.remove(&n);
    }

    /// Change task `n` with `change`; `NO_NODE` if there is no such task.
    /// Returns the task as changed, with the change's output.
    pub(crate) fn update<T>(
        &self,
        node: &NodeId,
        change: impl FnOnce(&mut Task) -> Result<T, RpcError>,
    ) -> Result<(Task, T), RpcError> {
        let mut book = self.lock();
        let task = Self::number_of(node)
            .and_then(|n| book.tasks.get_mut(&n))
            .ok_or_else(|| RpcError::no_node(node))?;
        let output = change(task)?;
        Ok((task.clone(), output))
    }

    fn number_of(node: &NodeId) -> Option<u64> {
        (node.plugin == TASK_PLUGIN)
            .then(|| node.local.parse().ok())
            .flatten()
    }

    /// End an open task: `None` if it had already ended.
    pub(crate) fn end(&self, n: u64, state: State, last: &str) -> Option<Task> {
        let mut book = self.lock();
        let task = book.tasks.get_mut(&n).filter(|t| t.state.is_open())?;
        task.end(state, last);
        let ended = task.clone();
        book.ended.push_back(n);
        while book.ended.len() > MAX_ENDED_TASKS {
            if let Some(old) = book.ended.pop_front() {
                book.tasks.remove(&old);
            }
        }
        Some(ended)
    }

    /// Mark a pending or waiting task as accepted (`working`).
    pub(crate) fn accept(&self, n: u64) -> Option<Task> {
        let mut book = self.lock();
        let task = book
            .tasks
            .get_mut(&n)
            .filter(|t| matches!(t.state, State::Pending | State::Waiting))?;
        task.state = State::Working;
        Some(task.clone())
    }

    /// Mark a waiting task pending: its ask is being delivered.
    pub(crate) fn release(&self, n: u64) -> Option<Task> {
        let mut book = self.lock();
        let task = book
            .tasks
            .get_mut(&n)
            .filter(|t| t.state == State::Waiting)?;
        task.state = State::Pending;
        Some(task.clone())
    }

    /// The open task that `client` is doing on `trace`: what a call it
    /// makes on that trace continues.
    pub(crate) fn parent(&self, client: u64, trace: &str, now: Instant) -> Option<Parent> {
        let book = self.lock();
        let task = book
            .tasks
            .values()
            .find(|t| t.agent_client == client && t.trace_id == trace && t.state.is_open())?;
        let time = task.deadline().saturating_duration_since(now).as_millis();
        let tokens = task
            .budget
            .tokens
            .map(|b| b.saturating_sub(task.usage.tokens()));
        Some(Parent {
            on_behalf_of: task.on_behalf_of.clone(),
            left: Budget {
                deadline_ms: Some(u64::try_from(time).unwrap_or(u64::MAX)),
                tokens,
            },
        })
    }

    /// End every open task `client` was doing; they are returned ended.
    /// `why` says why, from the task as it was.
    pub(crate) fn agent_gone(&self, client: u64, why: impl Fn(&Task) -> String) -> Vec<Task> {
        let open: Vec<(u64, String)> = self
            .lock()
            .tasks
            .values()
            .filter(|t| t.agent_client == client && t.state.is_open())
            .map(|t| (t.n, why(t)))
            .collect();
        open.into_iter()
            .filter_map(|(n, why)| self.end(n, State::Failed, &why))
            .collect()
    }

    /// What the sweep must act on at `now`. Tasks past their deadline are
    /// ended here.
    pub(crate) fn due(&self, now: Instant) -> Vec<Due> {
        let mut due = Vec::new();
        let mut expired = Vec::new();
        {
            let mut book = self.lock();
            for task in book.tasks.values_mut().filter(|t| t.state.is_open()) {
                if now >= task.deadline() {
                    expired.push(task.n);
                } else if task.state == State::Waiting {
                    due.push(Due::Waiting(task.clone()));
                } else if let Some(quarter) = task.outlook_check(now) {
                    due.push(Due::OutlookMissing(task.clone(), quarter));
                }
            }
        }
        for n in expired {
            let ms = self
                .lock()
                .tasks
                .get(&n)
                .and_then(|t| t.budget.deadline_ms)
                .unwrap_or_default();
            let why = format!("deadline of {ms}ms passed");
            if let Some(task) = self.end(n, State::OutOfBudget, &why) {
                due.push(Due::Deadline(task));
            }
        }
        due
    }

    /// Tasks `client` may see (all with `None`), newest first, at most
    /// `limit`; and whether more were left out.
    pub(crate) fn list(
        &self,
        seen_by: Option<u64>,
        all: bool,
        limit: usize,
        now: Instant,
    ) -> (Vec<TaskInfo>, bool) {
        let book = self.lock();
        let mut shown = book
            .tasks
            .values()
            .rev()
            .filter(|t| all || t.state.is_open())
            .filter(|t| seen_by.is_none_or(|c| t.agent_client == c || t.asked_by_client == c));
        let tasks: Vec<TaskInfo> = shown.by_ref().take(limit).map(|t| t.info(now)).collect();
        (tasks, shown.next().is_some())
    }

    /// The task nodes `client` may see (all with `None`), oldest first.
    pub(crate) fn nodes(&self, seen_by: Option<u64>) -> Vec<Node> {
        self.lock()
            .tasks
            .values()
            .filter(|t| seen_by.is_none_or(|c| t.agent_client == c || t.asked_by_client == c))
            .map(Task::node)
            .collect()
    }

    /// The traces of the tasks `client` does or asked for.
    pub(crate) fn traces(&self, client: u64) -> HashSet<String> {
        self.lock()
            .tasks
            .values()
            .filter(|t| t.agent_client == client || t.asked_by_client == client)
            .map(|t| t.trace_id.clone())
            .collect()
    }

    /// Open tasks per agent participant id.
    pub(crate) fn open_per_agent(&self) -> HashMap<Name, usize> {
        let mut counts = HashMap::new();
        for task in self.lock().tasks.values().filter(|t| t.state.is_open()) {
            *counts.entry(task.agent.clone()).or_default() += 1;
        }
        counts
    }

    /// Task `n` as it is now.
    pub(crate) fn number(&self, n: u64) -> Option<Task> {
        self.lock().tasks.get(&n).cloned()
    }

    /// A task as it is now.
    pub(crate) fn get(&self, node: &NodeId) -> Option<Task> {
        let n = Self::number_of(node)?;
        self.lock().tasks.get(&n).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_task(budget: Budget) -> NewTask {
        NewTask {
            agent: "agent.a".into(),
            agent_client: 2,
            asked_by: "casca#1".into(),
            asked_by_client: 1,
            on_behalf_of: "casca#1".into(),
            about: None,
            request: Request {
                text: "do it".into(),
                data: None,
            },
            budget,
            done_when: vec![],
            start_when: vec![],
        }
    }

    fn progress(outlook: Option<Outlook>, tokens: u64) -> ProgressParams {
        ProgressParams {
            task: "task/1".parse().unwrap(),
            text: "step".into(),
            outlook,
            usage: Some(Usage {
                tokens_in: tokens,
                ..Usage::default()
            }),
        }
    }

    #[test]
    fn budgets_outlooks_and_caps_follow_the_rules() {
        let tasks = Tasks::default();
        let t0 = Instant::now();
        let budget = Budget {
            deadline_ms: Some(4000),
            tokens: Some(1000),
        };
        let task = tasks.create(new_task(budget), t0).unwrap();
        let id = task.node_id();
        assert_eq!(
            (id.to_string().as_str(), task.state),
            ("task/1", State::Pending)
        );
        assert!(tasks.accept(1).is_some());
        assert!(task.reporter(1).is_err(), "only the agent reports");

        // An outlook in the first quarter: crossing 25% is fine.
        let report = |p, at| tasks.update(&id, |t| Ok(t.progress(&p, at))).unwrap().1;
        assert_eq!(
            report(progress(Some(Outlook::OnTrack), 100), t0),
            (None, None)
        );
        assert_eq!(report(progress(None, 300), t0), (None, None));
        // The second quarter ends (by tokens) without one: reported once.
        assert_eq!(report(progress(None, 500), t0), (Some(2), None));
        assert_eq!(report(progress(None, 550), t0), (None, None));
        // By time: 3 s of 4 s is the third mark, and no outlook came.
        assert!(matches!(
            tasks.due(t0 + Duration::from_millis(3000)).as_slice(),
            [Due::OutlookMissing(_, 3)]
        ));
        let over = report(progress(Some(Outlook::AtRisk), 1001), t0).1;
        assert_eq!(
            over.as_deref(),
            Some("used 1001 tokens of a budget of 1000")
        );

        // The deadline ends it, once.
        let due = tasks.due(t0 + Duration::from_millis(4000));
        assert!(matches!(due.as_slice(), [Due::Deadline(t)] if t.state == State::OutOfBudget));
        assert!(tasks.due(t0 + Duration::from_secs(9)).is_empty());
        let ended = tasks.update(&id, |t| t.reporter(2)).unwrap_err();
        assert_eq!(ended.code, codes::TASK_ENDED);

        for _ in 0..MAX_OPEN_PER_AGENT {
            tasks.create(new_task(budget), t0).unwrap();
        }
        let full = tasks.create(new_task(budget), t0).unwrap_err();
        assert_eq!(full.code, codes::LIMIT_EXCEEDED);
    }

    #[test]
    fn questions_are_answered_once_and_ended_tasks_are_capped() {
        let tasks = Tasks::default();
        let now = Instant::now();
        let task = tasks.create(new_task(Budget::default()), now).unwrap();
        let id = task.node_id();
        tasks.accept(task.n);
        let ask = QuestionParams {
            task: id.clone(),
            text: "which?".into(),
            options: vec![],
        };
        assert_eq!(tasks.update(&id, |t| t.question(&ask)).unwrap().1, 1);
        assert!(tasks.update(&id, |t| t.question(&ask)).is_err());
        let answer = |question| AnswerParams {
            node: id.clone(),
            question,
            text: "a".into(),
        };
        assert!(tasks.update(&id, |t| t.answer(&answer(2))).is_err());
        let (task, ()) = tasks.update(&id, |t| t.answer(&answer(1))).unwrap();
        assert_eq!(task.state, State::Working);
        assert!(tasks.update(&id, |t| t.answer(&answer(1))).is_err());

        for _ in 0..=MAX_ENDED_TASKS {
            let t = tasks.create(new_task(Budget::default()), now).unwrap();
            tasks.end(t.n, State::Cancelled, "x");
        }
        assert!(tasks.get(&id).is_some(), "still open");
        let (all, _) = tasks.list(None, true, 1000, now);
        assert_eq!(all.len(), MAX_ENDED_TASKS + 1);
    }
}
