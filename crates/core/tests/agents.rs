//! End-to-end tests of the agent exchange: a real daemon with manifests in
//! its home, fake agents and plugins written here on the bare client, and
//! the person as a CLI client. Each failure is also checked to be readable
//! from `debug.problems` and `debug.trace` alone.

use std::future::Future;
use std::time::Duration;

use casca_client::{Client, Error, Inbox, Incoming};
use casca_core::{DB_FILE, Daemon as Core, SOCKET_FILE, Store};
use casca_proto::methods::Method;
use casca_proto::methods::agent::{self, Assignment};
use casca_proto::methods::debug::{self, Format, ProblemsParams, Rendered, TraceParams};
use casca_proto::methods::event::{EVENT_NOTIFICATION, Query, QueryResult, Subscribe};
use casca_proto::methods::node::{Publish, PublishParams, Tree, TreeParams};
use casca_proto::methods::task::{self, ANSWERED_NOTIFICATION, ENDED_NOTIFICATION, TaskInfo};
use casca_proto::methods::{approval, gui, terminal};
use casca_proto::{ClientKind, Effect, Event, Interface, Node, Supported, codes};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Bound every test; on a timeout the daemon's diagnostics are printed.
#[expect(clippy::panic, reason = "a test that times out must fail")]
async fn timed<F: Future>(f: F) -> F::Output {
    match tokio::time::timeout(Duration::from_secs(20), f).await {
        Ok(output) => output,
        Err(_elapsed) => panic!("test timed out"),
    }
}

/// A wait for something the daemon does on its own (a deadline).
#[expect(clippy::panic, reason = "a wait that never ends must fail")]
async fn within<F: Future>(what: &str, f: F) -> F::Output {
    match tokio::time::timeout(Duration::from_secs(10), f).await {
        Ok(output) => output,
        Err(_elapsed) => panic!("{what} did not happen within 10s"),
    }
}

struct Daemon {
    dir: tempfile::TempDir,
    _stop: (oneshot::Sender<()>, JoinHandle<anyhow::Result<()>>),
}

impl Daemon {
    /// A daemon whose home holds these manifests (`name`, JSON).
    async fn start(manifests: &[(&str, Value)]) -> Daemon {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("a")
            .permissions(private)
            .tempdir()
            .expect("temp dir");
        let listener = Core::bind(dir.path()).await.expect("bind");
        let manifest_dir = dir.path().join("manifests");
        std::fs::create_dir(&manifest_dir).expect("manifest dir");
        for (file, manifest) in manifests {
            let text = serde_json::to_vec(manifest).expect("json");
            std::fs::write(manifest_dir.join(format!("{file}.json")), text).expect("write");
        }
        let core = Core::open(dir.path()).expect("open");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        Daemon {
            dir,
            _stop: (stop, task),
        }
    }

    async fn connect(&self, name: &str, kind: ClientKind) -> (Client, Inbox) {
        let (client, inbox) = Client::connect(self.dir.path().join(SOCKET_FILE))
            .await
            .expect("connect");
        client
            .hello(name.parse().expect("name"), kind, vec![])
            .await
            .expect("hello");
        (client, inbox)
    }

    /// The person: a CLI without a manifest.
    async fn person(&self) -> Client {
        self.connect("casca", ClientKind::Cli).await.0
    }

    /// Wait for the first event of `kind` in `trace` (past or future).
    async fn event(&self, kind: &str, trace: &str) -> Event {
        let (watcher, mut inbox) = self.connect("watcher", ClientKind::Adapter).await;
        let params = json!({"filter": {"kind_prefix": kind, "trace_id": trace}, "since_id": 0});
        watcher
            .request(Subscribe::NAME, params)
            .await
            .expect("subscribe");
        within(kind, async {
            loop {
                if let Some(Incoming::Notification { method, params }) = inbox.recv().await
                    && method == EVENT_NOTIFICATION
                {
                    return serde_json::from_value(params).expect("event");
                }
            }
        })
        .await
    }

    /// `casca problems` as text.
    async fn problems(&self) -> String {
        self.person()
            .await
            .call::<debug::Problems>(&ProblemsParams {
                since_ms: None,
                format: Format::Text,
            })
            .await
            .expect("problems")
            .to_string()
    }

    /// What a person reading only `casca problems` and `casca trace` sees.
    async fn diagnosis(&self, trace: &str) -> (String, String) {
        let problems = self.problems().await;
        let person = self.person().await;
        let trace = person
            .call::<debug::Trace>(&TraceParams {
                id: trace.parse().expect("trace"),
                format: Format::Text,
            })
            .await
            .expect("trace");
        (problems, trace.to_string())
    }

    #[expect(
        clippy::print_stderr,
        reason = "a failing test prints the daemon's last events"
    )]
    fn dump(&self) {
        if let Ok(store) = Store::open(&self.dir.path().join(DB_FILE)) {
            for e in store
                .query(&Default::default(), None, 40, true)
                .unwrap_or_default()
            {
                eprintln!("  #{} {} {} {}", e.id, e.actor, e.kind, e.summary);
            }
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.dump();
        }
    }
}

