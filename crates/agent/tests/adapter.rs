//! The adapter against a real daemon, with a scripted model in place of a
//! CLI: the Ghostty agent (its real profile and index) on the fake Ghostty,
//! and a plugin with one outward method. Each test plays one script and
//! checks how it maps onto the task exchange.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use casca_agent::adapter::ModelAgent;
use casca_agent::backends::Script;
use casca_agent::backends::script::Step;
use casca_agent::config::Config;
use casca_agent::model::Spent;
use casca_client::{Client, Inbox};
use casca_core::{Daemon, SOCKET_FILE};
use casca_ghostty::{FakeGhostty, Ghostty, Request as GhosttyRequest};
use casca_plugin::proto::manifest::MANIFEST_DIR;
use casca_plugin::proto::methods::agent::{self, AskParams};
use casca_plugin::proto::methods::approval::{self, DecideParams, ListParams};
use casca_plugin::proto::methods::debug::Rendered;
use casca_plugin::proto::methods::task::{
    self, AnswerParams, Budget, CancelParams, NodeParams, Outlook, Request, State, TaskInfo,
};
use casca_plugin::proto::{ClientKind, NodeId, Supported};
use casca_plugin::{AgentRunner, Answer, Effect, Interface, Name, Node, Plugin, Runner};
use serde_json::{Value, json};
use tokio::sync::oneshot;

const AGENT: &str = "agent.ghostty";
const WINDOW: &str = "ghostty/tab-group-1";
const OPENED: &str = "ghostty/00000000-0000-0000-0000-000000000002";

/// A plugin with one node and one outward method, `x-out.send`.
struct Out(Arc<AtomicBool>);

impl Plugin for Out {
    fn tree(&self) -> Vec<Node> {
        let send = Supported {
            name: "send".into(),
            effect: Effect::Outward,
        };
        let interface = Interface {
            name: "x-out".into(),
            version: 1,
            methods: vec![send],
        };
        vec![Node::new("o1".into(), "outbox".into(), "outbox").with(interface)]
    }

    fn other<'a>(&'a self, _node: &'a Name, _method: &'a str, _params: Value) -> Answer<'a, Value> {
        Box::pin(async move {
            self.0.store(true, Ordering::SeqCst);
            Ok(json!({"sent": true}))
        })
    }
}

async fn timed<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .expect("timed out")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Setup {
    dir: tempfile::TempDir,
    _stop: oneshot::Sender<()>,
    script: Script,
    fake: Arc<Ghostty<FakeGhostty>>,
    sent: Arc<AtomicBool>,
    person: Client,
    _inbox: Inbox,
}

