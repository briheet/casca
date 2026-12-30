//! The agent kit against a real daemon on a Unix socket in a temp dir: an
//! ask is accepted and answered with evidence, a question comes back and
//! its answer reaches the work, a cancelled task's work is dropped, and the
//! kit serves `agent.card` and `agent.status`.

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use casca_client::{Client, Inbox};
use casca_core::{Daemon, SOCKET_FILE};
use casca_plugin::proto::manifest::MANIFEST_DIR;
use casca_plugin::proto::methods::agent::{self, AskParams, CardResult};
use casca_plugin::proto::methods::gui::Target;
use casca_plugin::proto::methods::task::{
    self, AnswerParams, Budget, CancelParams, Evidence, NodeParams, Outlook, Request, State,
    TaskInfo, Usage,
};
use casca_plugin::proto::{ClientKind, NodeId};
use casca_plugin::{Agent, AgentRunner, Answer, Outcome, Task};
use tokio::sync::oneshot;

/// Sets its flag when dropped: shows that a task's work was dropped.
struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// `ask`: asks, then is done with the answer; `wait`: waits forever;
/// `spend`: uses a quarter of its 1000 tokens, reports, then goes over and
/// reports, recording when an outlook was due; anything else: done at once.
struct Probe {
    dropped: Arc<AtomicBool>,
    due: Arc<Mutex<Vec<bool>>>,
}

impl Agent for Probe {
    fn card(&self) -> CardResult {
        CardResult {
            role: "probe".into(),
            asks: vec!["ask".into()],
        }
    }

    fn work<'a>(&'a self, task: &'a Task) -> Answer<'a, Outcome> {
        Box::pin(async move {
            let evidence = vec![Evidence {
                event: None,
                node: Some(task.assignment.node.clone()),
                file: None,
                note: None,
            }];
            match task.assignment.request.text.as_str() {
                "ask" => {
                    let reported = task.progress("asking", Outlook::OnTrack).await;
                    let (Ok(()), Ok(answer)) = (reported, task.ask("which?", &["x", "y"]).await)
                    else {
                        return Ok(Outcome::failed("progress or question refused"));
                    };
                    Ok(Outcome::done(format!("got {answer}"), evidence))
                }
                "spend" => {
                    let spent = |tokens_in| {
                        task.used(Usage {
                            tokens_in,
                            ..Usage::default()
                        })
                    };
                    let mut due = vec![task.outlook_due()];
                    spent(250);
                    due.push(task.outlook_due());
                    if task.progress("a quarter", Outlook::OnTrack).await.is_err() {
                        return Ok(Outcome::failed("progress refused"));
                    }
                    due.push(task.outlook_due());
                    spent(1300);
                    due.push(task.outlook_due());
                    *self.due.lock().expect("due lock") = due;
                    // The core ends the task on this report: over budget.
                    let _ = task.progress("over", Outlook::CannotReach).await;
                    std::future::pending().await
                }
                "wait" => {
                    let _guard = Dropped(self.dropped.clone());
                    std::future::pending().await
                }
                other => Ok(Outcome::done(format!("echo {other}"), evidence)),
            }
        })
    }
}

/// Bound every step so that a bug cannot hang the run.
async fn timed<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .expect("timed out")
}

struct Setup {
    _dir: tempfile::TempDir,
    _stop: oneshot::Sender<()>,
    dropped: Arc<AtomicBool>,
    due: Arc<Mutex<Vec<bool>>>,
    person: Client,
    _inbox: Inbox,
}

