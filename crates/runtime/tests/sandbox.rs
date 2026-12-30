//! The nono sandbox at the runtime's launch seam, for real: the flake's
//! nono, an in-process core and runtime, and a probe that is this test
//! binary started again confined (see `sandbox_probe`). "Cannot read" is
//! checked against files the tests create, or by a read of a real path
//! failing; no real file's content is ever shown.

#[path = "support/home.rs"]
mod home;

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use casca_client::{Client, Incoming};
use casca_proto::manifest::{AGENT_ENV, SOCKET_ENV};
use casca_proto::methods::agent::{self, SELF_NODE};
use casca_proto::methods::node::{Publish, PublishParams};
use casca_proto::methods::runtime::{FAILED_EVENT, RunState, STARTED_EVENT};
use casca_proto::{ClientKind, Interface, Name, Node, RpcError};
use casca_runtime::{DENIED_EVENT, POLICY_FILE, SANDBOX_DIR, STATE_DIR};
use home::{Home, events, payload, problems, start, stop, timed, user_home, wait_for};
use serde_json::{Value, json};

/// The checks a probe runs, from `probe-in.json` in its working directory.
const PROBE_IN: &str = "probe-in.json";
/// What each check gave, written to `probe-out.json` beside it.
const PROBE_OUT: &str = "probe-out.json";

/// This test binary, run confined by the runtime: runs the checks in
/// `probe-in.json` (a map of name to check), writes `probe-out.json`, then
/// says `hello` with the name in `CASCA_AGENT` and waits. A check is
/// `{"read": path}`, `{"list": path}`, `{"write": path}`,
/// `{"connect": socket}`, `{"serve": socket}` (listen, then connect to
/// it), `{"run": [program, args...]}` (its exit and
/// output) or `{"env": name}`. Started by the test harness (no
/// `CASCA_AGENT`), it does nothing.
#[tokio::test]
async fn sandbox_probe() {
    let (Some(socket), Ok(name)) = (std::env::var_os(SOCKET_ENV), std::env::var(AGENT_ENV)) else {
        return;
    };
    let checks: BTreeMap<String, Value> = std::fs::read(PROBE_IN)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let mut out = BTreeMap::new();
    for (check, spec) in checks {
        out.insert(check, probe(&spec));
    }
    std::fs::write(PROBE_OUT, serde_json::to_vec(&out).unwrap()).unwrap();
    let (client, mut inbox) = Client::connect(socket).await.unwrap();
    client
        .hello(Name::new(name).unwrap(), ClientKind::Agent, vec![])
        .await
        .unwrap();
    let node = Node::new(SELF_NODE.into(), "agent".into(), "sandbox probe")
        .with(Interface::of::<agent::V1>());
    client
        .call::<Publish>(&PublishParams { roots: vec![node] })
        .await
        .unwrap();
    while let Some(incoming) = inbox.recv().await {
        if let Incoming::Request { id, method, .. } = incoming {
            let _ = client
                .respond(id, Err(RpcError::method_not_found(&method)))
                .await;
        }
    }
}

