//! The supervisor without a core: real child processes from small shell
//! scripts, in a temporary casca home.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use casca_proto::manifest::Manifest;
use casca_proto::methods::runtime::{
    FAILED_EVENT, RunState, Running, STARTED_EVENT, STOPPED_EVENT, USAGE_EVENT,
};
use casca_proto::methods::task::Usage;
use casca_proto::{Name, codes};
use casca_runtime::{Caps, Direct, LOG_DIR, Report, Supervisor};
use serde_json::json;
use tokio::sync::mpsc;

const LIMIT: Duration = Duration::from_secs(10);

struct Fixture {
    home: tempfile::TempDir,
    supervisor: Supervisor,
    reports: mpsc::Receiver<Report>,
}

impl Fixture {
    fn new(caps: Caps) -> Fixture {
        let home = tempfile::Builder::new()
            .prefix("rt")
            .tempdir()
            .expect("test setup");
        let socket = home.path().join("casca.sock");
        let (supervisor, reports) =
            Supervisor::new(Box::new(Direct), home.path().to_owned(), socket, caps);
        Fixture {
            home,
            supervisor,
            reports,
        }
    }

    /// Short grace and a start timeout no test reaches by accident.
    fn quick() -> Fixture {
        Fixture::new(Caps {
            grace: Duration::from_secs(1),
            start_timeout: Duration::from_secs(60),
            ..Caps::default()
        })
    }

    /// An executable script `name` with `body`, and an agent manifest
    /// running it with `extra` manifest fields under `run`.
    fn agent(&self, name: &str, body: &str, limits: serde_json::Value) -> Manifest {
        let bin = self.home.path().join("bin");
        std::fs::create_dir_all(&bin).expect("test setup");
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("test setup");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .expect("test setup");
        self.manifest(name, &path.display().to_string(), limits)
    }

    fn manifest(&self, name: &str, command: &str, limits: serde_json::Value) -> Manifest {
        let manifest = json!({"name": name, "kind": "agent",
            "run": {"command": command, "limits": limits}});
        Manifest::parse(manifest.to_string().as_bytes()).expect("test setup")
    }

    /// A file the scripts write into: they run in `<home>/runtime`.
    fn work(&self, file: &str) -> PathBuf {
        self.home.path().join("runtime").join(file)
    }

    async fn report(&mut self) -> Report {
        tokio::time::timeout(LIMIT, self.reports.recv())
            .await
            .expect("no report in time")
            .expect("reports closed")
    }

    /// The next report that is not a usage report.
    async fn change(&mut self) -> Report {
        loop {
            let report = self.report().await;
            if report.kind != USAGE_EVENT {
                return report;
            }
        }
    }

    async fn start(&mut self, manifest: &Manifest) -> Running {
        let running = self
            .supervisor
            .start(manifest, None)
            .await
            .expect("test setup");
        if running.state == RunState::Starting {
            assert_eq!(self.report().await.kind, STARTED_EVENT);
        }
        running
    }

    /// Wait until the pid written to `file` by a script exists.
    #[expect(
        clippy::panic,
        reason = "a helper that does not get what the test needs fails it"
    )]
    async fn pid_in(&self, file: &str) -> u32 {
        for _ in 0..100 {
            if let Ok(pid) = std::fs::read_to_string(self.work(file))
                && let Ok(pid) = pid.trim().parse()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no pid in {file}");
    }
}