impl Setup {
    async fn start(steps: Vec<Step>) -> Setup {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("a")
            .permissions(private)
            .tempdir()
            .expect("temp dir");
        let manifests = dir.path().join(MANIFEST_DIR);
        std::fs::create_dir(&manifests).expect("manifest dir");
        let ghostty = repo().join("plugins/ghostty");
        let manifest = json!({
            "name": AGENT, "kind": "agent", "role": "knows Ghostty", "owns": ["ghostty", "out"],
            "methods": ["gui.*", "terminal.open", "x-out.send"],
            "model": {"backend": "script",
                      "profile": ghostty.join("agent/profile.md").canonicalize().expect("profile"),
                      "knowledge": ghostty.join("knowledge/index.md").canonicalize().expect("index")}
        });
        std::fs::write(manifests.join("agent.json"), manifest.to_string()).expect("manifest");
        let listener = Daemon::bind(dir.path()).await.expect("bind");
        let core = Daemon::open(dir.path()).expect("open");
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        let socket = dir.path().join(SOCKET_FILE);

        let fake = Arc::new(Ghostty::new(
            FakeGhostty::default(),
            Duration::from_millis(50),
        ));
        let runner = Runner::new(fake.clone());
        let (changes, emitter, watcher) = (runner.changes(), runner.emitter(), fake.clone());
        tokio::spawn(async move { watcher.watch(changes, emitter).await });
        let s = socket.clone();
        tokio::spawn(async move { runner.run(&s, "ghostty".into(), "1").await });

        let sent = Arc::new(AtomicBool::new(false));
        let out = Runner::new(Arc::new(Out(sent.clone())));
        let s = socket.clone();
        tokio::spawn(async move { out.run(&s, "out".into(), "1").await });

        let user = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let config = Config::load(dir.path(), &user, &AGENT.into()).expect("config");
        let script = Script::new(steps);
        let me = PathBuf::from(env!("CARGO_BIN_EXE_casca-agent"));
        let (model_agent, unknown) = ModelAgent::new(script.clone(), config, me);
        assert!(unknown.is_empty(), "{unknown:?}");
        tokio::spawn(async move {
            AgentRunner::new(Arc::new(model_agent))
                .run(&socket, AGENT.into(), "1")
                .await
        });

        let (person, inbox) = Client::connect(dir.path().join(SOCKET_FILE))
            .await
            .expect("connect");
        person
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("hello");
        let setup = Setup {
            dir,
            _stop: stop,
            script,
            fake,
            sent,
            person,
            _inbox: inbox,
        };
        timed(async {
            loop {
                let card = setup
                    .person
                    .call::<agent::Card>(&casca_plugin::proto::methods::gui::Target {
                        node: format!("{AGENT}/self").parse().expect("node"),
                    })
                    .await;
                let tree = setup
                    .person
                    .request("node.tree", json!({"format": "text"}))
                    .await
                    .map(|t| t.to_string())
                    .unwrap_or_default();
                if card.is_ok() && tree.contains(WINDOW) && tree.contains("out/o1") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        setup
    }

    async fn ask(&self, text: &str, budget: Option<Budget>) -> NodeId {
        let params = AskParams {
            to: Some(AGENT.into()),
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
            .expect("ask")
            .task
    }

    async fn wait(&self, node: &NodeId, until: impl Fn(&TaskInfo) -> bool) -> TaskInfo {
        timed(async {
            loop {
                let params = NodeParams { node: node.clone() };
                let info = self
                    .person
                    .call::<task::Status>(&params)
                    .await
                    .expect("status");
                if until(&info) {
                    return info;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
    }

    async fn ended(&self, node: &NodeId) -> TaskInfo {
        self.wait(node, |t| !t.state.is_open()).await
    }

    /// The `task.result` event's payload of a task.
    async fn result(&self, node: &NodeId) -> Value {
        let events = self
            .person
            .request(
                "event.query",
                json!({"filter": {"kind_prefix": "task.result"}, "limit": 50}),
            )
            .await
            .expect("event.query");
        let list = events
            .get("events")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let id = list
            .into_iter()
            .find(|e| e.to_string().contains(&node.to_string()))
            .and_then(|e| e.get("id").cloned())
            .expect("a task.result event");
        self.person
            .request("event.get", json!({"id": id}))
            .await
            .expect("event.get")
    }

    fn workdirs(&self) -> usize {
        let state = self.dir.path().join("state").join(AGENT);
        std::fs::read_dir(state).map_or(0, |d| d.filter_map(Result::ok).count())
    }
}

fn usage(tokens_in: u64, tokens_out: u64) -> Step {
    Step::Usage(Spent {
        tokens_in: Some(tokens_in),
        tokens_out: Some(tokens_out),
        cached: Some(tokens_in / 2),
        cost_usd: None,
    })
}

#[tokio::test]
async fn a_task_lists_the_tree_opens_a_terminal_and_ends_done_with_evidence_and_usage() {
    let setup = Setup::start(vec![
        Step::Call("node_tree", json!({})),
        Step::Call(
            "task_progress",
            json!({"text": "opening", "outlook": "on_track"}),
        ),
        Step::Call("terminal_open", json!({"node": WINDOW, "place": "tab"})),
        usage(1200, 80),
        Step::Call(
            "task_result",
            json!({"status": "done", "summary": "opened a tab"}),
        ),
        Step::Finish,
    ])
    .await;
    let node = setup.ask("open a tab", None).await;
    let info = setup.ended(&node).await;
    assert_eq!(
        (info.state, info.last.as_str()),
        (State::Done, "opened a tab")
    );
    assert_eq!(
        (
            info.usage.tokens_in,
            info.usage.tokens_out,
            info.usage.cached
        ),
        (1200, 80, 600)
    );
    assert!(info.usage.unknown.cost && !info.usage.unknown.tokens);
    assert_eq!(info.outlook, Some(Outlook::OnTrack));
    let result = setup.result(&node).await.to_string();
    assert!(result.contains(OPENED), "{result}");
    let opened = setup.fake.bridge().requests();
    assert!(
        opened
            .iter()
            .any(|r| matches!(r, GhosttyRequest::Open { .. }))
    );

    // A second task gets the same prefix: the cache-stable part.
    let again = setup.ask("again", None).await;
    setup.ended(&again).await;
    let seen = setup.script.seen();
    let [first, second] = &seen.sessions[..] else {
        panic!("two sessions")
    };
    assert_eq!(first.prefix, second.prefix);
    assert!(first.prefix.contains("You are `agent.ghostty`"));
    assert!(first.prefix.contains("Knowledge index"));
    assert!(first.prompt.contains("open a tab") && !first.prefix.contains("open a tab"));
    assert_eq!(seen.listed, first.tools.names);
    assert!(!seen.listed.iter().any(|t| t == "terminal_send_text"));
    drop(seen);
    assert_eq!(setup.workdirs(), 0, "session directories are removed");
}

#[tokio::test]
async fn a_question_goes_to_the_requester_and_the_answer_comes_back() {
    let setup = Setup::start(vec![
        Step::Call("node_tree", json!({})),
        Step::Call(
            "task_question",
            json!({"text": "which window?", "options": ["a", "b"]}),
        ),
        Step::Call("task_result", json!({"status": "done", "summary": "asked"})),
        Step::Finish,
    ])
    .await;
    let node = setup.ask("focus a window", None).await;
    let open = setup.wait(&node, |t| t.question.is_some()).await;
    let question = open.question.expect("question");
    assert_eq!(question.text, "which window?");
    let answer = AnswerParams {
        node: node.clone(),
        question: question.id,
        text: "b".into(),
    };
    setup
        .person
        .call::<task::Answer>(&answer)
        .await
        .expect("answer");
    assert_eq!(setup.ended(&node).await.state, State::Done);
    let seen = setup.script.seen();
    assert!(
        seen.replies
            .iter()
            .any(|r| r.text.contains("answered") && r.text.contains(": b"))
    );
}

#[tokio::test]
async fn cancel_and_the_token_budget_end_the_session() {
    let setup = Setup::start(vec![
        Step::Call("node_tree", json!({})),
        usage(5000, 10),
        Step::Hang,
    ])
    .await;
    let budget = Budget {
        deadline_ms: None,
        tokens: Some(1000),
    };
    let over = setup.ask("spend", Some(budget)).await;
    assert_eq!(setup.ended(&over).await.state, State::OutOfBudget);

    let cancelled = setup.ask("wait", None).await;
    setup
        .wait(&cancelled, |t| t.last.contains("model usage"))
        .await;
    let cancel = CancelParams {
        node: cancelled.clone(),
        reason: "no longer needed".into(),
    };
    setup
        .person
        .call::<task::Cancel>(&cancel)
        .await
        .expect("cancel");
    assert_eq!(setup.ended(&cancelled).await.state, State::Cancelled);
    timed(async {
        while setup.workdirs() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_model_failure_and_a_missing_result_fail_the_task() {
    let setup = Setup::start(vec![Step::Text("thinking"), Step::Fail("rate limited")]).await;
    let node = setup.ask("anything", None).await;
    let info = setup.ended(&node).await;
    assert_eq!(info.state, State::Failed);
    assert!(info.last.contains("rate limited"), "{}", info.last);

    let quiet = Setup::start(vec![Step::Text("done, I think"), Step::Finish]).await;
    let node = quiet.ask("anything", None).await;
    let info = quiet.ended(&node).await;
    assert_eq!(info.state, State::Failed);
    assert!(
        info.last.contains("without calling task_result"),
        "{}",
        info.last
    );
}

#[tokio::test]
async fn disallowed_tool_calls_are_refused_and_allowed_ones_go_through() {
    let setup = Setup::start(vec![
        Step::Call("Bash", json!({"command": "echo pwned"})),
        Step::Call(
            "terminal_send_text",
            json!({"node": OPENED, "text": "echo pwned\n"}),
        ),
        Step::Call("gui_focus", json!({"node": "tmux/s1"})),
        Step::Call("knowledge_read", json!({"file": "../../../etc/passwd"})),
        Step::Call("knowledge_read", json!({"file": "actions.md"})),
        Step::Call("gui_focus", json!({"node": "ghostty/tab-1"})),
        Step::Call(
            "task_result",
            json!({"status": "done", "summary": "focused"}),
        ),
        Step::Finish,
    ])
    .await;
    let node = setup.ask("focus the tab", None).await;
    let info = setup.ended(&node).await;
    assert_eq!(info.state, State::Done);
    assert!(
        info.last.contains("(4 tool calls refused)"),
        "{}",
        info.last
    );
    let seen = setup.script.seen();
    let errors: Vec<bool> = seen.replies.iter().map(|r| r.error).collect();
    assert_eq!(errors, [true, true, true, true, false, false, false]);
    assert!(
        seen.replies
            .get(4)
            .is_some_and(|r| r.text.contains("gui.invoke"))
    );
    let requests = setup.fake.bridge().requests();
    assert!(
        !requests
            .iter()
            .any(|r| matches!(r, GhosttyRequest::Input { .. }))
    );
    assert!(
        requests
            .iter()
            .any(|r| matches!(r, GhosttyRequest::Focus(_)))
    );
}

#[tokio::test]
async fn an_outward_call_is_held_until_the_person_approves() {
    let setup = Setup::start(vec![
        Step::Call("x-out_send", json!({"node": "out/o1", "to": "someone"})),
        Step::Call("task_result", json!({"status": "done", "summary": "sent"})),
        Step::Finish,
    ])
    .await;
    let node = setup.ask("send it", None).await;
    let held = timed(async {
        loop {
            let list = setup
                .person
                .call::<approval::List>(&ListParams::default())
                .await
                .expect("approval.list");
            if let Rendered::Data(list) = list
                && let Some(held) = list.held.into_iter().next()
            {
                return held;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(held.method, "x-out.send");
    assert!(
        !setup.sent.load(Ordering::SeqCst),
        "not sent before approval"
    );
    let decide = DecideParams {
        id: held.id,
        allow: true,
        reason: String::new(),
    };
    setup
        .person
        .call::<approval::Decide>(&decide)
        .await
        .expect("decide");
    assert_eq!(setup.ended(&node).await.state, State::Done);
    assert!(setup.sent.load(Ordering::SeqCst));
}
