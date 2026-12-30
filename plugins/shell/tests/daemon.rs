//! The shell plugin against an in-process daemon, with report lines written
//! into the spool by the test (no real shell): sessions become nodes that
//! attach by tty, `terminal.commands` lists and filters, each finished
//! command is one event and no problem, a session goes when its process
//! exits, and the spool goes when the plugin stops.

#[path = "support/setup.rs"]
mod support;

use std::io::Write;
use std::path::Path;

use casca_plugin::proto::methods::debug::{Problems, ProblemsParams, Rendered};
use casca_plugin::proto::methods::terminal::CommandsParams;
use support::{Setup, all, placed, wait};
use tokio::process::{Child, Command};

/// A live process to stand for a shell: the system `sleep`, so its process
/// name is `sleep` (the flake's coreutils `sleep` runs as `coreutils`).
fn stand_in() -> Child {
    Command::new("/bin/sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()
        .expect("spawn sleep")
}

fn report(spool: &Path, pid: u32, lines: &[String]) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(spool.join(format!("{pid}.jsonl")))
        .expect("open report file");
    for line in lines {
        writeln!(file, "{line}").expect("write report");
    }
}

fn start(pid: u32, command: &str, at_ms: u64) -> String {
    serde_json::json!({"v": 1, "event": "start", "shell": "sleep", "pid": pid,
        "tty": "/dev/ttys900", "command": command, "directory": "/work", "at_ms": at_ms})
    .to_string()
}

fn end(pid: u32, exit: i32, duration_ms: u64) -> String {
    serde_json::json!({"v": 1, "event": "end", "shell": "sleep", "pid": pid,
        "tty": "/dev/ttys900", "exit": exit, "duration_ms": duration_ms, "at_ms": 0})
    .to_string()
}

#[tokio::test]
async fn reports_become_a_session_with_history_events_and_an_end() {
    let mut setup = Setup::start().await;
    setup.mount("tty:/dev/ttys900").await;
    let mut shell = stand_in();
    let pid = shell.id().expect("pid");
    let node = format!("shell/session-{pid}");
    let spool = setup.spool();
    report(
        &spool,
        pid,
        &[
            "garbage".into(),
            start(pid + 1, "another pid in this file", 1),
            start(pid, "cargo build", 100),
            end(pid, 0, 1500),
            start(pid, "cargo test", 200),
            end(pid, 101, 2500),
            start(pid, "vim notes", 300),
        ],
    );

    let tree = wait(|| async {
        let tree = setup.tree().await;
        tree.iter()
            .any(|n| n.id.to_string() == node && n.label.contains("vim notes (running)"))
            .then_some(tree)
    })
    .await
    .expect("the session node with its running command");
    assert_eq!(
        placed(&tree, &node),
        Some((1, Some("term/t1".into()))),
        "attached under the terminal that mounts its tty"
    );
    let label = tree
        .iter()
        .find(|n| n.id.to_string() == node)
        .map(|n| n.label.clone());
    assert_eq!(
        label.as_deref(),
        Some("sleep in /work: vim notes (running)")
    );

    let listed = setup.commands(pid, all()).await;
    let names: Vec<_> = listed.commands.iter().map(|c| c.command.as_str()).collect();
    assert_eq!(
        names,
        ["vim notes", "cargo test", "cargo build"],
        "newest first, running first"
    );
    let test = listed.commands.get(1).expect("cargo test");
    assert_eq!(
        (
            test.exit_code,
            test.duration_ms,
            test.started_ms,
            test.directory.as_str()
        ),
        (Some(101), Some(2500), Some(200), "/work")
    );
    let failed = setup
        .commands(
            pid,
            CommandsParams {
                failed: true,
                ..all()
            },
        )
        .await;
    assert_eq!(failed.commands.len(), 1);
    let since = setup
        .commands(
            pid,
            CommandsParams {
                since_ms: Some(150),
                limit: Some(1),
                ..all()
            },
        )
        .await;
    assert_eq!(
        (
            since.commands.first().map(|c| c.command.as_str()),
            since.more
        ),
        (Some("vim notes"), true)
    );

    let events = wait(|| async {
        let events = setup.events("shell.command").await;
        (events.len() == 2).then_some(events)
    })
    .await
    .expect("one event per finished command");
    let summaries: Vec<_> = events.iter().map(|e| e.summary.as_str()).collect();
    assert_eq!(
        summaries,
        [
            format!("{node}: exit 0 in 1500 ms: cargo build"),
            format!("{node}: exit 101 in 2500 ms: cargo test"),
        ]
    );
    assert!(
        events.iter().all(|e| e.actor.starts_with("shell#")),
        "recorded by the plugin"
    );
    let problems = setup
        .person
        .call::<Problems>(&ProblemsParams::default())
        .await
        .expect("problems");
    let Rendered::Data(problems) = problems else {
        unreachable!("json by default")
    };
    assert!(
        problems.problems.is_empty(),
        "a failed command is not a casca problem"
    );

    shell.kill().await.expect("kill");
    wait(|| async {
        let tree = setup.tree().await;
        (!tree.iter().any(|n| n.id.to_string() == node)).then_some(())
    })
    .await
    .expect("the session goes when its process exits");
    let file = spool.join(format!("{pid}.jsonl"));
    wait(|| {
        let gone = !file.exists();
        async move { gone.then_some(()) }
    })
    .await
    .expect("its report file goes too");

    setup.stop_plugin().await.expect("plugin stops cleanly");
    assert!(
        !spool.exists(),
        "the spool goes with the plugin, so hooks go quiet"
    );
}

#[tokio::test]
async fn a_second_instance_is_refused_and_leaves_the_spool() {
    let setup = Setup::start().await;
    let home = setup.dir.path().to_owned();
    let socket = home.join(casca_core::SOCKET_FILE);
    let second = casca_shell::serve(&home, &socket, std::future::pending()).await;
    assert!(second.is_err(), "only one shell plugin may join");
    assert!(setup.spool().exists(), "the running plugin's spool stays");
}

#[tokio::test]
async fn reports_written_before_the_plugin_started_are_read() {
    let mut setup = Setup::start().await;
    setup.stop_plugin().await.expect("plugin stops");
    let shell = stand_in();
    let pid = shell.id().expect("pid");
    std::fs::create_dir(setup.spool()).expect("spool left behind");
    report(
        &setup.spool(),
        pid,
        &[start(pid, "make", 1), end(pid, 2, 10)],
    );
    setup.start_plugin();
    let listed = wait(|| async {
        let found = setup
            .tree()
            .await
            .iter()
            .any(|n| n.id.to_string() == format!("shell/session-{pid}"));
        if found {
            Some(setup.commands(pid, all()).await)
        } else {
            None
        }
    })
    .await
    .expect("the session from the earlier reports");
    assert_eq!(
        listed
            .commands
            .first()
            .map(|c| (c.command.as_str(), c.exit_code)),
        Some(("make", Some(2)))
    );
    drop(shell);
}

#[test]
fn the_shipped_manifests_parse() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("manifests");
    for name in ["shell.json", "agent.shell.json"] {
        let text = std::fs::read_to_string(dir.join(name)).expect("manifest file");
        let parsed = serde_json::from_str::<casca_plugin::proto::Manifest>(&text);
        assert!(parsed.is_ok(), "{name}: {parsed:?}");
    }
}