/// Whether process `pid` exists, polled for up to two seconds until it does not.
async fn gone(pid: u32) -> bool {
    for _ in 0..40 {
        let alive = std::process::Command::new("/bin/sh")
            .args(["-c", r#"kill -0 "$1" 2>/dev/null"#, "probe"])
            .arg(pid.to_string())
            .status()
            .expect("test setup")
            .success();
        if !alive {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn name(s: &str) -> Name {
    Name::new(s).expect("test setup")
}

#[tokio::test]
async fn an_agent_starts_and_stops_with_its_group() {
    let mut f = Fixture::quick();
    let m = f.agent("a", "sleep 300 & echo $! > a.child\nwait", json!({}));
    let started = f.start(&m).await;
    assert_eq!(started.state, RunState::Starting);
    let pid = started.pid.unwrap();
    let child = f.pid_in("a.child").await;
    f.supervisor.connected(&name("a"));
    assert_eq!(f.supervisor.list()[0].state, RunState::Running);

    let stopped = f.supervisor.stop(&name("a"), "test is done").await.unwrap();
    assert_eq!(stopped.state, RunState::Stopped);
    assert_eq!(stopped.reason, "stopped: test is done; killed by signal 15");
    let report = f.change().await;
    assert_eq!(
        (report.kind, report.running.state),
        (STOPPED_EVENT, RunState::Stopped)
    );
    assert!(
        gone(pid).await && gone(child).await,
        "the agent or its child survived"
    );
}

#[tokio::test]
async fn a_missing_or_relative_executable_fails_to_start() {
    let mut f = Fixture::quick();
    let missing = f.manifest("m", "/nonexistent/casca-agent", json!({}));
    let running = f.start(&missing).await;
    assert_eq!(running.state, RunState::Failed);
    assert!(
        running
            .reason
            .starts_with("cannot start /nonexistent/casca-agent"),
        "{}",
        running.reason
    );
    let report = f.report().await;
    assert_eq!(
        (report.kind, report.running.state),
        (FAILED_EVENT, RunState::Failed)
    );

    let relative = f.manifest("r", "sleep", json!({}));
    let running = f.start(&relative).await;
    assert_eq!(
        running.reason,
        "sleep is not an absolute path; agents get no PATH"
    );
    assert_eq!(f.report().await.kind, FAILED_EVENT);
}

#[tokio::test]
async fn an_agent_that_exits_is_recorded_not_restarted() {
    let mut f = Fixture::quick();
    let crash = f.agent(
        "crash",
        "sleep 300 & echo $! > crash.child\nexit 3",
        json!({}),
    );
    f.start(&crash).await;
    let report = f.change().await;
    assert_eq!(report.kind, FAILED_EVENT);
    assert_eq!(report.running.state, RunState::Exited);
    assert_eq!(report.running.reason, "exited with code 3");
    // The child it left behind is stopped too.
    assert!(gone(f.pid_in("crash.child").await).await);

    let clean = f.agent("clean", "exit 0", json!({}));
    f.start(&clean).await;
    let report = f.change().await;
    assert_eq!(
        (report.kind, report.running.reason.as_str()),
        (STOPPED_EVENT, "exited with code 0")
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let states: Vec<_> = f.supervisor.list().into_iter().map(|r| r.state).collect();
    assert_eq!(states, [RunState::Exited, RunState::Exited]);
}

#[tokio::test]
async fn an_agent_that_ignores_term_is_killed_after_the_grace() {
    let mut f = Fixture::quick();
    let m = f.agent(
        "stubborn",
        "trap '' TERM\nsleep 300 & echo $! > s.child\nwhile :; do sleep 1; done",
        json!({}),
    );
    let pid = f.start(&m).await.pid.unwrap();
    let child = f.pid_in("s.child").await;
    let stopped = f.supervisor.stop(&name("stubborn"), "test").await.unwrap();
    assert_eq!(
        stopped.reason,
        "stopped: test; killed by signal 9 after a 1s grace"
    );
    assert!(stopped.wall_ms >= 1000);
    assert!(gone(pid).await && gone(child).await);
}

#[tokio::test]
async fn the_wall_time_limit_stops_the_agent() {
    let mut f = Fixture::quick();
    let m = f.agent("slow", "sleep 300", json!({"wall_ms": 400}));
    f.start(&m).await;
    let mut usage_reports = 0;
    let report = loop {
        let report = f.report().await;
        if report.kind != USAGE_EVENT {
            break report;
        }
        usage_reports += 1;
    };
    assert_eq!(usage_reports, 3, "one per quarter before the limit");
    assert_eq!(report.kind, FAILED_EVENT);
    assert_eq!(report.running.state, RunState::Stopped);
    assert_eq!(
        report.running.reason,
        "over its wall-time limit of 400ms; killed by signal 15"
    );
}

#[tokio::test]
async fn reported_tokens_past_the_limit_stop_the_agent() {
    let mut f = Fixture::quick();
    let m = f.agent("spender", "sleep 300", json!({"tokens": 1000}));
    f.start(&m).await;
    let usage = |tokens_in| Usage {
        tokens_in,
        cost_usd: 0.5,
        ..Usage::default()
    };
    let task: casca_proto::NodeId = "task/1".parse().unwrap();
    f.supervisor
        .usage(
            &name("spender"),
            task.clone(),
            usage(600),
            false,
            Some(name("t1")),
        )
        .await;
    let report = f.report().await;
    assert_eq!(
        (report.kind, report.running.usage.tokens()),
        (USAGE_EVENT, 600)
    );
    assert_eq!(report.traces, [name("t1")]);
    f.supervisor
        .usage(&name("spender"), task, usage(1200), false, Some(name("t1")))
        .await;
    let report = f.change().await;
    assert_eq!(report.kind, FAILED_EVENT);
    assert_eq!(
        report.running.reason,
        "over its token limit: used 1200 tokens of a limit of 1000; killed by signal 15"
    );
    // The stop is in the trace of the task that used the tokens.
    assert_eq!(report.traces, [name("t1")]);
}

#[tokio::test]
async fn the_agent_sees_only_the_listed_environment_and_its_output_is_logged() {
    let mut f = Fixture::quick();
    let m = f.manifest("env", "/usr/bin/env", json!({}));
    f.start(&m).await;
    assert_eq!(f.change().await.running.reason, "exited with code 0");
    let log = std::fs::read_to_string(f.home.path().join(LOG_DIR).join("env.log")).unwrap();
    let mut lines: Vec<&str> = log.lines().collect();
    lines.sort_unstable();
    let socket = format!(
        "CASCA_SOCKET={}",
        f.home.path().join("casca.sock").display()
    );
    let home = format!("CASCA_HOME={}", f.home.path().display());
    assert_eq!(lines, ["CASCA_AGENT=env", home.as_str(), socket.as_str()]);
}

#[tokio::test]
async fn caps_and_double_starts_are_refused() {
    let mut f = Fixture::new(Caps {
        max_agents: 1,
        grace: Duration::from_secs(1),
        ..Caps::default()
    });
    let one = f.agent("one", "sleep 300", json!({}));
    let two = f.agent("two", "sleep 300", json!({}));
    f.start(&one).await;
    let again = f.supervisor.start(&one, None).await.unwrap_err();
    assert_eq!(again.code, codes::NOT_ALLOWED);
    let over = f.supervisor.start(&two, None).await.unwrap_err();
    assert_eq!(over.code, codes::LIMIT_EXCEEDED);
    f.supervisor.stop_all("test").await;
    assert_eq!(f.supervisor.list()[0].state, RunState::Stopped);
}

#[tokio::test]
async fn an_agent_that_never_says_hello_fails() {
    let mut f = Fixture::new(Caps {
        grace: Duration::from_secs(1),
        start_timeout: Duration::from_millis(300),
        ..Caps::default()
    });
    let silent = f.agent("silent", "sleep 300", json!({}));
    let polite = f.agent("polite", "sleep 300", json!({}));
    f.start(&silent).await;
    f.start(&polite).await;
    f.supervisor.connected(&name("polite"));
    let report = f.change().await;
    assert_eq!(
        (report.kind, report.running.state),
        (FAILED_EVENT, RunState::Failed)
    );
    assert_eq!(report.running.agent, name("silent"));
    assert_eq!(
        report.running.reason,
        "did not say hello within 0.3s; killed by signal 15"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let polite_state = f
        .supervisor
        .list()
        .into_iter()
        .find(|r| r.agent == name("polite"))
        .unwrap()
        .state;
    assert_eq!(polite_state, RunState::Running);
}

/// The runtime goes away without stopping its agents (here its async
/// runtime is dropped, as on an abort): the watchdog still ends them.
#[test]
fn a_runtime_that_dies_leaves_no_agent_running() {
    let f = Fixture::quick();
    let m = f.agent("orphan", "sleep 300 & echo $! > o.child\nwait", json!({}));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (pid, child) = rt.block_on(async {
        let pid = f.supervisor.start(&m, None).await.unwrap().pid.unwrap();
        (pid, f.pid_in("o.child").await)
    });
    rt.shutdown_background();
    let check = tokio::runtime::Runtime::new().unwrap();
    assert!(check.block_on(async { gone(pid).await && gone(child).await }));
}
