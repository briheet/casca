//! End to end against REAL tmux servers that each test starts with its own
//! socket name (`-L casca-test-<random>`, `-f /dev/null`, `/bin/sh` panes)
//! and kills when it ends, also on failure. Never the default server.
//! An in-process core; the plugin runs in the test's runtime.

use std::time::{Duration, Instant};

use casca_client::Client;
use casca_core::{Daemon as Core, SOCKET_FILE};
use casca_proto::methods::debug::Rendered;
use casca_proto::methods::event::{Query, QueryParams};
use casca_proto::methods::gui::{Close, Focus, Target};
use casca_proto::methods::node::{Publish, PublishParams, Tree, TreeParams, TreeResult};
use casca_proto::methods::terminal::{
    Open, OpenParams, Output, OutputParams, Place, Search, SearchParams, SendKeys, SendKeysParams,
    SendText, SendTextParams,
};
use casca_proto::{ClientKind, Filter, Name, Node, NodeId};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const WAIT: Duration = Duration::from_secs(10);

/// A private tmux server. Dropping it kills the server.
struct Server {
    name: String,
    /// The socket file, once started.
    socket: std::sync::OnceLock<String>,
}

impl Server {
    fn new() -> Server {
        Server {
            name: format!("casca-test-{:016x}", fastrand::u64(..)),
            socket: std::sync::OnceLock::new(),
        }
    }

    /// The only way these tests run tmux: on this server's socket, and
    /// either starting it with an empty configuration (`start`) or only
    /// connecting, never starting one (`-N`).
    fn command(&self, start: bool) -> std::process::Command {
        let mut command = std::process::Command::new("tmux");
        command.args(["-L", &self.name]);
        if start {
            command.args(["-f", "/dev/null"]);
        } else {
            command.arg("-N");
        }
        // Not the caller's tmux, even if the tests run inside one.
        command.env_remove("TMUX").env("ENV", "/dev/null");
        command
    }

