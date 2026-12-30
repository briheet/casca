//! A real Nushell (the `nu` on PATH), interactive on its own pty (`script`),
//! with a throwaway home and config that has an existing hook and the one
//! `use .../casca.nu` line. Proves: command text, directory, exit code and
//! duration arrive; the session attaches by the shell's tty; a command
//! starting with a space is not recorded; the existing hook still runs;
//! the hooks print nothing and cost well under 5 ms with and without
//! casca; the session goes when the shell exits.
//!
//! The test answers the shell's cursor-position queries (as a terminal
//! would) so it does not wait for them to time out. `nu` is the flake's
//! (pinned in flake.nix); the test fails without it.

#[path = "support/setup.rs"]
mod support;

use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use casca_plugin::proto::methods::terminal::Command as Run;
use support::{Setup, all, placed, short_dir, wait};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};

/// Most terminal output kept per shell, for the silence check.
const MAX_SCREEN_BYTES: usize = 1024 * 1024;
/// Cursor-position queries waiting for an answer.
const MAX_QUERIES: usize = 64;
/// Hook calls timed per measurement.
const TIMED_CALLS: u32 = 200;
/// The most one hook call may cost on average (the target is far lower).
const MAX_HOOK_US: f64 = 5000.0;

fn hook_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("hooks/casca.nu")
}

fn nu_on_path() -> bool {
    std::process::Command::new("nu")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// An interactive `nu` on a fresh pty.
struct Nu {
    child: Child,
    input: ChildStdin,
    screen: Arc<Mutex<Vec<u8>>>,
    reader: tokio::task::JoinHandle<()>,
}

impl Nu {
    /// Start `nu` with `casca_home` as `CASCA_HOME`, and a config in `dir`
    /// that already has a `pre_prompt` hook appending to `dir/existing`.
    fn start(dir: &Path, casca_home: &Path) -> Nu {
        let config = dir.join("config.nu");
        let env = dir.join("env.nu");
        let existing = dir.join("existing");
        let text = format!(
            "$env.config.show_banner = false\n\
             $env.config.hooks.pre_prompt = [{{|| \"x\" | save --append '{}' }}]\n\
             use '{}'\n",
            existing.display(),
            hook_file().display()
        );
        std::fs::write(&config, text).expect("config");
        std::fs::write(&env, "").expect("env config");
        let home = dir.join("h");
        std::fs::create_dir_all(&home).expect("home");
        let nu = format!(
            "nu --no-history --config '{}' --env-config '{}'",
            config.display(),
            env.display()
        );
        let mut script = Command::new("script");
        if cfg!(target_os = "macos") {
            script.args(["-q", "/dev/null", "sh", "-c", &nu]);
        } else {
            script.args(["-qec", &nu, "/dev/null"]);
        }
        let mut child = script
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("CASCA_HOME", casca_home)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn script");
        let input = child.stdin.take().expect("stdin");
        let mut output = child.stdout.take().expect("stdout");
        let screen = Arc::new(Mutex::new(Vec::new()));
        let (answers, mut asked) = tokio::sync::mpsc::channel::<()>(MAX_QUERIES);
        let kept = screen.clone();
        let reader = tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(read) = output.read(&mut chunk).await {
                let Some(bytes) = chunk.get(..read).filter(|b| !b.is_empty()) else {
                    break;
                };
                let queries = bytes.windows(4).filter(|w| w == b"\x1b[6n").count();
                for _ in 0..queries {
                    // More queries than that unanswered: the shell is stuck anyway.
                    let _ = answers.try_send(());
                }
                let mut screen = kept.lock().expect("screen");
                if screen.len() < MAX_SCREEN_BYTES {
                    screen.extend_from_slice(bytes);
                }
            }
        });
        // Cursor-position answers go in through a second handle on stdin;
        // the pipe keeps each write whole.
        let mut answer_in = second_writer(&input);
        tokio::spawn(async move {
            while asked.recv().await.is_some() {
                if answer_in.write_all(b"\x1b[1;1R").await.is_err() {
                    break;
                }
            }
        });
        Nu {
            child,
            input,
            screen,
            reader,
        }
    }

    async fn type_line(&mut self, line: &str) {
        self.input
            .write_all(format!("{line}\r").as_bytes())
            .await
            .expect("type");
    }

    fn screen(&self) -> String {
        String::from_utf8_lossy(&self.screen.lock().expect("screen")).into_owned()
    }

    async fn exit(mut self) -> String {
        self.type_line("exit").await;
        tokio::time::timeout(support::WAIT, self.child.wait())
            .await
            .expect("nu exits")
            .expect("wait");
        let _ = tokio::time::timeout(support::WAIT, &mut self.reader).await;
        self.screen()
    }
}

/// A second writer onto the same pipe (a dup of its descriptor).
fn second_writer(input: &ChildStdin) -> ChildStdin {
    let fd = input.as_fd().try_clone_to_owned().expect("dup stdin");
    ChildStdin::from_std(std::process::ChildStdin::from(fd)).expect("async stdin")
}