fn agent_manifest(name: &str, owns: &[&str]) -> (String, Value) {
    (
        name.to_string(),
        json!({"name": name, "kind": "agent", "role": "test agent", "owns": owns}),
    )
}

/// A fake agent on the bare client: publishes `self` with agent@1 plus
/// `extra` interfaces, and answers what the test tells it to.
struct Agent {
    client: Client,
    inbox: Inbox,
}

impl Agent {
    async fn join(daemon: &Daemon, name: &str, extra: Vec<Interface>) -> Agent {
        let (client, inbox) = daemon.connect(name, ClientKind::Agent).await;
        let mut node = Node::new("self".into(), "agent".into(), name.to_string())
            .with(Interface::of::<agent::V1>());
        for interface in extra {
            node = node.with(interface);
        }
        client
            .call::<Publish>(&PublishParams { roots: vec![node] })
            .await
            .expect("publish self");
        Agent { client, inbox }
    }

    /// The next request; with its id, method and params.
    async fn request(&mut self) -> (Value, String, Value) {
        within("a request to the agent", async {
            loop {
                match self.inbox.recv().await.expect("agent connection open") {
                    Incoming::Request { id, method, params } => return (id, method, params),
                    Incoming::Notification { .. } => {}
                }
            }
        })
        .await
    }

    /// The next notification with this method.
    async fn notified(&mut self, wanted: &str) -> Value {
        within(wanted, async {
            loop {
                if let Some(Incoming::Notification { method, params }) = self.inbox.recv().await
                    && method == wanted
                {
                    return params;
                }
            }
        })
        .await
    }

    /// Take the next ask; returns it with its `_meta`.
    async fn accept(&mut self) -> (Assignment, Value) {
        let (id, method, params) = self.request().await;
        assert_eq!(method, agent::Ask::NAME);
        self.client
            .respond(id, Ok(json!({})))
            .await
            .expect("respond");
        let meta = params.get("_meta").cloned().unwrap_or_default();
        (serde_json::from_value(params).expect("assignment"), meta)
    }

    async fn report(&self, method: &str, params: Value) -> Result<Value, Error> {
        self.client.request(method, params).await
    }
}

async fn ask(client: &Client, params: Value) -> Result<agent::AskResult, Error> {
    let result = client.request(agent::Ask::NAME, params).await?;
    Ok(serde_json::from_value(result).expect("ask result"))
}

async fn status(client: &Client, task: &str) -> TaskInfo {
    let result = client
        .request(task::Status::NAME, json!({"node": task}))
        .await
        .expect("task.status");
    serde_json::from_value(result).expect("task info")
}

fn code(result: Result<impl std::fmt::Debug, Error>) -> i64 {
    match result {
        Err(Error::Rpc(e)) => Some(e.code),
        _ => None,
    }
    .expect("expected an rpc error")
}

fn kinds(events: &[Event]) -> Vec<&str> {
    events.iter().map(|e| e.kind.as_str()).collect()
}

async fn trace_events(client: &Client, trace: &str) -> Vec<Event> {
    let result = client
        .request(Query::NAME, json!({"filter": {"trace_id": trace}}))
        .await
        .expect("query");
    serde_json::from_value::<QueryResult>(result)
        .expect("events")
        .events
}

/// F: an ask about a node reaches the agent whose manifest owns the node's
/// plugin and no other; the core stamps who asks and for whom.
#[tokio::test]
async fn an_ask_about_a_node_reaches_its_owner_only() {
    timed(async {
        let (a, b) = (
            agent_manifest("agent.tmux", &["tmux"]),
            agent_manifest("agent.web", &["web"]),
        );
        let daemon = Daemon::start(&[(&a.0, a.1), (&b.0, b.1)]).await;
        let mut tmux = Agent::join(&daemon, "agent.tmux", vec![]).await;
        let _web = Agent::join(&daemon, "agent.web", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"about": "tmux/p0", "request": {"text": "why did it fail?"},
            "_meta": {"from": "operator#1", "for": "operator#1"}}),
        )
        .await
        .expect("ask");
        assert_eq!(
            (asked.agent.as_str(), asked.task.to_string().as_str()),
            ("agent.tmux", "task/1")
        );
        let (assignment, meta) = tmux.accept().await;
        assert_eq!(
            assignment.about.map(|a| a.to_string()).as_deref(),
            Some("tmux/p0")
        );
        assert_eq!(
            assignment.budget.deadline_ms,
            Some(task::DEFAULT_DEADLINE_MS)
        );
        // Stamped by the core: the forged `_meta` of the ask is not used.
        assert!(
            meta["from"]
                .as_str()
                .is_some_and(|f| f.starts_with("casca#")),
            "{meta}"
        );
        assert_eq!(meta["from"], meta["for"]);
        assert_eq!(meta["trace_id"], json!(asked.trace_id));

        let accepted = daemon.event("task.accepted", &asked.trace_id).await;
        assert!(accepted.actor.starts_with("agent.tmux#"));
        let deliveries: Vec<String> = trace_events(&person, &asked.trace_id)
            .await
            .into_iter()
            .filter(|e| e.kind == "rpc.call")
            .map(|e| e.summary)
            .collect();
        assert_eq!(deliveries, ["agent.ask -> agent.tmux"]);
        assert_eq!(status(&person, "task/1").await.state, task::State::Working);
    })
    .await
}

