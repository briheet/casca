//! The plugin runner against a real daemon: `Changes::publish` returns once
//! the new tree is visible, the emitter writes to the log over the runner's
//! connection, and both report a runner that has stopped.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use casca_client::{Client, Inbox};
use casca_core::{Daemon, SOCKET_FILE};
use casca_plugin::proto::methods::debug::Rendered;
use casca_plugin::proto::methods::event::{EmitParams, Query, QueryParams};
use casca_plugin::proto::methods::node::{Tree, TreeParams};
use casca_plugin::proto::{ClientKind, Filter};
use casca_plugin::{Changes, Emitter, Node, Plugin, Runner};
use tokio::sync::oneshot;

/// How long any wait here may take.
const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Grows(Mutex<Vec<Node>>);

impl Plugin for Grows {
    fn tree(&self) -> Vec<Node> {
        self.0.lock().expect("tree").clone()
    }
}

struct Setup {
    dir: tempfile::TempDir,
    stop: Option<oneshot::Sender<()>>,
    person: Client,
    _inbox: Inbox,
}

impl Setup {
    async fn start() -> Setup {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("r")
            .permissions(private)
            .tempdir()
            .expect("temp dir");
        let listener = Daemon::bind(dir.path()).await.expect("bind");
        let core = Daemon::open(dir.path()).expect("open");
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        let (person, inbox) = Client::connect(dir.path().join(SOCKET_FILE))
            .await
            .expect("connect");
        person
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("hello");
        Setup {
            dir,
            stop: Some(stop),
            person,
            _inbox: inbox,
        }
    }

    async fn ids(&self) -> Vec<String> {
        match self.person.call::<Tree>(&TreeParams::default()).await {
            Ok(Rendered::Data(tree)) => tree.nodes.iter().map(|n| n.id.to_string()).collect(),
            _ => Vec::new(),
        }
    }
}

#[tokio::test]
async fn publish_waits_for_the_tree_and_the_emitter_logs() {
    let mut setup = Setup::start().await;
    let plugin = Arc::new(Grows::default());
    let runner = Runner::new(plugin.clone());
    let (changes, emitter) = (runner.changes(), runner.emitter());
    let event = EmitParams {
        kind: "grows.thing".into(),
        summary: "hi".into(),
        payload: None,
        trace_id: None,
        parent_id: None,
    };
    assert!(
        emitter.emit(&event).await.is_err(),
        "no connection before run"
    );
    let socket = setup.dir.path().join(SOCKET_FILE);
    let running = tokio::spawn(async move { runner.run(&socket, "grows".into(), "1").await });
    for n in 1..=3 {
        plugin.0.lock().expect("tree").push(Node::new(
            format!("n{n}").parse().expect("name"),
            "thing".into(),
            "x",
        ));
        let published = tokio::time::timeout(WAIT, changes.publish()).await;
        assert_eq!(published.ok(), Some(true));
        assert!(
            setup.ids().await.contains(&format!("grows/n{n}")),
            "visible as soon as publish returns"
        );
    }
    emitter
        .emit(&event)
        .await
        .expect("emit over the runner's connection");
    let query = QueryParams {
        filter: Filter {
            kind_prefix: Some("grows.".into()),
            trace_id: None,
        },
        after_id: None,
        limit: None,
        last: false,
    };
    let logged = setup.person.call::<Query>(&query).await.expect("query");
    assert_eq!(logged.events.len(), 1);
    assert!(logged.events.iter().all(|e| e.actor.starts_with("grows#")));

    drop(setup.stop.take());
    let ended = tokio::time::timeout(WAIT, running)
        .await
        .expect("runner ends");
    assert!(ended.is_ok());
    let after = tokio::time::timeout(WAIT, changes.publish()).await;
    assert_eq!(after.ok(), Some(false), "publish reports a stopped runner");
    assert!(
        emitter.emit(&event).await.is_err(),
        "no connection after run"
    );
}

#[tokio::test]
async fn publish_reports_a_runner_that_never_joined() {
    let dir = tempfile::tempdir().expect("temp dir");
    // Made first, as a plugin whose state holds them does.
    let changes = Changes::default();
    let runner = Runner::with(
        Arc::new(Grows::default()),
        changes.clone(),
        Emitter::default(),
    );
    let socket = dir.path().join("none.sock");
    let ran = runner.run(&socket, "grows".into(), "1").await;
    assert!(ran.is_err());
    let published = tokio::time::timeout(WAIT, changes.publish()).await;
    assert_eq!(published.ok(), Some(false));
}