/// The hooks' average cost in µs, measured inside the shell and written to
/// `file`: `[pre_execution, pre_prompt]`.
fn measure_line(file: &Path) -> String {
    format!(
        "[pre_execution pre_prompt] | each {{|h| let f = ($env.config.hooks | get $h | last); \
         (timeit {{ for i in 1..{TIMED_CALLS} {{ do $f }} }} | into int) / {TIMED_CALLS} / 1000 }} \
         | to json -r | save -f '{}'",
        file.display()
    )
}

async fn measured(file: &Path) -> Vec<f64> {
    let text = wait(|| {
        let text = std::fs::read_to_string(file).ok().filter(|t| !t.is_empty());
        async move { text }
    })
    .await
    .expect("the measurement");
    serde_json::from_str(&text).expect("measurement json")
}

fn silent(screen: &str) -> bool {
    !screen.contains("Error") && !screen.contains("error:")
}

async fn listed(setup: &Setup, pid: u32, command: &str) -> Run {
    wait(|| async {
        let commands = setup.commands(pid, all()).await.commands;
        commands
            .into_iter()
            .find(|c| c.command == command && c.exit_code.is_some())
    })
    .await
    .expect("the command finished and was listed")
}

#[tokio::test]
async fn a_real_nushell_reports_its_commands() {
    assert!(
        nu_on_path(),
        "no `nu` on PATH: run in the flake's dev shell"
    );
    let mut setup = Setup::start().await;
    let scratch = short_dir("nu");
    let work = scratch.path().join("work");
    std::fs::create_dir(&work).expect("work dir");
    let mut nu = Nu::start(scratch.path(), setup.dir.path());

    let session = wait(|| async {
        setup
            .tree()
            .await
            .into_iter()
            .find(|n| n.id.plugin.as_str() == "shell")
    })
    .await
    .expect("the session node appears when the shell starts");
    let pid: u32 = session
        .id
        .local
        .as_str()
        .strip_prefix("session-")
        .and_then(|p| p.parse().ok())
        .expect("session pid");

    let tty_file = scratch.path().join("tty");
    nu.type_line(&format!("cd '{}'", work.display())).await;
    nu.type_line(&format!("^tty | save -f '{}'", tty_file.display()))
        .await;
    nu.type_line("^false").await;
    nu.type_line(" ^echo opted-out").await;
    nu.type_line("sleep 300ms").await;
    let slept = listed(&setup, pid, "sleep 300ms").await;
    let failed = listed(&setup, pid, "^false").await;
    assert_eq!(failed.exit_code, Some(1));
    assert_eq!(
        Path::new(&failed.directory)
            .canonicalize()
            .expect("listed path"),
        work.canonicalize().expect("real path")
    );
    assert!(
        slept.duration_ms.is_some_and(|d| (300..5000).contains(&d)),
        "{slept:?}"
    );
    assert_eq!(slept.exit_code, Some(0));
    let all_commands = setup.commands(pid, all()).await.commands;
    assert!(
        !all_commands.iter().any(|c| c.command.contains("opted-out")),
        "a command starting with a space is not recorded"
    );

    let tty = std::fs::read_to_string(&tty_file)
        .expect("tty")
        .trim()
        .to_owned();
    assert!(tty.starts_with("/dev/"), "{tty}");
    setup.mount(&format!("tty:{tty}")).await;
    let node = format!("shell/session-{pid}");
    wait(|| async {
        let tree = setup.tree().await;
        (placed(&tree, &node) == Some((1, Some("term/t1".into())))).then_some(())
    })
    .await
    .expect("the session attaches under the terminal mounting its tty");

    let with_casca = scratch.path().join("with.json");
    nu.type_line(&measure_line(&with_casca)).await;
    let with_casca = measured(&with_casca).await;

    let prompts = std::fs::read_to_string(scratch.path().join("existing")).expect("existing hook");
    assert!(
        prompts.len() >= 5,
        "the existing pre_prompt hook ran at each prompt: {prompts}"
    );

    let screen = nu.exit().await;
    assert!(silent(&screen), "the hooks printed something:\n{screen}");
    let events = setup.events("shell.command").await;
    assert!(
        events
            .iter()
            .any(|e| e.summary.contains(": exit 1 in ") && e.summary.ends_with("^false")),
        "the failed command was recorded in the log: {events:?}"
    );
    wait(|| async {
        let tree = setup.tree().await;
        (!tree.iter().any(|n| n.id.to_string() == node)).then_some(())
    })
    .await
    .expect("the session goes when the shell exits");

    // Without casca: no spool, so the hooks check one path and return.
    let quiet = short_dir("nq");
    let no_casca = quiet.path().join("c");
    let mut nu = Nu::start(quiet.path(), &no_casca);
    nu.type_line("^false").await;
    let without = quiet.path().join("without.json");
    nu.type_line(&measure_line(&without)).await;
    let without_casca = measured(&without).await;
    let screen = nu.exit().await;
    assert!(
        silent(&screen),
        "the hooks printed something without casca:\n{screen}"
    );
    assert!(!no_casca.exists(), "nothing is written without casca");
    setup.stop_plugin().await.expect("plugin stops");

    eprintln!(
        "hook cost in µs [pre_execution, pre_prompt]: with casca {with_casca:?}, without {without_casca:?}"
    );
    for cost in with_casca.iter().chain(&without_casca) {
        assert!(*cost < MAX_HOOK_US, "a hook took {cost} µs");
    }
}