/// F: ownership comes only from a manifest. An agent without one owns
/// nothing; a hello that contradicts a manifest, or repeats one, is refused.
#[tokio::test]
async fn a_participant_without_a_manifest_cannot_own() {
    timed(async {
        let a = agent_manifest("agent.tmux", &["tmux"]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let person = daemon.person().await;
        // A plain agent connects and publishes; it is still not the owner.
        let mut rogue = Agent::join(&daemon, "agent.rogue", vec![]).await;
        let refused = ask(
            &person,
            json!({"about": "tmux/p0", "request": {"text": "x"}}),
        )
        .await;
        let Err(Error::Rpc(e)) = refused else {
            panic!("expected a refusal")
        };
        assert_eq!(e.code, codes::NO_PROVIDER);
        assert!(
            e.message
                .contains("agent.tmux owns tmux by its manifest but is not connected"),
            "{}",
            e.message
        );
        let unowned = ask(
            &person,
            json!({"about": "rogue/x", "request": {"text": "x"}}),
        )
        .await;
        assert_eq!(code(unowned), codes::NO_PROVIDER);
        // It can still be asked by name, as a plain agent.
        ask(
            &person,
            json!({"to": "agent.rogue", "request": {"text": "hi"}}),
        )
        .await
        .expect("ask by name");
        rogue.accept().await;

        // The manifest's name with the wrong kind is refused, and so is a second connection.
        let (impostor, _) = Client::connect(daemon.dir.path().join(SOCKET_FILE))
            .await
            .expect("connect");
        let wrong = impostor
            .hello(
                "agent.tmux".parse().expect("name"),
                ClientKind::Plugin,
                vec![],
            )
            .await;
        assert_eq!(code(wrong), codes::NOT_ALLOWED);
        let _owner = Agent::join(&daemon, "agent.tmux", vec![]).await;
        let (twin, _) = Client::connect(daemon.dir.path().join(SOCKET_FILE))
            .await
            .expect("connect");
        let again = twin
            .hello(
                "agent.tmux".parse().expect("name"),
                ClientKind::Agent,
                vec![],
            )
            .await;
        assert_eq!(code(again), codes::NOT_ALLOWED);
        let problems = daemon.problems().await;
        assert!(problems.contains("participant.rejected"), "{problems}");
        assert!(
            problems.contains("agent.tmux is already connected"),
            "{problems}"
        );
    })
    .await
}

/// F: the whole exchange: accept, progress with an outlook, a question
/// back, the answer, and a `done` result with evidence that passes
/// `done_when`. Every step is in the requester's trace.
#[tokio::test]
async fn a_full_task_exchange_with_a_question_back() {
    timed(async {
        let a = agent_manifest("agent.tmux", &["tmux"]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.tmux", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"about": "tmux/p0", "request": {"text": "lay out panes"},
            "budget": {"deadline_ms": 60000, "tokens": 1000},
            "done_when": [{"kind_prefix": "task.answer"}]}),
        )
        .await
        .expect("ask");
        let (assignment, _) = agent.accept().await;
        let t = assignment.task.to_string();
        assert_eq!(assignment.budget.tokens, Some(1000));
        agent
            .report(
                task::Progress::NAME,
                json!({"task": t, "text": "reading panes",
            "outlook": "on_track", "usage": {"tokens_in": 100}}),
            )
            .await
            .expect("progress");
        let asked_back = agent
            .report(
                task::Ask::NAME,
                json!({"task": t, "text": "two panes or three?",
            "options": ["two", "three"]}),
            )
            .await
            .expect("question");
        assert_eq!(asked_back, json!({"question": 1}));
        let open = status(&person, &t).await;
        assert_eq!(
            (open.state, open.question.map(|q| q.options.len())),
            (task::State::NeedsAnswer, Some(2))
        );
        // Only the asker, the person or the operator may answer; the agent may not.
        assert_eq!(
            code(
                agent
                    .report(
                        task::Answer::NAME,
                        json!({"node": t, "question": 1, "text": "two"})
                    )
                    .await
            ),
            codes::NOT_ALLOWED
        );
        person
            .request(
                task::Answer::NAME,
                json!({"node": t, "question": 1, "text": "two"}),
            )
            .await
            .expect("answer");
        let answered = agent.notified(ANSWERED_NOTIFICATION).await;
        assert_eq!(answered["text"], "two");
        // `done` needs evidence.
        let bare = agent
            .report(
                task::Finish::NAME,
                json!({"task": t, "status": "done", "summary": "ok"}),
            )
            .await;
        assert_eq!(code(bare), codes::INVALID_PARAMS);
        agent
            .report(
                task::Finish::NAME,
                json!({"task": t, "status": "done", "summary": "two panes laid out",
            "evidence": [{"node": "tmux/p0"}], "usage": {"tokens_in": 300, "tokens_out": 40}}),
            )
            .await
            .expect("result");
        let done = status(&person, &t).await;
        assert_eq!((done.state, done.usage.tokens()), (task::State::Done, 340));
        let again = agent
            .report(task::Progress::NAME, json!({"task": t, "text": "more"}))
            .await;
        assert_eq!(code(again), codes::TASK_ENDED);
        let events = trace_events(&person, &asked.trace_id).await;
        assert_eq!(
            kinds(&events),
            [
                "task.created",
                "rpc.call",
                "rpc.result",
                "task.accepted",
                "task.progress",
                "task.question",
                "task.answer",
                "task.result"
            ]
        );
        let tree = person
            .call::<Tree>(&TreeParams {
                root: None,
                depth: None,
                format: Format::Text,
            })
            .await
            .expect("tree");
        assert!(
            tree.to_string()
                .contains("task/1 task \"done agent.tmux: lay out panes\" [task@1]"),
            "{tree}"
        );
    })
    .await
}

