//! The participants that exist, started confined by the runtime with the
//! permissions their own manifests declare: the tmux plugin against a
//! private tmux server this test starts (`-L` own name, `-f /dev/null`),
//! the shell plugin with reports written into its spool by the test, and
//! the scripted example agent. Needs the workspace built (`just build`):
//! the binaries are taken from beside this test binary.

#[path = "support/home.rs"]
mod home;

use std::path::{Path, PathBuf};
use std::time::Duration;

use casca_client::Client;
use casca_proto::methods::agent::{Ask, AskParams};
use casca_proto::methods::debug::Rendered;
use casca_proto::methods::node::{Tree, TreeNode, TreeParams};
use casca_proto::methods::runtime::{RunState, STARTED_EVENT};
use casca_proto::methods::task::Request;
use casca_proto::{Name, NodeId};
use home::{Home, events, payload, problems, start, stop, timed, wait_for};
use serde_json::{Value, json};

/// A binary of the workspace, beside this test's `deps/` directory.
#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
fn workspace_binary(relative: &str) -> PathBuf {
    let me = std::env::current_exe().expect("test setup");
    let debug = me
        .parent()
        .and_then(Path::parent)
        .expect("test binary in target/<profile>/deps");
    let path = debug.join(relative);
    if !path.is_file() {
        panic!("{} is not built: run `just build` first", path.display());
    }
    path
}

/// A plugin's shipped manifest, with `run` added.
fn shipped(plugin: &str, file: &str, run: Value) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins")
        .join(plugin)
        .join("manifests")
        .join(file);
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("shipped manifest")).expect("json");
    if let Some(fields) = manifest.as_object_mut() {
        fields.insert("run".into(), run);
    }
    manifest
}

/// Which launcher started `who`, from its last `runtime.started` event.
async fn launched_by(person: &Client, who: &str) -> Value {
    let mut launcher = Value::Null;
    for event in events(person, STARTED_EVENT).await {
        let p = payload(person, &event).await;
        if p.get("agent").and_then(Value::as_str) == Some(who) {
            launcher = p.get("launcher").cloned().unwrap_or_default();
        }
    }
    launcher
}

/// Load the manifests written after the core started.
async fn reload(person: &Client) {
    person
        .request("manifest.reload", json!({}))
        .await
        .expect("manifest.reload");
}

async fn tree(person: &Client) -> Vec<TreeNode> {
    match person.call::<Tree>(&TreeParams::default()).await {
        Ok(Rendered::Data(tree)) => tree.nodes,
        _ => Vec::new(),
    }
}

