//! A casca home for sandbox tests: an in-process core, the runtime in this
//! process with the nono launcher, and the person's client. Homes are made
//! in `$CASCA_TEST_DIR` if set (keep it short: the socket path must fit
//! 104 bytes), else the system's temporary directory.

use std::path::{Path, PathBuf};
use std::time::Duration;

use casca_client::Client;
use casca_core::{Daemon as Core, SOCKET_FILE};
use casca_proto::methods::event::{Get, GetParams, Query, QueryParams};
use casca_proto::methods::runtime::{self, RunState, Running, StartParams, StopParams};
use casca_proto::{ClientKind, Event, Filter, Name, NodeId};
use casca_runtime::{Caps, Choice, Nono, Participant, Supervisor};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub(crate) const LIMIT: Duration = Duration::from_secs(40);

pub(crate) struct Home {
    pub(crate) dir: tempfile::TempDir,
    core: Option<(oneshot::Sender<()>, JoinHandle<anyhow::Result<()>>)>,
    runtime: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
}

/// The flake's nono, found on PATH.
#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
pub(crate) fn nono_program() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join("nono"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("no nono on PATH: run the tests in `nix develop`"))
}

pub(crate) fn user_home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
}

impl Home {
    /// A home with a runtime manifest and `manifests`, and its core running.
    pub(crate) async fn start(manifests: &[Value]) -> Home {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let parent = std::env::var_os("CASCA_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = tempfile::Builder::new()
            .prefix("c")
            .permissions(private)
            .tempdir_in(parent)
            .expect("test setup");
        let dir_path = dir.path().to_owned();
        let home = Home {
            dir,
            core: None,
            runtime: None,
        };
        home.write_manifest(&json!({"name": "runtime", "kind": "runtime"}));
        for manifest in manifests {
            home.write_manifest(manifest);
        }
        let listener = Core::bind(&dir_path).await.expect("test setup");
        let core = Core::open(&dir_path).expect("test setup");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        Home {
            core: Some((stop, task)),
            ..home
        }
    }

    pub(crate) fn write_manifest(&self, manifest: &Value) {
        let dir = self.path().join(casca_proto::manifest::MANIFEST_DIR);
        std::fs::create_dir_all(&dir).expect("test setup");
        let name = manifest["name"].as_str().expect("test setup");
        std::fs::write(dir.join(format!("{name}.json")), manifest.to_string()).expect("test setup");
    }

    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.path().join(SOCKET_FILE)
    }

    /// The runtime in this process with the sandbox launcher.
    pub(crate) async fn runtime(&mut self, allow_unconfined: bool) {
        let search: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let nono = Nono::new(nono_program(), user_home(), search)
            .await
            .expect("the flake's nono");
        let launch = Choice::new(Box::new(nono), allow_unconfined);
        let (supervisor, reports) = Supervisor::new(
            Box::new(launch),
            self.path().to_owned(),
            self.socket(),
            Caps::default(),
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
        self.runtime = Some((stop, task));
    }

    /// The person, as the CLI connects.
    pub(crate) async fn person(&self) -> Client {
        let (client, _inbox) = Client::connect(self.socket()).await.expect("test setup");
        client
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("test setup");
        client
    }

    /// Stop the runtime (and so every participant it started), then the core.
    pub(crate) async fn stop(mut self) {
        if let Some((stop, task)) = self.runtime.take() {
            let _ = stop.send(());
            task.await.expect("runtime task panicked");
        }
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
pub(crate) async fn start(person: &Client, agent: &str) -> Running {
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

pub(crate) async fn stop(person: &Client, agent: &str) -> Running {
    person
        .call::<runtime::Stop>(&StopParams {
            node: runtime_node(),
            agent: Name::new(agent).expect("test setup"),
            reason: "test".into(),
        })
        .await
        .expect("test setup")
}

/// Poll `runtime.list` until `agent` is in `state`; on a timeout, fail with
/// the problems and the agent's log.
#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
pub(crate) async fn wait_for(
    home: &Home,
    person: &Client,
    agent: &str,
    state: RunState,
) -> Running {
    let mut last = None;
    for _ in 0..300 {
        let list = person
            .call::<runtime::List>(&casca_proto::methods::gui::Target {
                node: runtime_node(),
            })
            .await
            .expect("test setup");
        if let Some(r) = list.agents.into_iter().find(|r| r.agent.as_str() == agent) {
            if r.state == state {
                return r;
            }
            last = Some(r);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let log = std::fs::read_to_string(home.path().join(format!("runtime/logs/{agent}.log")))
        .unwrap_or_default();
    panic!(
        "{agent} did not reach {state:?}: {last:?}\nproblems: {}\nlog:\n{log}",
        problems(person).await
    );
}

/// Every event of `kind`, oldest first.
pub(crate) async fn events(person: &Client, kind: &str) -> Vec<Event> {
    let params = QueryParams {
        filter: Filter {
            kind_prefix: Some(Name::new(kind).expect("test setup")),
            trace_id: None,
        },
        limit: Some(200),
        ..QueryParams::default()
    };
    person
        .call::<Query>(&params)
        .await
        .expect("test setup")
        .events
}

/// The payload of an event.
pub(crate) async fn payload(person: &Client, event: &Event) -> Value {
    person
        .call::<Get>(&GetParams { id: event.id })
        .await
        .expect("test setup")
        .payload
        .unwrap_or_default()
}

pub(crate) async fn problems(person: &Client) -> String {
    person
        .request("debug.problems", json!({"format": "text"}))
        .await
        .map(|v| v.to_string())
        .unwrap_or_default()
}

pub(crate) async fn timed<F: std::future::Future>(f: F) -> F::Output {
    tokio::time::timeout(LIMIT, f)
        .await
        .expect("test timed out")
}