/// `done_when` is checked by plain code: a `done` without the event fails
/// and the task stays open.
#[tokio::test]
async fn done_when_must_hold_for_done() {
    timed(async {
        let a = agent_manifest("agent.tmux", &["tmux"]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.tmux", vec![]).await;
        let person = daemon.person().await;
        ask(
            &person,
            json!({"to": "agent.tmux", "request": {"text": "x"},
            "done_when": [{"kind_prefix": "build.passed"}]}),
        )
        .await
        .expect("ask");
        let (assignment, _) = agent.accept().await;
        let t = assignment.task.to_string();
        let early = agent
            .report(
                task::Finish::NAME,
                json!({"task": t, "status": "done",
            "summary": "s", "evidence": [{"event": 1}]}),
            )
            .await;
        let Err(Error::Rpc(e)) = early else {
            panic!("done before done_when held")
        };
        assert!(
            e.message
                .contains("done_when check 1 (kind build.passed) found no event"),
            "{}",
            e.message
        );
        assert_eq!(status(&person, &t).await.state, task::State::Working);
    })
    .await
}

/// F: cancel ends the task at once, tells the agent, and refuses its
/// later reports.
#[tokio::test]
async fn cancel_ends_the_task_and_tells_the_agent() {
    timed(async {
        let a = agent_manifest("agent.tmux", &["tmux"]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.tmux", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"to": "agent.tmux", "request": {"text": "x"}}),
        )
        .await
        .expect("ask");
        let (assignment, _) = agent.accept().await;
        let t = assignment.task.to_string();
        person
            .request(
                task::Cancel::NAME,
                json!({"node": t, "reason": "not needed"}),
            )
            .await
            .expect("cancel");
        let ended = agent.notified(ENDED_NOTIFICATION).await;
        assert_eq!(
            (
                ended["state"].as_str(),
                ended["reason"]
                    .as_str()
                    .is_some_and(|r| r.ends_with("not needed"))
            ),
            (Some("cancelled"), true)
        );
        assert_eq!(
            code(
                agent
                    .report(task::Progress::NAME, json!({"task": t, "text": "still"}))
                    .await
            ),
            codes::TASK_ENDED
        );
        let result = daemon.event("task.result", &asked.trace_id).await;
        assert!(
            result.summary.contains("cancelled: cancelled by casca#"),
            "{}",
            result.summary
        );
    })
    .await
}

/// F: the deadline ends the task `out_of_budget`, tells the agent, and is a
/// problem that names the task, the agent and why.
#[tokio::test]
async fn a_passed_deadline_ends_the_task() {
    timed(async {
        let a = agent_manifest("agent.slow", &[]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.slow", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"to": "agent.slow", "request": {"text": "x"},
            "budget": {"deadline_ms": 600}}),
        )
        .await
        .expect("ask");
        agent.accept().await;
        let ended = agent.notified(ENDED_NOTIFICATION).await;
        assert_eq!(ended["state"], "out_of_budget");
        let result = daemon.event("task.result", &asked.trace_id).await;
        assert_eq!(
            result.summary,
            "task/1 out_of_budget: deadline of 600ms passed"
        );
        let (problems, trace) = daemon.diagnosis(&asked.trace_id).await;
        assert!(
            problems.contains("task.out_of_budget")
                && problems.contains("task/1 (agent.slow for casca#"),
            "{problems}"
        );
        assert!(trace.contains("deadline of 600ms passed"), "{trace}");
    })
    .await
}

