//! The plugin on the fake Ghostty against a real daemon on a Unix socket in
//! a temp dir: the tree and its mount keys, publishing only on change,
//! calls turned into bridge requests, methods the nodes do not declare
//! refused by the core, and Ghostty going away (a problem) and coming back.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use casca_client::{Client, Error, Inbox};
use casca_core::{Daemon, SOCKET_FILE};
use casca_ghostty::bridge::{Element, Kind};
use casca_ghostty::{BridgeError, FakeGhostty, Ghostty, Request};
use casca_plugin::Runner;
use casca_plugin::proto::methods::debug::{Format, Problems, ProblemsParams};
use casca_plugin::proto::methods::event::{Query, QueryParams};
use casca_plugin::proto::methods::node::{Tree, TreeParams};
use casca_plugin::proto::methods::terminal::Place;
use casca_plugin::proto::{ClientKind, Filter, codes};
use serde_json::{Value, json};
use tokio::sync::oneshot;

const POLL: Duration = Duration::from_millis(50);

async fn timed<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .expect("timed out")
}

struct Setup {
    _dir: tempfile::TempDir,
    _stop: oneshot::Sender<()>,
    plugin: Arc<Ghostty<FakeGhostty>>,
    person: Client,
    _inbox: Inbox,
}

impl Setup {
    async fn start() -> Setup {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("g")
            .permissions(private)
            .tempdir()
            .expect("temp dir");
        let listener = Daemon::bind(dir.path()).await.expect("bind");
        let core = Daemon::open(dir.path()).expect("open");
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        let socket = dir.path().join(SOCKET_FILE);
        let plugin = Arc::new(Ghostty::new(FakeGhostty::default(), POLL));
        let runner = Runner::new(plugin.clone());
        let (changes, emitter, watcher) = (runner.changes(), runner.emitter(), plugin.clone());
        tokio::spawn(async move { watcher.watch(changes, emitter).await });
        tokio::spawn(async move { runner.run(&socket, "ghostty".into(), "1").await });
        let (person, inbox) = Client::connect(dir.path().join(SOCKET_FILE))
            .await
            .expect("connect");
        person
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("hello");
        let setup = Setup {
            _dir: dir,
            _stop: stop,
            plugin,
            person,
            _inbox: inbox,
        };
        setup.until(|tree| tree.contains("ghostty/app")).await;
        setup
    }

    fn fake(&self) -> &FakeGhostty {
        self.plugin.bridge()
    }

    async fn tree(&self) -> String {
        let params = TreeParams {
            root: None,
            depth: None,
            format: Format::Text,
        };
        let tree = self.person.call::<Tree>(&params).await.expect("node.tree");
        tree.to_string()
    }

