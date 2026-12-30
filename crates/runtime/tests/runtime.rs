//! End to end: an in-process core, the runtime as its participant (in
//! process, or the `casca-runtime` binary), and agents that are this test
//! binary started again in agent mode (see `fake_agent`).

use std::path::PathBuf;
use std::time::Duration;

use casca_client::{Client, Incoming};
use casca_core::{Daemon as Core, SOCKET_FILE};
use casca_proto::manifest::{AGENT_ENV, MANIFEST_DIR, SOCKET_ENV};
use casca_proto::methods::Method;
use casca_proto::methods::agent::{self, Ask, AskParams, Assignment, SELF_NODE};
use casca_proto::methods::event::{Query, QueryParams};
use casca_proto::methods::node::{Publish, PublishParams};
use casca_proto::methods::runtime::{self, RunState, Running, StartParams, StopParams};
use casca_proto::methods::task::{self, Outlook, ProgressParams, Request, Usage};
use casca_proto::{ClientKind, Event, Filter, Interface, Name, Node, NodeId, RpcError};
use casca_runtime::{Caps, Direct, Participant, Supervisor};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const LIMIT: Duration = Duration::from_secs(20);

/// This test binary, run by the runtime as an agent: says `hello` with the
/// name in `CASCA_AGENT`, publishes its `self` node and accepts every ask.
/// An agent whose name contains `spender` reports 2000 tokens on each task.
/// Started by the test harness itself (no `CASCA_AGENT`), it does nothing.
#[tokio::test]
async fn fake_agent() {
    let (Some(socket), Ok(name)) = (std::env::var_os(SOCKET_ENV), std::env::var(AGENT_ENV)) else {
        return;
    };
    let (client, mut inbox) = Client::connect(socket).await.unwrap();
    let id = Name::new(name.clone()).unwrap();
    client.hello(id, ClientKind::Agent, vec![]).await.unwrap();
    let node = Node::new(SELF_NODE.into(), "agent".into(), "fake agent")
        .with(Interface::of::<agent::V1>());
    client
        .call::<Publish>(&PublishParams { roots: vec![node] })
        .await
        .unwrap();
    while let Some(incoming) = inbox.recv().await {
        let Incoming::Request { id, method, params } = incoming else {
            continue;
        };
        if method != Ask::NAME {
            let _ = client
                .respond(id, Err(RpcError::method_not_found(&method)))
                .await;
            continue;
        }
        let assignment: Assignment = serde_json::from_value(params).unwrap();
        client.respond(id, Ok(json!({}))).await.unwrap();
        if name.contains("spender") {
            let progress = ProgressParams {
                task: assignment.task,
                text: "spent a lot".into(),
                outlook: Some(Outlook::AtRisk),
                usage: Some(Usage {
                    tokens_in: 2000,
                    ..Usage::default()
                }),
            };
            client.call::<task::Progress>(&progress).await.unwrap();
        }
    }
}

struct Home {
    dir: tempfile::TempDir,
    core: Option<(oneshot::Sender<()>, JoinHandle<anyhow::Result<()>>)>,
}

impl Home {
    /// A home with a runtime manifest and `agents` (name, manifest `run`),
    /// and its core running.
    async fn start(agents: &[(&str, Value)]) -> Home {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("c")
            .permissions(private)
            .tempdir()
            .expect("test setup");
        let manifests = dir.path().join(MANIFEST_DIR);
        std::fs::create_dir(&manifests).expect("test setup");
        let runtime = json!({"name": "runtime", "kind": "runtime"});
        std::fs::write(manifests.join("runtime.json"), runtime.to_string()).expect("test setup");
        for (name, run) in agents {
            let manifest = json!({"name": name, "kind": "agent", "run": run});
            std::fs::write(manifests.join(format!("{name}.json")), manifest.to_string())
                .expect("test setup");
        }
        let listener = Core::bind(dir.path()).await.expect("test setup");
        let core = Core::open(dir.path()).expect("test setup");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        Home {
            dir,
            core: Some((stop, task)),
        }
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join(SOCKET_FILE)
    }

    /// The `run` of a fake agent: this binary in agent mode.
    fn fake(limits: Value) -> Value {
        let me = std::env::current_exe().expect("test setup");
        json!({"command": me, "args": ["--exact", "fake_agent", "--nocapture"], "limits": limits})
    }