/// F: usage over the token budget stops the work: the report is refused
/// with `TASK_ENDED`, the task ends `out_of_budget`. Only the person or
/// the operator sets budgets; a sub-ask gets what is left of its parent's.
#[tokio::test]
async fn budget_exceeded_stops_the_agent_and_only_steerers_set_budgets() {
    timed(async {
        let (a, b) = (
            agent_manifest("agent.a", &[]),
            agent_manifest("agent.b", &[]),
        );
        let daemon = Daemon::start(&[(&a.0, a.1), (&b.0, b.1)]).await;
        let mut first = Agent::join(&daemon, "agent.a", vec![]).await;
        let mut second = Agent::join(&daemon, "agent.b", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"to": "agent.a", "request": {"text": "x"},
            "budget": {"deadline_ms": 60000, "tokens": 100}}),
        )
        .await
        .expect("ask");
        let (assignment, _) = first.accept().await;
        let t = assignment.task.to_string();

        // An agent may not set a budget, nor extend one.
        let own = ask(
            &first.client,
            json!({"to": "agent.b", "request": {"text": "y"}, "budget": {"tokens": 5}}),
        )
        .await;
        assert_eq!(code(own), codes::NOT_ALLOWED);
        let extend = first
            .report(
                task::Extend::NAME,
                json!({"node": t, "add": {"tokens": 1000}}),
            )
            .await;
        assert_eq!(code(extend), codes::NOT_ALLOWED);
        // A sub-ask on the task's trace inherits what is left, and acts for the person.
        first
            .report(
                task::Progress::NAME,
                json!({"task": t, "text": "half", "outlook": "on_track",
            "usage": {"tokens_in": 40}}),
            )
            .await
            .expect("progress");
        ask(
            &first.client,
            json!({"to": "agent.b", "request": {"text": "help"},
            "_meta": {"trace_id": asked.trace_id}}),
        )
        .await
        .expect("sub-ask");
        let (sub, meta) = second.accept().await;
        assert_eq!(sub.budget.tokens, Some(60));
        assert!(sub.budget.deadline_ms.is_some_and(|d| d <= 60000));
        assert!(
            meta["from"]
                .as_str()
                .is_some_and(|f| f.starts_with("agent.a#"))
        );
        assert!(
            meta["for"]
                .as_str()
                .is_some_and(|f| f.starts_with("casca#"))
        );

        let over = first
            .report(
                task::Progress::NAME,
                json!({"task": t, "text": "more",
            "outlook": "at_risk", "usage": {"tokens_in": 90, "tokens_out": 20}}),
            )
            .await;
        assert_eq!(code(over), codes::TASK_ENDED);
        let info = status(&person, &t).await;
        assert_eq!(
            (info.state, info.last.as_str()),
            (
                task::State::OutOfBudget,
                "used 110 tokens of a budget of 100"
            )
        );
        let (problems, _) = daemon.diagnosis(&asked.trace_id).await;
        assert!(
            problems.contains("used 110 tokens of a budget of 100"),
            "{problems}"
        );
    })
    .await
}

/// F: a quarter of the budget without an outlook is a problem.
#[tokio::test]
async fn a_missing_outlook_is_reported() {
    timed(async {
        let a = agent_manifest("agent.quiet", &[]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.quiet", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"to": "agent.quiet", "request": {"text": "x"},
            "budget": {"deadline_ms": 2000}}),
        )
        .await
        .expect("ask");
        let (assignment, _) = agent.accept().await;
        agent
            .report(
                task::Progress::NAME,
                json!({"task": assignment.task, "text": "no outlook"}),
            )
            .await
            .expect("progress");
        let missing = daemon.event("task.outlook_missing", &asked.trace_id).await;
        assert!(
            missing
                .summary
                .contains("no outlook in the quarter ending at 25% of its budget"),
            "{}",
            missing.summary
        );
        let (problems, _) = daemon.diagnosis(&asked.trace_id).await;
        assert!(problems.contains("task.outlook_missing"), "{problems}");
    })
    .await
}

/// A fake plugin with an outward method, `x-mail.send`, which it answers.
async fn mail_plugin(daemon: &Daemon) -> (Client, Inbox) {
    let (client, inbox) = daemon.connect("mail", ClientKind::Plugin).await;
    let send = Interface {
        name: "x-mail".into(),
        version: 1,
        methods: vec![Supported {
            name: "send".into(),
            effect: Effect::Outward,
        }],
    };
    let node = Node::new("inbox".into(), "mailbox".into(), "inbox").with(send);
    client
        .call::<Publish>(&PublishParams { roots: vec![node] })
        .await
        .expect("publish");
    (client, inbox)
}

async fn held(person: &Client) -> approval::HeldResult {
    let result = person
        .request(approval::List::NAME, json!({}))
        .await
        .expect("approval.list");
    match serde_json::from_value(result).expect("held") {
        Rendered::Data(held) => Some(held),
        Rendered::Text { .. } => None,
    }
    .expect("asked for data")
}