    /// Wait until the tree satisfies `until`; answers it.
    async fn until(&self, until: impl Fn(&str) -> bool) -> String {
        timed(async {
            loop {
                let tree = self.tree().await;
                if until(&tree) {
                    return tree;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, Error> {
        self.person.request(method, params).await
    }

    /// The summaries of the newest `ghostty.` events, newest first.
    async fn reports(&self) -> Vec<String> {
        let params = QueryParams {
            filter: Filter {
                kind_prefix: Some("ghostty.".into()),
                trace_id: None,
            },
            after_id: None,
            limit: Some(10),
            last: true,
        };
        let found = self
            .person
            .call::<Query>(&params)
            .await
            .expect("event.query");
        found
            .events
            .into_iter()
            .rev()
            .map(|e| format!("{} {}", e.kind, e.summary))
            .collect()
    }

    fn code(result: Result<Value, Error>) -> i64 {
        match result {
            Err(Error::Rpc(e)) => e.code,
            _ => 0,
        }
    }
}

#[tokio::test]
async fn the_tree_has_windows_tabs_and_terminals_mounted_by_tty() {
    let setup = Setup::start().await;
    let tree = setup.tree().await;
    let lines: Vec<&str> = tree.lines().map(str::trim_start).collect();
    assert!(
        lines.contains(&"ghostty/app app \"Ghostty 1.4.0\" [terminal@1]"),
        "{tree}"
    );
    assert!(
        lines.contains(&"ghostty/tab-group-1 window \"zsh\" [gui@1 terminal@1]"),
        "{tree}"
    );
    assert!(
        lines.contains(&"ghostty/tab-1 tab \"zsh\" [gui@1]"),
        "{tree}"
    );
    let terminal = "ghostty/00000000-0000-0000-0000-000000000001 terminal \"zsh\" [gui@1 terminal@1] mount tty:/dev/fake1";
    assert!(lines.contains(&terminal), "{tree}");
}

#[tokio::test]
async fn the_tree_is_published_only_when_it_changed() {
    let setup = Setup::start().await;
    let first = setup.plugin.published();
    let polls = setup.fake().snapshots();
    timed(async {
        while setup.fake().snapshots() < polls + 4 {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    assert_eq!(setup.plugin.published(), first, "no change, no publish");
    setup.fake().retitle("vim");
    setup.until(|t| t.contains("terminal \"vim\"")).await;
    assert_eq!(setup.plugin.published(), first + 1);
}

#[tokio::test]
async fn calls_become_bridge_requests_and_opened_terminals_are_usable_at_once() {
    let setup = Setup::start().await;
    let opened = setup
        .call(
            "terminal.open",
            json!({"node": "ghostty/tab-group-1", "place": "tab", "directory": "/tmp"}),
        )
        .await
        .expect("open");
    let node = opened["node"].as_str().expect("node").to_string();
    assert_eq!(node, "ghostty/00000000-0000-0000-0000-000000000002");
    // No wait: the open answered after the new terminal was published.
    setup
        .call("terminal.send_text", json!({"node": node, "text": "ls\n"}))
        .await
        .expect("send_text");
    setup
        .call(
            "terminal.send_keys",
            json!({"node": node, "keys": ["ctrl-c", "enter"]}),
        )
        .await
        .expect("send_keys");
    setup
        .call("gui.focus", json!({"node": node}))
        .await
        .expect("focus");
    setup
        .call(
            "gui.invoke",
            json!({"node": node, "action": "scroll_to_top"}),
        )
        .await
        .expect("invoke");
    setup
        .call("gui.close", json!({"node": node}))
        .await
        .expect("close");
    let id = "00000000-0000-0000-0000-000000000002".to_string();
    let terminal = || id.clone();
    let element = Element {
        kind: Kind::Terminal,
        id: id.clone(),
        window: "tab-group-1".into(),
    };
    assert_eq!(
        setup.fake().requests(),
        [
            Request::Open {
                place: Place::Tab,
                window: Some("tab-group-1".into()),
                terminal: None,
                directory: Some("/tmp".into()),
                command: None,
            },
            Request::Input {
                terminal: terminal(),
                text: "ls\n".into()
            },
            Request::Key {
                terminal: terminal(),
                key: "c".into(),
                modifiers: "control".into()
            },
            Request::Key {
                terminal: terminal(),
                key: "enter".into(),
                modifiers: String::new()
            },
            Request::Focus(element.clone()),
            Request::Action {
                terminal: terminal(),
                action: "scroll_to_top".into()
            },
            Request::Close(element),
        ]
    );
    setup.until(|t| !t.contains(&id)).await;
}

#[tokio::test]
async fn methods_the_nodes_do_not_declare_are_refused_by_the_core() {
    let setup = Setup::start().await;
    let terminal = "ghostty/00000000-0000-0000-0000-000000000001";
    for (method, params) in [
        ("terminal.output", json!({"node": terminal})),
        ("terminal.search", json!({"node": terminal, "text": "x"})),
        ("terminal.commands", json!({"node": terminal})),
        (
            "terminal.send_text",
            json!({"node": "ghostty/tab-group-1", "text": "x"}),
        ),
        (
            "gui.invoke",
            json!({"node": "ghostty/tab-1", "action": "scroll_to_top"}),
        ),
        ("gui.focus", json!({"node": "ghostty/app"})),
    ] {
        assert_eq!(
            Setup::code(setup.call(method, params).await),
            codes::METHOD_NOT_FOUND,
            "{method}"
        );
    }
    let clipboard = json!({"node": terminal, "action": "copy_to_clipboard"});
    assert_eq!(
        Setup::code(setup.call("gui.invoke", clipboard).await),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        setup.fake().requests(),
        [],
        "nothing refused reached Ghostty"
    );
}

#[tokio::test]
async fn ghostty_going_away_empties_the_tree_is_reported_and_recovers() {
    let setup = Setup::start().await;
    timed(async {
        while setup.reports().await.is_empty() {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    setup.fake().fail(Some(BridgeError::NotRunning));
    setup.until(|t| !t.contains("ghostty/")).await;
    let terminal = json!({"node": "ghostty/00000000-0000-0000-0000-000000000001"});
    assert_eq!(
        Setup::code(setup.call("gui.focus", terminal.clone()).await),
        codes::NO_NODE
    );
    timed(async {
        while setup.reports().await.first().map(String::as_str)
            != Some("ghostty.unavailable Ghostty is not running")
        {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    let params = ProblemsParams {
        since_ms: None,
        format: Format::Text,
    };
    let problems = setup
        .person
        .call::<Problems>(&params)
        .await
        .expect("debug.problems")
        .to_string();
    assert!(
        problems
            .lines()
            .any(|l| l.contains("plugin.unavailable") && l.contains("Ghostty is not running")),
        "{problems}"
    );
    setup.fake().fail(Some(BridgeError::Denied("-1743".into())));
    timed(async {
        while !setup
            .reports()
            .await
            .first()
            .is_some_and(|r| r.contains("macOS refused automation of Ghostty"))
        {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    setup.fake().fail(None);
    setup.until(|t| t.contains("ghostty/app")).await;
    timed(async {
        while setup.reports().await.first().map(String::as_str)
            != Some("ghostty.available Ghostty answers")
        {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    // One event per change of state, not one per poll: the first poll's
    // `available`, then the three changes.
    let kinds: Vec<String> = setup
        .reports()
        .await
        .iter()
        .map(|r| r.split(' ').next().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        kinds,
        [
            "ghostty.available",
            "ghostty.unavailable",
            "ghostty.unavailable",
            "ghostty.available"
        ]
    );
    setup.fake().fail(Some(BridgeError::Timeout));
    assert_eq!(
        Setup::code(setup.call("gui.focus", terminal).await),
        codes::CALL_TIMEOUT
    );
}
