//! Event-log write throughput, end to end: N clients on the real socket each
//! emit events one after another (waiting for each id) against a daemon with
//! a file-backed database. Prints events per second for 1, 8 and 64 emitters,
//! and, as the floor under those numbers, the rate of one client's calls that
//! the core answers without touching storage (an unknown `event.` method).
//! A plain `main`, not criterion: one run is thousands of round trips and
//! the number wanted is a rate.
//!
//! As deployed, the daemon runs in its own process: this binary starts
//! itself again with `--daemon <home>` for each round, and the clients run
//! here. The child stops when its stdin closes. (Before 2026-12-30 the
//! daemon and the clients shared one runtime; docs/benchmarks.md has both.)

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use casca_client::Client;
use casca_core::{Daemon, LogBridge, SOCKET_FILE};
use casca_proto::methods::event::{Emit, EmitParams};
use tokio::task::JoinSet;

const EVENTS: usize = 12_800;
const ROUNDS: usize = 3;

async fn round(emitters: usize, storage: bool) -> f64 {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path().join("home");
    let mut daemon = Command::new(std::env::current_exe().expect("own path"))
        .arg("--daemon")
        .arg(&home)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start the daemon process");
    let socket = home.join(SOCKET_FILE);
    // Polled: the daemon is another process, with nothing else to wait on.
    let connected = loop {
        if let Ok(client) = Client::connect(&socket).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    };
    let mut clients = vec![connected];
    for _ in 1..emitters {
        clients.push(Client::connect(&socket).await.expect("connect"));
    }
    let started = Instant::now();
    let mut tasks = JoinSet::new();
    for (client, _inbox) in clients {
        tasks.spawn(async move {
            let params = EmitParams {
                kind: "bench.tick".into(),
                summary: "one event".into(),
                payload: None,
                trace_id: None,
                parent_id: None,
            };
            for _ in 0..EVENTS / emitters {
                if storage {
                    client.call::<Emit>(&params).await.expect("emit");
                } else {
                    // Answered with "method not found" by the event service.
                    let unknown = client.request("event.none", serde_json::Value::Null);
                    assert!(unknown.await.is_err());
                }
            }
        });
    }
    while tasks.join_next().await.is_some() {}
    let rate = EVENTS as f64 / started.elapsed().as_secs_f64();
    drop(daemon.stdin.take());
    assert!(daemon.wait().expect("daemon process").success());
    rate
}

/// The daemon process: serve `home` until stdin closes.
fn serve(home: &Path) {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        let _ = stop.send(());
    });
    let shutdown = async { drop(stopped.await) };
    runtime
        .block_on(Daemon::run(home, shutdown, &LogBridge::default()))
        .expect("daemon");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let [_, flag, home] = args.as_slice()
        && flag == "--daemon"
    {
        return serve(Path::new(home));
    }
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(clients());
}

#[expect(
    clippy::print_stdout,
    reason = "a benchmark reports its result on stdout"
)]
async fn clients() {
    for (name, emitters, storage) in [
        ("emit", 1, true),
        ("emit", 8, true),
        ("emit", 64, true),
        ("no_storage", 1, false),
    ] {
        let mut rates = Vec::new();
        for _ in 0..ROUNDS {
            rates.push(round(emitters, storage).await);
        }
        rates.sort_by(f64::total_cmp);
        let median = rates.swap_remove(ROUNDS / 2);
        println!("event_log/{name} emitters={emitters:<2} median {median:>8.0} calls/s");
    }
}