/// Poll the tree until a node satisfies `want`; on a timeout, fail with
/// the tree, the problems and the participant's log.
#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
async fn tree_has(home: &Home, person: &Client, who: &str, want: impl Fn(&TreeNode) -> bool) {
    let mut nodes = Vec::new();
    for _ in 0..300 {
        nodes = tree(person).await;
        if nodes.iter().any(&want) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let read = |p: String| std::fs::read_to_string(home.path().join(p)).unwrap_or_default();
    panic!(
        "not in the tree: {nodes:#?}\nproblems: {}\nlog:\n{}\npolicy:\n{}",
        problems(person).await,
        read(format!("runtime/logs/{who}.log")),
        read(format!("runtime/sandbox/{who}/policy.json")),
    );
}

/// A tmux server of this test's own, with an empty configuration.
struct Tmux {
    name: String,
}

impl Tmux {
    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new("tmux");
        command
            .args(["-L", &self.name, "-f", "/dev/null"])
            .env_remove("TMUX")
            .env("ENV", "/dev/null");
        command
    }

    fn start() -> Tmux {
        let tmux = Tmux {
            name: format!("casca-sbx-{}", std::process::id()),
        };
        let out = tmux
            .command()
            .args(["new-session", "-d", "-s", "main", "/bin/sh"])
            .output()
            .expect("tmux runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        tmux
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let socket = self
            .command()
            .args(["display", "-p", "#{socket_path}"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let _ = self.command().arg("kill-server").output();
        // tmux leaves the socket file of a killed server; this one is ours.
        if let Ok(socket) = socket
            && !socket.is_empty()
        {
            let _ = std::fs::remove_file(socket);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tmux_plugin_runs_confined_with_its_manifest() {
    timed(async {
        let tmux = Tmux::start();
        let binary = workspace_binary("casca-tmux");
        let mut home = Home::start(&[]).await;
        let run = json!({"command": binary, "args": ["--home", home.path(), "-L", tmux.name]});
        home.write_manifest(&shipped("tmux", "tmux.json", run));
        home.runtime(false).await;
        let person = home.person().await;
        reload(&person).await;
        start(&person, "tmux").await;
        wait_for(&home, &person, "tmux", RunState::Running).await;
        assert_eq!(launched_by(&person, "tmux").await, "nono");
        tree_has(&home, &person, "tmux", |n| {
            n.id.to_string().starts_with("tmux/") && n.label.contains("main")
        })
        .await;
        assert!(!events(&person, "tmux.available").await.is_empty());
        stop(&person, "tmux").await;
        drop(tmux);
        home.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shell_plugin_runs_confined_with_its_manifest() {
    timed(async {
        let binary = workspace_binary("casca-shell");
        let mut home = Home::start(&[]).await;
        let run = json!({"command": binary, "args": ["--home", home.path()]});
        home.write_manifest(&shipped("shell", "shell.json", run));
        home.runtime(false).await;
        let person = home.person().await;
        reload(&person).await;
        start(&person, "shell").await;
        wait_for(&home, &person, "shell", RunState::Running).await;
        assert_eq!(launched_by(&person, "shell").await, "nono");
        // A live process to stand for a shell, and what its hook would write.
        // The system `sleep`: the flake's runs under the process name
        // `coreutils`, which the plugin's `pgrep -x sleep` would not find.
        let mut stand_in = tokio::process::Command::new("/bin/sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .expect("sleep");
        let pid = stand_in.id().expect("pid");
        let line = json!({"v": 1, "event": "start", "shell": "sleep", "pid": pid,
            "tty": "/dev/ttys900", "command": "cargo build", "directory": "/work", "at_ms": 1});
        let spool = home.path().join("shell");
        for _ in 0..100 {
            if spool.is_dir() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        std::fs::write(spool.join(format!("{pid}.jsonl")), format!("{line}\n")).expect("report");
        let node = format!("shell/session-{pid}");
        tree_has(&home, &person, "shell", |n| {
            n.id.to_string() == node && n.label.contains("cargo build")
        })
        .await;
        // The session goes when its shell ends: confined, the plugin's
        // `pgrep` can see the process outside the sandbox.
        stand_in.kill().await.expect("kill the stand-in");
        let mut gone = false;
        for _ in 0..300 {
            if !tree(&person).await.iter().any(|n| n.id.to_string() == node) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            gone,
            "the ended shell's session stayed: {}",
            problems(&person).await
        );
        stop(&person, "shell").await;
        home.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_example_agent_runs_confined_and_answers() {
    timed(async {
        let binary = workspace_binary("examples/agent");
        let manifest = json!({"name": "agent.example", "kind": "agent", "role": "scripted example agent",
            "run": {"command": binary}});
        let mut home = Home::start(&[manifest]).await;
        home.runtime(false).await;
        let person = home.person().await;
        start(&person, "agent.example").await;
        wait_for(&home, &person, "agent.example", RunState::Running).await;
        assert_eq!(launched_by(&person, "agent.example").await, "nono");
        let ask = AskParams {
            to: Some(Name::new("agent.example").expect("name")),
            about: None,
            request: Request {
                text: "hello there".into(),
                data: None,
            },
            budget: None,
            done_when: vec![],
            start_when: vec![],
        };
        let asked = person.call::<Ask>(&ask).await.expect("ask");
        let task: NodeId = asked.task;
        for _ in 0..200 {
            let results = events(&person, "task.result").await;
            if results.iter().any(|e| e.summary.contains("echo: hello there")) {
                stop(&person, "agent.example").await;
                home.stop().await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{task} got no answer; problems: {}", problems(&person).await);
    })
    .await;
}