impl Setup {
    /// A daemon with a manifest for `agent.probe`, the probe connected
    /// and published, and a person (CLI) connected.
    async fn start() -> Setup {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("k")
            .permissions(private)
            .tempdir()
            .expect("temp dir");
        let manifests = dir.path().join(MANIFEST_DIR);
        std::fs::create_dir(&manifests).expect("manifest dir");
        let manifest =
            r#"{"name": "agent.probe", "kind": "agent", "role": "probe", "owns": ["demo"]}"#;
        std::fs::write(manifests.join("probe.json"), manifest).expect("manifest");
        let listener = Daemon::bind(dir.path()).await.expect("bind");
        let core = Daemon::open(dir.path()).expect("open");
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        let dropped = Arc::new(AtomicBool::new(false));
        let due = Arc::new(Mutex::new(Vec::new()));
        let probe = Probe {
            dropped: dropped.clone(),
            due: due.clone(),
        };
        let socket = dir.path().join(SOCKET_FILE);
        tokio::spawn(async move {
            let runner = AgentRunner::new(Arc::new(probe));
            runner.run(&socket, "agent.probe".into(), "1").await
        });
        let (person, inbox) = Self::person(dir.path()).await;
        let setup = Setup {
            _dir: dir,
            _stop: stop,
            dropped,
            due,
            person,
            _inbox: inbox,
        };
        timed(async {
            while setup.card().await.is_err() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        setup
    }

    async fn person(home: &Path) -> (Client, Inbox) {
        let (client, inbox) = Client::connect(home.join(SOCKET_FILE))
            .await
            .expect("connect");
        client
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("hello");
        (client, inbox)
    }

    fn me() -> NodeId {
        "agent.probe/self".parse().expect("node id")
    }

    async fn card(&self) -> Result<CardResult, casca_client::Error> {
        let target = Target { node: Self::me() };
        self.person.call::<agent::Card>(&target).await
    }

    async fn open_tasks(&self) -> usize {
        let target = Target { node: Self::me() };
        let status = self.person.call::<agent::AgentStatus>(&target).await;
        status.expect("agent.status").open_tasks
    }

    async fn ask(&self, text: &str) -> NodeId {
        self.ask_with(text, None).await
    }

    async fn ask_with(&self, text: &str, budget: Option<Budget>) -> NodeId {
        let params = AskParams {
            to: Some("agent.probe".into()),
            about: None,
            request: Request {
                text: text.into(),
                data: None,
            },
            budget,
            done_when: vec![],
            start_when: vec![],
        };
        self.person
            .call::<agent::Ask>(&params)
            .await
            .expect("agent.ask")
            .task
    }

    async fn status(&self, node: &NodeId) -> TaskInfo {
        let params = NodeParams { node: node.clone() };
        self.person
            .call::<task::Status>(&params)
            .await
            .expect("task.status")
    }

    /// Re-read the task until `until` holds.
    async fn wait(&self, node: &NodeId, until: impl Fn(&TaskInfo) -> bool) -> TaskInfo {
        timed(async {
            loop {
                let info = self.status(node).await;
                if until(&info) {
                    return info;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
    }
}

#[tokio::test]
async fn asks_are_answered_with_evidence_and_questions_reach_the_work() {
    let setup = Setup::start().await;
    let echo = setup.ask("hello").await;
    let done = setup.wait(&echo, |t| !t.state.is_open()).await;
    assert_eq!(
        (done.state, done.last.as_str()),
        (State::Done, "echo hello")
    );

    let asking = setup.ask("ask").await;
    let open = setup.wait(&asking, |t| t.question.is_some()).await;
    assert_eq!(open.state, State::NeedsAnswer);
    assert_eq!(open.outlook, Some(Outlook::OnTrack));
    let question = open.question.unwrap();
    assert_eq!(
        (question.text.as_str(), question.options.len()),
        ("which?", 2)
    );
    let answer = AnswerParams {
        node: asking.clone(),
        question: question.id,
        text: "y".into(),
    };
    setup.person.call::<task::Answer>(&answer).await.unwrap();
    let done = setup.wait(&asking, |t| !t.state.is_open()).await;
    assert_eq!((done.state, done.last.as_str()), (State::Done, "got y"));
}

#[tokio::test]
async fn a_cancelled_task_drops_its_work_and_the_kit_serves_card_and_status() {
    let setup = Setup::start().await;
    assert_eq!(setup.card().await.unwrap().role, "probe");
    let waiting = setup.ask("wait").await;
    setup.wait(&waiting, |t| t.state == State::Working).await;
    assert_eq!(setup.open_tasks().await, 1);
    let cancel = CancelParams {
        node: waiting.clone(),
        reason: "test".into(),
    };
    setup.person.call::<task::Cancel>(&cancel).await.unwrap();
    let ended = setup.wait(&waiting, |t| !t.state.is_open()).await;
    assert_eq!(ended.state, State::Cancelled);
    timed(async {
        while !setup.dropped.load(Ordering::SeqCst) || setup.open_tasks().await != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn an_outlook_is_due_each_quarter_and_going_over_the_tokens_ends_the_task() {
    let setup = Setup::start().await;
    let budget = Budget {
        deadline_ms: None,
        tokens: Some(1000),
    };
    let spending = setup.ask_with("spend", Some(budget)).await;
    let ended = setup.wait(&spending, |t| !t.state.is_open()).await;
    assert_eq!(ended.state, State::OutOfBudget);
    assert_eq!(*setup.due.lock().unwrap(), [false, true, false, true]);
    timed(async {
        while setup.open_tasks().await != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}