    /// The runtime in this process, until the sender is used or dropped.
    fn runtime(&self, caps: Caps) -> (oneshot::Sender<()>, JoinHandle<()>) {
        let (supervisor, reports) = Supervisor::new(
            Box::new(Direct),
            self.dir.path().to_owned(),
            self.socket(),
            caps,
        );
        let (stop, stopped) = oneshot::channel::<()>();
        let socket = self.socket();
        let task = tokio::spawn(async move {
            let shutdown = async {
                let _ = stopped.await;
            };
            Participant::run(&socket, "runtime".into(), supervisor, reports, shutdown)
                .await
                .expect("test setup");
        });
        (stop, task)
    }

    /// The person, as the CLI connects.
    async fn person(&self) -> Client {
        let (client, _inbox) = Client::connect(self.socket()).await.expect("test setup");
        client
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("test setup");
        client
    }

    async fn stop(mut self) {
        let (stop, task) = self.core.take().expect("core already stopped");
        stop.send(()).expect("core task ended early");
        task.await
            .expect("core task panicked")
            .expect("core failed");
    }
}

fn runtime_node() -> NodeId {
    "runtime/self".parse().expect("test setup")
}

/// Call `runtime.start` once the runtime has published its node.
#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
async fn start(person: &Client, agent: &str) -> Running {
    let params = StartParams {
        node: runtime_node(),
        agent: Name::new(agent).expect("test setup"),
    };
    for _ in 0..100 {
        match person.call::<runtime::Start>(&params).await {
            Err(casca_client::Error::Rpc(e)) if e.code == casca_proto::codes::NO_NODE => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            result => return result.expect("test setup"),
        }
    }
    panic!("the runtime did not publish its node");
}