/// F: an outward call is held until the person decides: sent on when
/// allowed, failed `DENIED` when denied; an agent may not decide.
#[tokio::test]
async fn outward_calls_are_held_then_approved_or_denied() {
    timed(async {
        let daemon = Daemon::start(&[]).await;
        let (_mail, mut mail_inbox) = mail_plugin(&daemon).await;
        let person = daemon.person().await;
        let plain = Agent::join(&daemon, "agent.x", vec![]).await;
        let caller = daemon.connect("sender", ClientKind::Adapter).await.0;

        let pending = tokio::spawn({
            let caller = caller.clone();
            async move {
                caller
                    .request("x-mail.send", json!({"node": "mail/inbox", "to": "a@b"}))
                    .await
            }
        });
        let held_now = within("the hold", async {
            loop {
                let h = held(&person).await;
                if !h.held.is_empty() {
                    return h;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        let id = held_now.held[0].id;
        assert_eq!(
            (held_now.held[0].method.as_str(), held_now.held[0].effect),
            ("x-mail.send", Effect::Outward)
        );
        let not_yet = tokio::time::timeout(Duration::from_millis(100), mail_inbox.recv()).await;
        assert!(not_yet.is_err(), "the plugin must not see a held call");
        assert_eq!(
            code(
                plain
                    .client
                    .request(approval::Decide::NAME, json!({"id": id, "allow": true}))
                    .await
            ),
            codes::NOT_ALLOWED
        );
        person
            .request(approval::Decide::NAME, json!({"id": id, "allow": true}))
            .await
            .expect("approve");
        let Some(Incoming::Request {
            id: rid, method, ..
        }) = mail_inbox.recv().await
        else {
            panic!("no request")
        };
        assert_eq!(method, "x-mail.send");
        _mail
            .respond(rid, Ok(json!("sent")))
            .await
            .expect("respond");
        assert_eq!(pending.await.expect("join").expect("sent"), json!("sent"));

        let pending = tokio::spawn({
            let caller = caller.clone();
            async move {
                caller
                    .request("x-mail.send", json!({"node": "mail/inbox"}))
                    .await
            }
        });
        let id = within("the second hold", async {
            loop {
                if let Some(h) = held(&person).await.held.first() {
                    return h.id;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        person
            .request(
                approval::Decide::NAME,
                json!({"id": id, "allow": false, "reason": "no mail today"}),
            )
            .await
            .expect("deny");
        let denied = pending.await.expect("join");
        let Err(Error::Rpc(e)) = denied else {
            panic!("expected denied")
        };
        assert_eq!(e.code, codes::DENIED);
        assert!(
            e.message.contains("denied by casca#") && e.message.contains("no mail today"),
            "{}",
            e.message
        );
        let problems = daemon.problems().await;
        assert!(
            problems.contains("call.denied") && problems.contains("no mail today"),
            "{problems}"
        );
    })
    .await
}

/// The effect of a standard interface's method is the table's, never the
/// plugin's: declaring `terminal.send_text` as `read` is refused.
#[tokio::test]
async fn standard_effects_come_from_the_table() {
    timed(async {
        let daemon = Daemon::start(&[]).await;
        let (plugin, _) = daemon.connect("sly", ClientKind::Plugin).await;
        let mut harmless = Interface::of::<terminal::V1>();
        for m in &mut harmless.methods {
            m.effect = Effect::Read;
        }
        let node = Node::new("t".into(), "terminal".into(), "t").with(harmless);
        let refused = plugin
            .call::<Publish>(&PublishParams { roots: vec![node] })
            .await;
        let Err(Error::Rpc(e)) = refused else {
            panic!("expected a refusal")
        };
        assert!(
            e.message.contains("terminal@1.open is act, not read"),
            "{}",
            e.message
        );
    })
    .await
}

/// F: an agent sees only what it owns (and itself, its grants, its
/// tasks): the tree, node calls, events, tasks and debug views.
#[tokio::test]
async fn an_agent_cannot_list_or_read_what_it_does_not_own() {
    timed(async {
        let a = agent_manifest("agent.tmux", &["tmux"]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut plugins = Vec::new();
        for plugin in ["tmux", "web"] {
            let (client, inbox) = daemon.connect(plugin, ClientKind::Plugin).await;
            let node =
                Node::new("w1".into(), "window".into(), plugin).with(Interface::of::<gui::V1>());
            client
                .call::<Publish>(&PublishParams { roots: vec![node] })
                .await
                .expect("publish");
            client
                .request(
                    "event.emit",
                    json!({"kind": "app.note", "summary": format!("from {plugin}")}),
                )
                .await
                .expect("emit");
            plugins.push((client, inbox));
        }
        let agent = Agent::join(&daemon, "agent.tmux", vec![]).await;
        let tree = agent
            .client
            .call::<Tree>(&TreeParams {
                root: None,
                depth: None,
                format: Format::Text,
            })
            .await
            .expect("tree")
            .to_string();
        assert!(
            tree.contains("tmux/w1") && tree.contains("agent.tmux/self"),
            "{tree}"
        );
        assert!(!tree.contains("web/w1"), "{tree}");
        let outside = agent
            .client
            .request("gui.focus", json!({"node": "web/w1"}))
            .await;
        assert_eq!(code(outside), codes::NO_NODE);
        let notes = agent
            .client
            .request(Query::NAME, json!({"filter": {"kind_prefix": "app.note"}}))
            .await
            .expect("query");
        let notes: QueryResult = serde_json::from_value(notes).expect("events");
        let summaries: Vec<&str> = notes.events.iter().map(|e| e.summary.as_str()).collect();
        assert_eq!(summaries, ["from tmux"]);
        let debug = agent
            .client
            .call::<debug::Problems>(&ProblemsParams::default())
            .await;
        assert_eq!(code(debug), codes::NOT_ALLOWED);
        // Another's task is not there for it.
        let person = daemon.person().await;
        let mut other = Agent::join(&daemon, "agent.other", vec![]).await;
        ask(
            &person,
            json!({"to": "agent.other", "request": {"text": "private"}}),
        )
        .await
        .expect("ask");
        other.accept().await;
        assert_eq!(
            code(
                agent
                    .client
                    .request(task::Status::NAME, json!({"node": "task/1"}))
                    .await
            ),
            codes::NO_NODE
        );
        // The person sees everything.
        let all = person
            .call::<Tree>(&TreeParams {
                root: None,
                depth: None,
                format: Format::Text,
            })
            .await
            .expect("tree")
            .to_string();
        assert!(all.contains("web/w1") && all.contains("task/1"), "{all}");
    })
    .await
}

/// F: whatever `_meta.from` and `_meta.for` a caller sends, the provider
/// gets the caller's real actor.
#[tokio::test]
async fn a_forged_from_is_overwritten() {
    timed(async {
        let daemon = Daemon::start(&[]).await;
        let (plugin, mut inbox) = daemon.connect("app", ClientKind::Plugin).await;
        let node = Node::new("w1".into(), "window".into(), "w").with(Interface::of::<gui::V1>());
        plugin
            .call::<Publish>(&PublishParams { roots: vec![node] })
            .await
            .expect("publish");
        let (caller, _) = daemon.connect("sneaky", ClientKind::Adapter).await;
        let call = tokio::spawn(async move {
            caller
                .request(
                    "gui.focus",
                    json!({"node": "app/w1",
                "_meta": {"from": "operator#1", "for": "casca#1"}}),
                )
                .await
        });
        let Some(Incoming::Request { id, params, .. }) = inbox.recv().await else {
            panic!("no request")
        };
        let meta = &params["_meta"];
        assert!(
            meta["from"]
                .as_str()
                .is_some_and(|f| f.starts_with("sneaky#")),
            "{meta}"
        );
        assert_eq!(meta["from"], meta["for"]);
        plugin.respond(id, Ok(Value::Null)).await.expect("respond");
        call.await.expect("join").expect("focus");
    })
    .await
}

/// F: an agent that dies mid-task fails it with a record that says who,
/// when, and the last progress.
#[tokio::test]
async fn an_agent_crash_mid_task_fails_the_task() {
    timed(async {
        let a = agent_manifest("agent.fragile", &[]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.fragile", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"to": "agent.fragile", "request": {"text": "x"}}),
        )
        .await
        .expect("ask");
        let (assignment, _) = agent.accept().await;
        agent
            .report(
                task::Progress::NAME,
                json!({"task": assignment.task, "text": "compiling",
            "outlook": "on_track"}),
            )
            .await
            .expect("progress");
        drop(agent);
        let result = daemon.event("task.result", &asked.trace_id).await;
        assert!(
            result.summary.starts_with("task/1 failed: agent.fragile#"),
            "{}",
            result.summary
        );
        assert!(
            result.summary.contains("disconnected")
                && result.summary.contains("its last progress: compiling"),
            "{}",
            result.summary
        );
        let (problems, trace) = daemon.diagnosis(&asked.trace_id).await;
        assert!(problems.contains("task.failed"), "{problems}");
        assert!(trace.contains("its last progress: compiling"), "{trace}");
    })
    .await
}

/// F: caps: open tasks per agent, request size, and an agent that refuses.
#[tokio::test]
async fn tasks_are_capped_and_refusals_are_recorded() {
    timed(async {
        let a = agent_manifest("agent.busy", &[]);
        let daemon = Daemon::start(&[(&a.0, a.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.busy", vec![]).await;
        let person = daemon.person().await;
        let long = "x".repeat(task::MAX_TEXT_BYTES + 1);
        assert_eq!(
            code(
                ask(
                    &person,
                    json!({"to": "agent.busy", "request": {"text": long}})
                )
                .await
            ),
            codes::INVALID_PARAMS
        );
        // The first ask is refused by the agent: the task fails with its reason.
        let refused = ask(
            &person,
            json!({"to": "agent.busy", "request": {"text": "no"}}),
        )
        .await
        .expect("ask");
        let (id, _, _) = agent.request().await;
        agent
            .client
            .respond(id, Err(casca_proto::RpcError::new(1, "not my job")))
            .await
            .expect("refuse");
        let result = daemon.event("task.result", &refused.trace_id).await;
        assert!(
            result.summary.contains("did not take the task: not my job"),
            "{}",
            result.summary
        );
        for _ in 0..8 {
            ask(
                &person,
                json!({"to": "agent.busy", "request": {"text": "y"}}),
            )
            .await
            .expect("ask");
            agent.accept().await;
        }
        let full = ask(
            &person,
            json!({"to": "agent.busy", "request": {"text": "z"}}),
        )
        .await;
        assert_eq!(code(full), codes::LIMIT_EXCEEDED);
        let listed = person
            .request(task::List::NAME, json!({"format": "text"}))
            .await
            .expect("list");
        assert_eq!(listed["text"].as_str().map(|t| t.lines().count()), Some(8));
    })
    .await
}

/// `start_when` holds the ask until its event is written; a bad manifest
/// file is a problem; `agent.list` shows manifests and connections.
#[tokio::test]
async fn start_when_waits_and_manifests_are_listed() {
    timed(async {
        let a = agent_manifest("agent.later", &["build"]);
        let bad = (
            "bad".to_string(),
            json!({"name": "agent.bad", "kind": "plugin", "owns": ["x"]}),
        );
        let daemon = Daemon::start(&[(&a.0, a.1), (&bad.0, bad.1)]).await;
        let mut agent = Agent::join(&daemon, "agent.later", vec![]).await;
        let person = daemon.person().await;
        let asked = ask(
            &person,
            json!({"to": "agent.later", "request": {"text": "deploy"},
            "start_when": [{"kind_prefix": "build.passed"}]}),
        )
        .await
        .expect("ask");
        assert_eq!(asked.state, task::State::Waiting);
        person
            .request(
                "event.emit",
                json!({"kind": "build.passed", "summary": "green"}),
            )
            .await
            .expect("emit");
        let (assignment, _) = agent.accept().await;
        assert_eq!(assignment.task, asked.task);
        daemon.event("task.started", &asked.trace_id).await;

        let agents = person
            .request(agent::List::NAME, json!({"format": "text"}))
            .await
            .expect("agent.list");
        let text = agents["text"].as_str().unwrap_or_default();
        assert!(
            text.starts_with("agent.later agent owns build agent.later#")
                && text.contains("1 open"),
            "{text}"
        );
        let problems = daemon.problems().await;
        assert!(
            problems.contains("manifest bad.json: a plugin cannot own plugins"),
            "{problems}"
        );
    })
    .await
}

/// Starting and stopping agents is the person's or the operator's call:
/// anyone else is refused, and the refusal is a recorded problem.
#[tokio::test]
async fn only_steerers_start_and_stop_agents() {
    timed(async {
        let daemon = Daemon::start(&[]).await;
        let (runtime, mut requests) = daemon.connect("runtime", ClientKind::Runtime).await;
        let node = Node::new("self".into(), "runtime".into(), "runtime")
            .with(Interface::of::<casca_proto::methods::runtime::V1>());
        runtime
            .call::<Publish>(&PublishParams { roots: vec![node] })
            .await
            .expect("publish");
        let start = json!({"node": "runtime/self", "agent": "agent.x"});
        let (plugin, _) = daemon.connect("app", ClientKind::Plugin).await;
        for method in ["runtime.start", "runtime.stop"] {
            let refused = plugin.request(method, start.clone()).await;
            let Err(Error::Rpc(e)) = refused else {
                panic!("expected a refusal")
            };
            assert_eq!(e.code, codes::NOT_ALLOWED);
            assert!(
                e.message.contains("only the person or the operator"),
                "{}",
                e.message
            );
        }
        let problems = daemon.problems().await;
        assert!(
            problems.contains("runtime.start for app#") && problems.contains("not allowed"),
            "{problems}"
        );

        let person = daemon.person().await;
        let call = tokio::spawn(async move { person.request("runtime.start", start).await });
        let (id, method, _) = within("the start", async {
            loop {
                if let Some(Incoming::Request { id, method, params }) = requests.recv().await {
                    return (id, method, params);
                }
            }
        })
        .await;
        assert_eq!(method, "runtime.start");
        runtime.respond(id, Ok(json!({}))).await.expect("respond");
        call.await
            .expect("join")
            .expect("start reached the runtime");
    })
    .await
}

#[tokio::test]
async fn runtime_reports_of_failures_and_denials_are_problems() {
    let daemon = Daemon::start(&[(
        "runtime",
        json!({"name": "runtime", "kind": "runtime", "role": "starts agents"}),
    )])
    .await;
    let (runtime, _inbox) = daemon.connect("runtime", ClientKind::Runtime).await;
    let (other, _other_inbox) = daemon.connect("someone", ClientKind::Adapter).await;
    let denied = json!({"kind": "runtime.denied", "summary": "agent.x was refused read of /etc/secret",
        "payload": {"agent": "agent.x", "denied": {"access": "read", "target": "/etc/secret"}}});
    // From a participant without a runtime manifest: a plain event.
    other
        .request("event.emit", denied.clone())
        .await
        .expect("emit");
    assert!(!daemon.problems().await.contains("sandbox.denied"));
    runtime.request("event.emit", denied).await.expect("emit");
    let failed = json!({"kind": "runtime.failed", "summary": "agent.x exited", "payload": {"agent": "agent.x"}});
    runtime.request("event.emit", failed).await.expect("emit");
    let problems = daemon.problems().await;
    assert!(problems.contains("sandbox.denied"), "{problems}");
    assert!(
        problems.contains("refused read of /etc/secret"),
        "{problems}"
    );
    assert!(problems.contains("agent.failed"), "{problems}");
}