    /// Start it with one session `main` of 120x40.
    async fn start(&self) {
        let mut start = tokio::process::Command::from(self.command(true));
        let new = [
            "new-session",
            "-d",
            "-s",
            "main",
            "-x",
            "120",
            "-y",
            "40",
            "/bin/sh",
        ];
        let out = start.args(new).output().await.expect("tmux runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // The only configuration it loaded is the empty one.
        assert_eq!(
            self.tmux(&["display", "-p", "#{config_files}"]).await,
            "/dev/null"
        );
        // Panes this test or the plugin opens run /bin/sh, never the person's shell.
        self.tmux(&["set-option", "-g", "default-shell", "/bin/sh"])
            .await;
        let path = self.tmux(&["display", "-p", "#{socket_path}"]).await;
        let _ = self.socket.set(path);
    }

    /// Run tmux on this (running) server; its output.
    async fn tmux(&self, args: &[&str]) -> String {
        let out = tokio::process::Command::from(self.command(false))
            .args(args)
            .output()
            .await
            .expect("tmux runs");
        assert!(
            out.status.success(),
            "tmux {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
    }

    async fn kill(&self) {
        let _ = tokio::process::Command::from(self.command(false))
            .arg("kill-server")
            .output()
            .await;
    }

    /// A client with a pty, as a person's terminal would have, attached to
    /// `session`; its tty.
    #[expect(
        clippy::panic,
        reason = "a helper that does not get what the test needs fails it"
    )]
    async fn client(&self, session: &str) -> (tokio::process::Child, String) {
        let attach = format!("tmux -N -L {} attach -t {session}", self.name);
        let mut script = tokio::process::Command::new("script");
        if cfg!(target_os = "macos") {
            script.args(["-q", "/dev/null", "sh", "-c", &attach]);
        } else {
            script.args(["-qfc", &attach, "/dev/null"]);
        }
        let child = script
            .env_remove("TMUX")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("script runs");
        for _ in 0..100 {
            let clients = self
                .tmux(&["list-clients", "-F", "#{client_control_mode} #{client_tty}"])
                .await;
            if let Some(tty) = clients.lines().find_map(|l| l.strip_prefix("0 ")) {
                return (child, tty.to_owned());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the pty client did not attach");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Also when the test failed: never leave a server behind.
        let _ = self.command(false).arg("kill-server").output();
        // tmux leaves the socket file of a killed server.
        if let Some(path) = self.socket.get() {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct Casca {
    dir: tempfile::TempDir,
    _core: (oneshot::Sender<()>, JoinHandle<anyhow::Result<()>>),
    person: Client,
}

impl Casca {
    async fn start() -> Casca {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("c")
            .permissions(private)
            .tempdir()
            .expect("test setup");
        let listener = Core::bind(dir.path()).await.expect("test setup");
        let core = Core::open(dir.path()).expect("test setup");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        let (person, _inbox) = Client::connect(dir.path().join(SOCKET_FILE))
            .await
            .expect("test setup");
        person
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("test setup");
        Casca {
            dir,
            _core: (stop, task),
            person,
        }
    }

    fn plugin(&self, server: &Server) -> JoinHandle<()> {
        let socket = self.dir.path().join(SOCKET_FILE);
        let name = server.name.clone();
        tokio::spawn(async move {
            casca_tmux::run(&socket, Some(name))
                .await
                .expect("test setup");
        })
    }

    /// The tree as `depth id kind label` lines (plus ` mount <key>`).
    #[expect(
        clippy::panic,
        reason = "a helper that does not get what the test needs fails it"
    )]
    async fn tree(&self) -> Vec<String> {
        let params = TreeParams {
            root: None,
            depth: None,
            format: Default::default(),
        };
        let Rendered::Data(TreeResult { nodes, .. }) =
            self.person.call::<Tree>(&params).await.expect("test setup")
        else {
            panic!("tree as text");
        };
        nodes
            .iter()
            .map(|n| {
                let mount = n
                    .mount
                    .as_ref()
                    .map(|m| format!(" mount {m}"))
                    .unwrap_or_default();
                format!("{} {} {} {}{mount}", n.depth, n.id, n.kind, n.label)
            })
            .collect()
    }

    /// Wait until some line of the tree satisfies `want`; the tree then.
    async fn until(&self, what: &str, want: impl Fn(&[String]) -> bool) -> Vec<String> {
        let start = Instant::now();
        loop {
            let tree = self.tree().await;
            if want(&tree) {
                return tree;
            }
            assert!(start.elapsed() < WAIT, "{what}; tree:\n{}", tree.join("\n"));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Wait until there are `n` events of `kind`.
    async fn count(&self, kind: &str, n: usize) {
        let start = Instant::now();
        while self.events(kind).await != n {
            assert!(
                start.elapsed() < WAIT,
                "{} {kind} events, not {n}",
                self.events(kind).await
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn events(&self, kind: &str) -> usize {
        let params = QueryParams {
            filter: Filter {
                kind_prefix: Some(Name::new(kind).expect("test setup")),
                trace_id: None,
            },
            ..QueryParams::default()
        };
        self.person
            .call::<Query>(&params)
            .await
            .expect("test setup")
            .events
            .len()
    }
}

fn has(tree: &[String], part: &str) -> bool {
    tree.iter().any(|l| l.contains(part))
}

fn node(id: &str) -> NodeId {
    id.parse().expect("test setup")
}

/// The `tmux/p<n>` of the first pane in the tree.
fn first_pane(tree: &[String]) -> NodeId {
    let line = tree.iter().find(|l| l.contains(" pane ")).expect("a pane");
    node(line.split(' ').nth(1).expect("test setup"))
}

#[tokio::test]
async fn the_tree_follows_the_server_through_notifications() {
    let server = Server::new();
    server.start().await;
    let casca = Casca::start().await;
    let _plugin = casca.plugin(&server);
    let tree = casca
        .until("main published", |t| has(t, "tmux/s0 session main"))
        .await;
    assert_eq!(
        tree[0],
        format!(
            "0 tmux/server server tmux server {}: sessions no client shows",
            server.name
        )
    );
    assert_eq!(tree[1], "1 tmux/s0 session main");
    assert!(tree[2].starts_with("2 tmux/w0 window 0: "), "{tree:?}");
    let pane = server
        .tmux(&["display", "-p", "-t", "main", "#{pane_tty}"])
        .await;
    assert!(
        tree[3].starts_with("3 tmux/p0 pane ") && tree[3].ends_with(&format!("mount tty:{pane}")),
        "{tree:?}"
    );

    // Each change is seen well within the periodic refresh (1 s): from a notification.
    let quick = |what: &'static str| (what, Instant::now());
    let (what, at) = quick("new window");
    server
        .tmux(&["new-window", "-t", "main", "-n", "second"])
        .await;
    casca.until(what, |t| has(t, "window 1: second")).await;
    assert!(
        at.elapsed() < Duration::from_millis(900),
        "{what} took {:?}",
        at.elapsed()
    );
    let (what, at) = quick("rename");
    server
        .tmux(&["rename-window", "-t", "main:1", "third"])
        .await;
    casca.until(what, |t| has(t, "window 1: third")).await;
    assert!(
        at.elapsed() < Duration::from_millis(900),
        "{what} took {:?}",
        at.elapsed()
    );
    let (what, at) = quick("split");
    server.tmux(&["split-window", "-t", "main:1"]).await;
    let tree = casca
        .until(what, |t| {
            t.iter().filter(|l| l.contains(" pane ")).count() == 3
        })
        .await;
    assert!(
        at.elapsed() < Duration::from_millis(900),
        "{what} took {:?}",
        at.elapsed()
    );
    let (what, at) = quick("kill");
    server.tmux(&["kill-window", "-t", "main:1"]).await;
    casca
        .until(what, |t| {
            !has(t, "third") && t.iter().filter(|l| l.contains(" pane ")).count() == 1
        })
        .await;
    assert!(
        at.elapsed() < Duration::from_millis(900),
        "{what} took {:?}",
        at.elapsed()
    );
    assert_eq!(tree.len(), 7);
    server.kill().await;
}

#[tokio::test]
async fn terminal_and_gui_calls_work_on_real_panes() {
    let server = Server::new();
    server.start().await;
    let casca = Casca::start().await;
    let _plugin = casca.plugin(&server);
    let tree = casca.until("a pane", |t| has(t, " pane ")).await;
    let first = first_pane(&tree);
    let p = &casca.person;

    let opened = p
        .call::<Open>(&OpenParams {
            node: first.clone(),
            place: Place::Split,
            directory: Some("/tmp".into()),
            command: None,
        })
        .await
        .unwrap()
        .node;
    // The new pane is in the tree when `open` answers.
    assert!(has(&casca.tree().await, &opened.to_string()));
    let text = SendTextParams {
        node: opened.clone(),
        text: "echo casca-$((6*7)) in $(pwd)".into(),
    };
    p.call::<SendText>(&text).await.unwrap();
    let keys = SendKeysParams {
        node: opened.clone(),
        keys: vec!["enter".into()],
    };
    let start = Instant::now();
    p.call::<SendKeys>(&keys).await.unwrap();
    let send_keys_ms = start.elapsed().as_secs_f64() * 1000.0;

    let read = OutputParams {
        node: opened.clone(),
        command: None,
        start: 0,
        max_bytes: None,
    };
    let mut output = String::new();
    for _ in 0..100 {
        output = p.call::<Output>(&read).await.unwrap().text;
        if output.contains("casca-42 in /tmp") || output.contains("casca-42 in /private/tmp") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(output.contains("casca-42 in "), "{output}");
    let start = Instant::now();
    let found = p
        .call::<Search>(&SearchParams {
            node: opened.clone(),
            text: "casca-42 in".into(),
            limit: Some(5),
        })
        .await
        .unwrap();
    let search_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(found.matches.len(), 1, "{found:?}");
    println!("end to end: send_keys {send_keys_ms:.2} ms, search {search_ms:.2} ms");

    p.call::<Focus>(&Target {
        node: first.clone(),
    })
    .await
    .unwrap();
    let active = server
        .tmux(&["display", "-p", "-t", "main", "#{pane_id}"])
        .await;
    assert_eq!(
        format!("tmux/p{}", active.trim_start_matches('%')),
        first.to_string()
    );
    p.call::<Close>(&Target {
        node: opened.clone(),
    })
    .await
    .unwrap();
    casca
        .until("closed pane gone", |t| !has(t, &opened.to_string()))
        .await;
    // The paste buffer is gone again.
    assert_eq!(server.tmux(&["list-buffers"]).await, "");
    server.kill().await;
}

#[tokio::test]
async fn attaching_changes_no_size_layout_option_or_binding() {
    let server = Server::new();
    server.start().await;
    server.tmux(&["split-window", "-t", "main"]).await;
    let state = || async {
        [
            server
                .tmux(&[
                    "list-windows",
                    "-a",
                    "-F",
                    "#{window_id} #{window_width}x#{window_height} #{window_layout}",
                ])
                .await,
            server.tmux(&["show-options", "-g"]).await,
            server.tmux(&["show-window-options", "-g"]).await,
            server.tmux(&["list-keys"]).await,
            server.tmux(&["list-buffers"]).await,
        ]
    };
    let before = state().await;
    let casca = Casca::start().await;
    let _plugin = casca.plugin(&server);
    casca.until("published", |t| has(t, " pane ")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state().await, before);
    assert!(before[0].contains(" 120x40 "), "{}", before[0]);
    server.kill().await;
}

#[tokio::test]
async fn client_ttys_are_roots_under_the_terminal_that_mounts_them() {
    let server = Server::new();
    server.start().await;
    server
        .tmux(&["new-session", "-d", "-s", "spare", "/bin/sh"])
        .await;
    let (_client, tty) = server.client("main").await;
    let casca = Casca::start().await;
    // Any terminal that mounts the client's tty; the plugin knows nothing of it.
    let (terminal, _inbox) = Client::connect(casca.dir.path().join(SOCKET_FILE))
        .await
        .unwrap();
    terminal
        .hello("term".into(), ClientKind::Plugin, vec![])
        .await
        .unwrap();
    let t1 = Node::new("t1".into(), "terminal".into(), "a terminal").mount(format!("tty:{tty}"));
    terminal
        .call::<Publish>(&PublishParams { roots: vec![t1] })
        .await
        .unwrap();
    let _plugin = casca.plugin(&server);
    let id = format!("c{}", tty.replace('/', "-"));
    let tree = casca
        .until("client root", |t| has(t, &id) && has(t, "spare"))
        .await;
    let lines: Vec<String> = tree
        .iter()
        .map(|l| l.split(' ').take(3).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(lines[0], "0 term/t1 terminal");
    assert_eq!(lines[1], format!("1 tmux/{id} client"));
    assert_eq!(lines[2], "2 tmux/s0 session");
    assert!(
        lines.iter().any(|l| l == "0 tmux/server server"),
        "{tree:?}"
    );
    assert!(has(&tree, "session spare"));
    server.kill().await;
}

#[tokio::test]
async fn no_server_is_reported_once_and_servers_that_come_and_go_are_followed() {
    let server = Server::new();
    let casca = Casca::start().await;
    let _plugin = casca.plugin(&server);
    casca.count("tmux.unavailable", 1).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        casca.events("tmux.unavailable").await,
        1,
        "one report per outage"
    );
    assert!(!has(&casca.tree().await, "tmux/"));
    let problems = casca
        .person
        .request("debug.problems", serde_json::json!({"format": "text"}))
        .await
        .unwrap()
        .to_string();
    assert!(
        problems.contains("plugin.unavailable")
            && problems.contains(&format!("no tmux server on socket {}", server.name)),
        "{problems}"
    );
    // The attempts started no server: there is not even a socket file.
    let probe = server.command(false).arg("list-sessions").output().unwrap();
    assert!(
        String::from_utf8_lossy(&probe.stderr).contains("No such file"),
        "{probe:?}"
    );

    for round in 0..2 {
        server.start().await;
        casca
            .until("server appeared", |t| has(t, "tmux/s0 session main"))
            .await;
        casca.count("tmux.available", round + 1).await;
        server.kill().await;
        casca.until("server gone", |t| !has(t, "tmux/")).await;
        casca.count("tmux.unavailable", round + 2).await;
    }
}

#[test]
fn test_servers_start_with_an_empty_config_and_are_otherwise_never_started() {
    let server = Server::new();
    let args = |start| -> Vec<String> {
        let command = server.command(start);
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(args(true), ["-L", server.name.as_str(), "-f", "/dev/null"]);
    assert_eq!(args(false), ["-L", server.name.as_str(), "-N"]);
}