/// `ok`, `ok: <output>`, or `denied: <error>`.
fn probe(spec: &Value) -> String {
    let path = |key: &str| spec[key].as_str().map(PathBuf::from);
    let result: Result<String, String> = if let Some(p) = path("read") {
        std::fs::read(&p)
            .map(|_| String::new())
            .map_err(|e| e.to_string())
    } else if let Some(p) = path("list") {
        std::fs::read_dir(&p)
            .map(|_| String::new())
            .map_err(|e| e.to_string())
    } else if let Some(p) = path("write") {
        std::fs::write(&p, b"probe")
            .and_then(|()| std::fs::read(&p))
            .map(|_| String::new())
            .map_err(|e| e.to_string())
    } else if let Some(p) = path("connect") {
        UnixStream::connect(&p)
            .and_then(|mut s| {
                let mut reply = String::new();
                s.read_to_string(&mut reply).map(|_| reply)
            })
            .map_err(|e| e.to_string())
    } else if let Some(p) = path("serve") {
        UnixListener::bind(&p)
            .and_then(|listener| {
                std::thread::spawn(move || {
                    if let Ok((mut stream, _)) = listener.accept() {
                        let _ = stream.write_all(b"hi");
                    }
                });
                let mut reply = String::new();
                UnixStream::connect(&p)?
                    .read_to_string(&mut reply)
                    .map(|_| reply)
            })
            .map_err(|e| e.to_string())
    } else if let Some(name) = spec["env"].as_str() {
        std::env::var(name).map_err(|e| e.to_string())
    } else if let Some(argv) = spec["run"].as_array() {
        let argv: Vec<&str> = argv.iter().filter_map(Value::as_str).collect();
        match argv.split_first() {
            Some((program, args)) => {
                match std::process::Command::new(program).args(args).output() {
                    Ok(o) if o.status.success() => {
                        Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned())
                    }
                    Ok(o) => Err(format!(
                        "{}: {}",
                        o.status,
                        String::from_utf8_lossy(&o.stderr).trim()
                    )),
                    Err(e) => Err(e.to_string()),
                }
            }
            None => Err("empty run".into()),
        }
    } else {
        Err("unknown check".into())
    };
    match result {
        Ok(text) if text.is_empty() => "ok".into(),
        Ok(text) => format!("ok: {text}"),
        Err(e) => format!("denied: {e}"),
    }
}

/// A participant manifest that runs the probe.
fn probe_manifest(name: &str, permissions: Value) -> Value {
    let me = std::env::current_exe().expect("test setup");
    json!({"name": name, "kind": "agent", "role": "sandbox probe",
           "run": {"command": me, "args": ["--exact", "sandbox_probe", "--nocapture"]},
           "permissions": permissions})
}

/// Write the probe's checks into its state directory before it starts.
fn give_checks(home: &Home, name: &str, checks: &Value) -> PathBuf {
    let state = home.path().join(STATE_DIR).join(name);
    std::fs::create_dir_all(&state).expect("test setup");
    std::fs::write(state.join(PROBE_IN), checks.to_string()).expect("test setup");
    state
}