/// Poll `runtime.list` until `agent` is in `state`.
#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
async fn wait_for(person: &Client, agent: &str, state: RunState) -> Running {
    for _ in 0..200 {
        let list = person
            .call::<runtime::List>(&casca_proto::methods::gui::Target {
                node: runtime_node(),
            })
            .await
            .expect("test setup");
        if let Some(r) = list.agents.into_iter().find(|r| r.agent.as_str() == agent)
            && r.state == state
        {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{agent} did not reach {state:?}");
}

/// The newest event of `kind`, polled for until it exists.
#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
async fn event(person: &Client, kind: &str) -> Event {
    for _ in 0..200 {
        let params = QueryParams {
            filter: Filter {
                kind_prefix: Some(Name::new(kind).expect("test setup")),
                trace_id: None,
            },
            last: true,
            limit: Some(1),
            ..QueryParams::default()
        };
        if let Some(event) = person
            .call::<Query>(&params)
            .await
            .expect("test setup")
            .events
            .pop()
        {
            return event;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no {kind} event");
}

async fn problems(person: &Client) -> String {
    person
        .request("debug.problems", json!({"format": "text"}))
        .await
        .expect("test setup")
        .to_string()
}

/// Whether process `pid` is gone, polled for up to `within`.
async fn gone(pid: u32, within: Duration) -> bool {
    let until = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < until {
        let alive = tokio::process::Command::new("/bin/sh")
            .args(["-c", r#"kill -0 "$1" 2>/dev/null"#, "probe"])
            .arg(pid.to_string())
            .status()
            .await
            .expect("test setup")
            .success();
        if !alive {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn timed<F: std::future::Future>(f: F) -> F::Output {
    tokio::time::timeout(LIMIT, f)
        .await
        .expect("test timed out")
}

#[tokio::test]
async fn an_agent_is_started_joins_and_is_stopped_in_the_callers_trace() {
    timed(async {
        let home = Home::start(&[("agent.idle", Home::fake(json!({})))]).await;
        let (stop_runtime, runtime) = home.runtime(Caps::default());
        let person = home.person().await;
        let started = start(&person, "agent.idle").await;
        assert_eq!(started.state, RunState::Starting);
        let running = wait_for(&person, "agent.idle", RunState::Running).await;
        assert_eq!(running.pid, started.pid);

        let stopped = person
            .call::<runtime::Stop>(&StopParams {
                node: runtime_node(),
                agent: Name::new("agent.idle").unwrap(),
                reason: "test".into(),
            })
            .await
            .unwrap();
        assert_eq!(stopped.state, RunState::Stopped);
        assert!(
            stopped.reason.starts_with("stopped: test; "),
            "{}",
            stopped.reason
        );
        assert!(gone(started.pid.unwrap(), Duration::from_secs(2)).await);
        // Start and stop are events in the trace of the start call.
        let first = event(&person, runtime::STARTED_EVENT).await;
        let last = event(&person, runtime::STOPPED_EVENT).await;
        let call = event(&person, "rpc.call").await;
        assert_eq!(first.trace_id, last.trace_id);
        assert_ne!(
            first.trace_id, call.trace_id,
            "the stop call has its own trace"
        );
        stop_runtime.send(()).unwrap();
        runtime.await.unwrap();
        home.stop().await;
    })
    .await;
}

#[tokio::test]
async fn a_failed_start_is_a_problem() {
    timed(async {
        let missing = json!({"command": "/nonexistent/casca-agent"});
        let home = Home::start(&[("agent.missing", missing)]).await;
        let (_stop_runtime, _runtime) = home.runtime(Caps::default());
        let person = home.person().await;
        let failed = start(&person, "agent.missing").await;
        assert_eq!(failed.state, RunState::Failed);
        assert_eq!(
            event(&person, runtime::FAILED_EVENT)
                .await
                .actor
                .split('#')
                .next(),
            Some("runtime")
        );
        let problems = problems(&person).await;
        assert!(
            problems.contains("agent.failed") && problems.contains("cannot start"),
            "{problems}"
        );
    })
    .await;
}

#[tokio::test]
async fn reported_tokens_past_the_manifest_limit_stop_the_agent_in_the_task_trace() {
    timed(async {
        let home = Home::start(&[("agent.spender", Home::fake(json!({"tokens": 1000})))]).await;
        let (_stop_runtime, _runtime) = home.runtime(Caps::default());
        let person = home.person().await;
        let pid = start(&person, "agent.spender").await.pid.unwrap();
        wait_for(&person, "agent.spender", RunState::Running).await;
        let ask = AskParams {
            to: Some(Name::new("agent.spender").unwrap()),
            about: None,
            request: Request {
                text: "spend".into(),
                data: None,
            },
            budget: None,
            done_when: vec![],
            start_when: vec![],
        };
        let asked = person.call::<Ask>(&ask).await.unwrap();
        let stopped = wait_for(&person, "agent.spender", RunState::Stopped).await;
        assert!(
            stopped
                .reason
                .starts_with("over its token limit: used 2000 tokens of a limit of 1000"),
            "{}",
            stopped.reason
        );
        assert!(gone(pid, Duration::from_secs(2)).await);
        let failed = event(&person, runtime::FAILED_EVENT).await;
        assert_eq!(
            failed.trace_id, asked.trace_id,
            "the stop is in the task's trace"
        );
        assert!(problems(&person).await.contains("agent.failed"));
    })
    .await;
}

/// The `casca-runtime` binary: SIGTERM stops its agents; after `kill -9`
/// the watchdog stops them.
#[tokio::test]
async fn the_runtime_binary_leaves_no_agent_when_it_ends() {
    timed(async {
        let home = Home::start(&[("agent.a", Home::fake(json!({})))]).await;
        let person = home.person().await;
        for signal in ["TERM", "KILL"] {
            let mut binary = tokio::process::Command::new(env!("CARGO_BIN_EXE_casca-runtime"))
                .arg("--home")
                .arg(home.dir.path())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let pid = start(&person, "agent.a").await.pid.unwrap();
            wait_for(&person, "agent.a", RunState::Running).await;
            send(binary.id().unwrap(), signal).await;
            binary.wait().await.unwrap();
            // After KILL the watchdog waits the grace before its KILL; the
            // fake agent ends on TERM.
            assert!(
                gone(pid, Duration::from_secs(3)).await,
                "agent survived SIG{signal}"
            );
        }
    })
    .await;
}

async fn send(pid: u32, signal: &str) {
    let status = tokio::process::Command::new("/bin/sh")
        .args(["-c", r#"kill -s "$1" "$2""#, "send", signal])
        .arg(pid.to_string())
        .status()
        .await
        .expect("test setup");
    assert!(status.success());
}
