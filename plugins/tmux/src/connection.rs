//! One control-mode client of one tmux server: `tmux -N [-L name] -C attach
//! -f ignore-size,no-output,no-detach-on-destroy`, so that it never starts a
//! server (`-N`; a plain attach starts one, with the person's
//! configuration), never sizes windows, is sent no pane output, and stays
//! when its session is destroyed while others exist. Commands are written one per line and answered in order;
//! each waits at most [`COMMAND_TIMEOUT`]. Notifications only signal that
//! something changed. Must not know what the commands mean.

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use casca_proto::LineBuffer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Notify, oneshot, watch};

use crate::control::{Event, Parser, Reply};
use crate::tmux::{self, Tmux, TmuxError};

/// How long a command may take before its caller gets an error.
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
/// Commands in flight at once.
pub(crate) const MAX_PENDING: usize = 64;
/// How long tmux may take to accept the attach.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);

type Waiter = oneshot::Sender<Reply>;

#[derive(Debug)]
pub(crate) struct Connection {
    /// Writes and the waiter queue change together, under this lock.
    input: tokio::sync::Mutex<ChildStdin>,
    pending: Arc<Pending>,
    /// Set once tmux has gone (exit or end of output).
    closed: watch::Receiver<bool>,
    child: Mutex<Child>,
}

/// Waiters in the order their commands were written; `None` once closed.
#[derive(Debug)]
struct Pending(Mutex<Option<VecDeque<Waiter>>>);

impl Pending {
    fn lock(&self) -> MutexGuard<'_, Option<VecDeque<Waiter>>> {
        self.0.lock().expect("tmux waiter lock poisoned")
    }
}

impl Connection {
    /// Attach to the server named `socket` (`None`: tmux's default server).
    /// `changed` is notified on every notification; the connection ends when
    /// tmux exits or closes its output, after which `closed` resolves.
    pub(crate) async fn attach(
        socket: Option<&str>,
        changed: Arc<Notify>,
    ) -> Result<Connection, TmuxError> {
        let mut command = Command::new("tmux");
        // `-u`: UTF-8 whatever the locale. Without a UTF-8 locale (the
        // runtime starts plugins with no LANG) tmux writes `_` for the tabs
        // that separate the fields of every listing.
        command.args(["-u", "-N"]);
        if let Some(socket) = socket {
            command.args(["-L", socket]);
        }
        let mut child = command
            .args([
                "-C",
                "attach-session",
                "-f",
                "ignore-size,no-output,no-detach-on-destroy",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| TmuxError::Unavailable(format!("cannot run tmux: {e}")))?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(TmuxError::Unavailable("tmux has no pipes".into()));
        };
        let pending = Arc::new(Pending(Mutex::new(Some(VecDeque::new()))));
        let (gone, closed) = watch::channel(false);
        let (attached, attach) = oneshot::channel();
        tokio::spawn(Self::read(output, pending.clone(), changed, gone, attached));
        let connection = Connection {
            input: tokio::sync::Mutex::new(input),
            pending,
            closed,
            child: Mutex::new(child),
        };
        match tokio::time::timeout(ATTACH_TIMEOUT, attach).await {
            Ok(Ok(Ok(()))) => Ok(connection),
            Ok(Ok(Err(why))) => Err(TmuxError::Unavailable(why)),
            Ok(Err(_closed)) => Err(TmuxError::Unavailable(match socket {
                Some(name) => format!("no tmux server on socket {name}"),
                None => "no tmux server on the default socket".into(),
            })),
            Err(_elapsed) => Err(TmuxError::Unavailable(
                "tmux did not accept the attach".into(),
            )),
        }
    }

    /// Run one command line; its output lines, or tmux's error.
    pub(crate) async fn run(&self, line: &str) -> Result<Vec<String>, TmuxError> {
        if line.contains('\n') {
            return Err(TmuxError::Refused("a command is one line".into()));
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut input = self.input.lock().await;
            {
                let mut pending = self.pending.lock();
                let queue = pending.as_mut().ok_or(TmuxError::Closed)?;
                if queue.len() >= MAX_PENDING {
                    return Err(TmuxError::Refused(format!(
                        "{MAX_PENDING} tmux commands are in flight"
                    )));
                }
                queue.push_back(tx);
            }
            let written = input.write_all(format!("{line}\n").as_bytes()).await;
            if written.is_err() {
                return Err(TmuxError::Closed);
            }
        }
        // A timed-out command keeps its place in the queue, so later replies
        // still meet their own commands.
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(reply)) if reply.ok => Ok(reply.lines),
            Ok(Ok(reply)) => Err(TmuxError::Refused(reply.lines.join(" "))),
            Ok(Err(_closed)) => Err(TmuxError::Closed),
            Err(_elapsed) => Err(TmuxError::Timeout),
        }
    }

    /// Until tmux has gone.
    pub(crate) async fn closed(&self) {
        // An error means the reader has ended, which it does only after setting it.
        let _ = self.closed.clone().wait_for(|gone| *gone).await;
    }

    /// The reader: replies to their waiters, notifications to `changed`.
    async fn read(
        mut output: ChildStdout,
        pending: Arc<Pending>,
        changed: Arc<Notify>,
        gone: watch::Sender<bool>,
        attached: oneshot::Sender<Result<(), String>>,
    ) {
        let mut attached = Some(attached);
        let (mut lines, mut parser) = (LineBuffer::new(), Parser::default());
        'stream: while let Ok(1..) = output.read_buf(lines.spare()).await {
            loop {
                let line = match lines.next_line() {
                    Ok(Some(line)) => String::from_utf8_lossy(line).into_owned(),
                    Ok(None) => break,
                    Err(_too_long) => break 'stream,
                };
                match parser.feed(&line) {
                    Some(Event::Reply(reply)) if reply.ours => {
                        let waiter = pending.lock().as_mut().and_then(VecDeque::pop_front);
                        if let Some(waiter) = waiter {
                            // Its caller may have timed out; the reply is dropped then.
                            let _ = waiter.send(reply);
                        }
                    }
                    // The attach's own block: tmux accepted us, or says why not.
                    Some(Event::Reply(reply)) => {
                        if let Some(attached) = attached.take() {
                            let _ = attached.send(if reply.ok {
                                Ok(())
                            } else {
                                Err(reply.lines.join(" "))
                            });
                        }
                    }
                    Some(Event::Notice { .. }) => changed.notify_one(),
                    Some(Event::Exit(_)) => break 'stream,
                    None => {}
                }
            }
        }
        // Dropping the waiters fails their commands with `Closed`.
        pending.lock().take();
        let _ = gone.send(true);
        changed.notify_one();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // `kill_on_drop` ends the client; this only makes it prompt.
        if let Ok(mut child) = self.child.lock() {
            let _ = child.start_kill();
        }
    }
}

impl Tmux for Connection {
    fn run<'a>(&'a self, line: &'a str) -> tmux::Reply<'a> {
        Box::pin(Connection::run(self, line))
    }
}