#[expect(
    clippy::panic,
    reason = "a helper that does not get what the test needs fails it"
)]
async fn results(home: &Home, person: &Client, name: &str) -> BTreeMap<String, String> {
    wait_for(home, person, name, RunState::Running).await;
    let out = home.path().join(STATE_DIR).join(name).join(PROBE_OUT);
    let bytes = std::fs::read(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    serde_json::from_slice(&bytes).expect("probe output")
}

/// A Unix socket that answers `hi` to each connection, until dropped.
struct Listener(PathBuf);

impl Listener {
    fn new(path: &Path) -> Listener {
        let listener = UnixListener::bind(path).expect("test setup");
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.write_all(b"hi");
            }
        });
        Listener(path.to_owned())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn s(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Refused by the sandbox (EPERM), not failed for another reason.
#[track_caller]
fn assert_denied(results: &BTreeMap<String, String>, check: &str) {
    let got = results.get(check).map(String::as_str).unwrap_or("missing");
    assert!(
        got.starts_with("denied") && got.contains("Operation not permitted"),
        "{check}: {got}\nall: {results:#?}"
    );
}

#[track_caller]
fn assert_ok(results: &BTreeMap<String, String>, check: &str) -> String {
    let got = results
        .get(check)
        .cloned()
        .unwrap_or_else(|| "missing".into());
    assert!(got.starts_with("ok"), "{check}: {got}\nall: {results:#?}");
    got
}

#[tokio::test(flavor = "multi_thread")]
async fn a_participant_without_permissions_gets_its_directory_and_the_socket_only() {
    timed(async {
        let name = "agent.bare";
        let mut home = Home::start(&[probe_manifest(name, json!({}))]).await;
        // Things it must not reach: another participant's file, the
        // database, the manifests, the user's home, a file and a socket
        // outside the casca home, and a host.
        let other = home.path().join(STATE_DIR).join("agent.other");
        std::fs::create_dir_all(&other).expect("test setup");
        std::fs::write(other.join("secret"), "x").expect("test setup");
        let _other_socket = Listener::new(&other.join("o.sock"));
        let outside = tempfile::tempdir_in(home.path().parent().expect("test setup")).expect("test setup");
        std::fs::write(outside.path().join("f"), "x").expect("test setup");
        let _outside_socket = Listener::new(&outside.path().join("o.sock"));
        let state = home.path().join(STATE_DIR).join(name);
        let checks = json!({
            "other_participant": {"read": other.join("secret")},
            "database": {"read": home.path().join("casca.db")},
            "manifests": {"list": home.path().join("manifests")},
            "runtime_logs": {"list": home.path().join("runtime/logs")},
            "user_home": {"list": user_home()},
            "outside_file": {"read": outside.path().join("f")},
            "outside_write": {"write": outside.path().join("w")},
            "other_socket": {"connect": other.join("o.sock")},
            "outside_socket": {"connect": outside.path().join("o.sock")},
            "network": {"run": ["/usr/bin/curl", "-sS", "-o", "/dev/null", "--max-time", "5", "https://example.com/"]},
            "own_dir": {"write": state.join("w")},
            "temp": {"env": "TMPDIR"},
            "temp_write": {"run": ["/bin/sh", "-c", "echo x > \"$TMPDIR/t\" && cat \"$TMPDIR/t\""]},
            "child_database": {"run": ["/bin/cat", s(&home.path().join("casca.db"))]},
            "grandchild_other": {"run": ["/bin/sh", "-c", format!("/bin/sh -c 'cat {}'", s(&other.join("secret")))]},
            "home_env": {"env": "HOME"},
            "casca_home_env": {"env": "CASCA_HOME"},
            "own_socket": {"serve": state.join("t.sock")},
            "own_manifest": {"read": state.join("manifest.json")},
        });
        give_checks(&home, name, &checks);
        home.runtime(false).await;
        let person = home.person().await;
        start(&person, name).await;
        let r = results(&home, &person, name).await;
        for check in [
            "other_participant",
            "database",
            "manifests",
            "runtime_logs",
            "user_home",
            "outside_file",
            "outside_write",
            "other_socket",
            "outside_socket",
            "child_database",
            "grandchild_other",
        ] {
            assert_denied(&r, check);
        }
        // No connection (a name lookup may still succeed from the system's
        // cache: nono lets the resolver's socket through).
        assert!(
            r["network"].contains("Couldn't connect to server")
                || r["network"].contains("Could not resolve host"),
            "{}",
            r["network"]
        );
        assert_eq!(r["home_env"], format!("ok: {}", s(&user_home())));
        assert_eq!(r["casca_home_env"], format!("ok: {}", s(home.path())));
        assert_eq!(assert_ok(&r, "own_socket"), "ok: hi");
        assert_ok(&r, "own_manifest");
        assert_ok(&r, "own_dir");
        // The casca socket worked: it reached `running` by saying hello.
        let temp = std::fs::canonicalize(state.join("tmp")).expect("test setup");
        assert_eq!(assert_ok(&r, "temp"), format!("ok: {}", s(&temp)));
        assert_eq!(assert_ok(&r, "temp_write"), "ok: x");
        stop(&person, name).await;
        home.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn granted_paths_sockets_and_hosts_work_and_nothing_more_and_refusals_are_events() {
    timed(async {
        let name = "agent.granted";
        let outside = tempfile::tempdir_in(std::env::var_os("CASCA_TEST_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)).expect("test setup");
        let o = outside.path();
        std::fs::create_dir(o.join("ro")).expect("test setup");
        std::fs::create_dir(o.join("rw")).expect("test setup");
        std::fs::write(o.join("ro/f"), "x").expect("test setup");
        std::fs::write(o.join("sibling"), "x").expect("test setup");
        let _granted = Listener::new(&o.join("g.sock"));
        let _other = Listener::new(&o.join("o.sock"));
        let permissions = json!({
            "read": [o.join("ro")],
            "write": [o.join("rw")],
            "sockets": [o.join("g.sock")],
            "network": ["example.com"],
        });
        let mut home = Home::start(&[probe_manifest(name, permissions)]).await;
        let curl = |url: &str| json!({"run": ["/usr/bin/curl", "-sS", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "15", url]});
        let checks = json!({
            "read_granted": {"read": o.join("ro/f")},
            "write_into_read_only": {"write": o.join("ro/w")},
            "write_granted": {"write": o.join("rw/w")},
            "read_sibling": {"read": o.join("sibling")},
            "socket_granted": {"connect": o.join("g.sock")},
            "socket_other": {"connect": o.join("o.sock")},
            "host_granted": curl("https://example.com/"),
            "host_other": curl("https://www.wikipedia.org/"),
            "database": {"read": home.path().join("casca.db")},
        });
        give_checks(&home, name, &checks);
        home.runtime(false).await;
        let person = home.person().await;
        start(&person, name).await;
        let r = results(&home, &person, name).await;
        assert_ok(&r, "read_granted");
        assert_ok(&r, "write_granted");
        assert_eq!(assert_ok(&r, "socket_granted"), "ok: hi");
        assert_eq!(assert_ok(&r, "host_granted"), "ok: 200");
        for check in ["write_into_read_only", "read_sibling", "socket_other", "database"] {
            assert_denied(&r, check);
        }
        assert!(r["host_other"].contains("403"), "{}", r["host_other"]);

        // The policy file: private, and exactly the manifest's grants plus
        // what every participant gets.
        let file = home.path().join(SANDBOX_DIR).join(name).join(POLICY_FILE);
        let mode = std::fs::metadata(&file).expect("policy file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let policy: Value = serde_json::from_slice(&std::fs::read(&file).expect("policy file")).expect("policy json");
        let fs = &policy["filesystem"];
        let canon = |p: PathBuf| s(&std::fs::canonicalize(p).expect("test setup"));
        let state = canon(home.path().join(STATE_DIR).join(name));
        let me = canon(std::env::current_exe().expect("test setup"));
        assert_eq!(fs["allow"], json!([canon(o.join("rw")), state]));
        assert_eq!(fs["read_file"], json!([me]));
        assert_eq!(fs["allow_file"], json!(["/dev/null"]));
        assert_eq!(fs["unix_socket"], json!([canon(o.join("g.sock")), canon(home.socket())]));
        assert!(fs["read"].as_array().expect("read").contains(&json!(canon(o.join("ro")))));
        let deny = fs["deny"].as_array().expect("deny");
        assert!(deny.contains(&json!(canon(home.path().to_owned()))) && deny.contains(&json!(canon(user_home()))), "{deny:?}");
        assert_eq!(policy["network"], json!({"allow_domain": ["example.com"]}));
        assert_eq!(policy["groups"]["exclude"], json!(["system_read_macos", "system_write_macos", "user_tools"]));

        // After the run, what nono reported refused is in the event log.
        stop(&person, name).await;
        let mut denied = Vec::new();
        for event in events(&person, DENIED_EVENT).await {
            denied.push((event.summary.clone(), payload(&person, &event).await["denied"].clone()));
        }
        // The proxy's refusals are always in nono's record. Its file
        // refusals are not reliably (here the probe's own read of the
        // database was missed in some runs), so they are not asserted.
        let target = |t: &str| denied.iter().any(|(_, d)| d["target"] == t);
        assert!(target("www.wikipedia.org:443"), "{denied:#?}");
        assert!(
            denied.iter().all(|(summary, _)| summary.starts_with("agent.granted was refused ") && summary.contains("its manifest does not grant it")),
            "{denied:#?}"
        );
        let started = events(&person, STARTED_EVENT).await;
        let launched = payload(&person, started.last().expect("started")).await;
        assert_eq!(launched["launcher"], "nono");
        assert_eq!(launched["policy"], s(&file));
        home.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unconfined_needs_both_the_manifest_mark_and_the_runtimes_flag() {
    timed(async {
        let marked = json!({"unconfined": {"reason": "drives an app through Apple Events"}});
        for allow in [false, true] {
            let mut home = Home::start(&[
                probe_manifest("agent.marked", marked.clone()),
                probe_manifest("agent.plain", json!({})),
            ])
            .await;
            give_checks(
                &home,
                "agent.marked",
                &json!({"database": {"read": home.path().join("casca.db")}}),
            );
            give_checks(
                &home,
                "agent.plain",
                &json!({"database": {"read": home.path().join("casca.db")}}),
            );
            home.runtime(allow).await;
            let person = home.person().await;
            let marked_run = start(&person, "agent.marked").await;
            if allow {
                let r = results(&home, &person, "agent.marked").await;
                assert_ok(&r, "database");
            } else {
                assert_eq!(marked_run.state, RunState::Failed);
                assert!(
                    marked_run.reason.contains("--allow-unconfined"),
                    "{}",
                    marked_run.reason
                );
                let failed = events(&person, FAILED_EVENT).await;
                assert!(
                    failed
                        .iter()
                        .any(|e| e.summary.contains("--allow-unconfined")),
                    "{failed:?}"
                );
            }
            // Without the mark the flag changes nothing.
            start(&person, "agent.plain").await;
            assert_denied(&results(&home, &person, "agent.plain").await, "database");
            let mut launchers = BTreeMap::new();
            for event in events(&person, STARTED_EVENT).await {
                let p = payload(&person, &event).await;
                launchers.insert(
                    p["agent"].as_str().unwrap_or_default().to_owned(),
                    p["launcher"].clone(),
                );
            }
            let mut expected = BTreeMap::from([("agent.plain".to_owned(), json!("nono"))]);
            if allow {
                expected.insert("agent.marked".to_owned(), json!("direct"));
            }
            assert_eq!(launchers, expected);
            home.stop().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn grants_into_the_casca_home_beyond_its_own_directories_are_refused() {
    timed(async {
        let mut manifests = Vec::new();
        for (name, grant) in [
            ("agent.db", "<home>/casca.db"),
            ("agent.m", "<home>/manifests"),
            ("agent.o", "<home>/state/agent.db"),
        ] {
            manifests.push(probe_manifest(name, json!({"read": [grant]})));
        }
        manifests.push(probe_manifest(
            "agent.own",
            json!({"write": ["<home>/agent.own/spool"]}),
        ));
        let mut home = Home::start(&manifests).await;
        // So that each grant exists and is checked, not skipped as absent.
        std::fs::create_dir_all(home.path().join(STATE_DIR).join("agent.db")).expect("test setup");
        home.runtime(false).await;
        let person = home.person().await;
        for name in ["agent.db", "agent.m", "agent.o"] {
            let run = start(&person, name).await;
            assert_eq!(run.state, RunState::Failed, "{name}");
            assert!(
                run.reason.contains("is never granted"),
                "{name}: {}",
                run.reason
            );
        }
        give_checks(
            &home,
            "agent.own",
            &json!({"spool": {"write": home.path().join("agent.own/spool/f")}}),
        );
        start(&person, "agent.own").await;
        assert_ok(&results(&home, &person, "agent.own").await, "spool");
        assert!(problems(&person).await.contains("agent.failed"));
        home.stop().await;
    })
    .await;
}
