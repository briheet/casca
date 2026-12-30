//! Live shell sessions and their bounded command history, built from
//! reports. No I/O.

use std::collections::{BTreeMap, VecDeque};

use casca_proto::methods::terminal::{Command, CommandsParams, CommandsResult};

use crate::report::{Event, Identity, Report};

/// Most live sessions kept; a new one past this replaces the one heard
/// from least recently.
pub const MAX_SESSIONS: usize = 64;
/// Most finished commands kept per session; the oldest go first.
pub const MAX_COMMANDS_PER_SESSION: usize = 1000;
/// Most finished commands kept over all sessions; the oldest go first.
pub const MAX_COMMANDS: usize = 10_000;

#[derive(Debug)]
pub struct Session {
    pub who: Identity,
    pub directory: String,
    /// The command running now, if its start was reported.
    pub running: Option<Command>,
    /// Finished, oldest first.
    finished: VecDeque<Command>,
    /// When it was last heard from (Unix ms, the hook's clock).
    heard_ms: u64,
}

impl Session {
    fn new(who: Identity, directory: String, heard_ms: u64) -> Session {
        Session {
            who,
            directory,
            running: None,
            finished: VecDeque::new(),
            heard_ms,
        }
    }

    pub fn last(&self) -> Option<&Command> {
        self.running.as_ref().or(self.finished.back())
    }

    pub fn finished(&self) -> usize {
        self.finished.len()
    }
}

/// What applying a report did.
#[derive(Debug, Default, PartialEq)]
pub struct Applied {
    /// The published tree should change.
    pub changed: bool,
    /// A command finished: record it.
    pub finished: Option<(Identity, Command)>,
}

#[derive(Debug, Default)]
pub struct History {
    sessions: BTreeMap<u32, Session>,
    next_id: u64,
    total: usize,
}

impl History {
    pub fn apply(&mut self, report: Report) -> Applied {
        let Report { who, event, at_ms } = report;
        let fresh = self
            .sessions
            .get(&who.pid)
            .is_none_or(|s| s.who.shell != who.shell);
        if fresh {
            self.remove(who.pid);
            self.make_room();
            let directory = match &event {
                Event::Session { directory } | Event::Start { directory, .. } => directory.clone(),
                Event::End { .. } => String::new(),
            };
            self.sessions
                .insert(who.pid, Session::new(who.clone(), directory, at_ms));
        }
        let next_id = self.next_id + 1;
        let Some(session) = self.sessions.get_mut(&who.pid) else {
            return Applied::default();
        };
        session.heard_ms = at_ms;
        let mut changed = fresh || session.who.tty != who.tty;
        session.who.tty = who.tty;
        let finished = match event {
            Event::Session { directory } => {
                changed |= session.directory != directory;
                session.directory = directory;
                None
            }
            Event::Start { command, directory } => {
                self.next_id = next_id;
                session.directory.clone_from(&directory);
                session.running = Some(Command {
                    id: next_id,
                    command,
                    directory,
                    exit_code: None,
                    duration_ms: None,
                    output_bytes: 0,
                    started_ms: Some(at_ms),
                });
                changed = true;
                None
            }
            // An end with no start: the first prompt, or an opted-out command.
            Event::End {
                exit_code,
                duration_ms,
            } => session.running.take().map(|mut command| {
                command.exit_code = Some(exit_code);
                command.duration_ms = Some(duration_ms);
                session.finished.push_back(command.clone());
                changed = true;
                (session.who.clone(), command)
            }),
        };
        if finished.is_some() {
            self.total += 1;
            self.trim(who.pid);
        }
        Applied { changed, finished }
    }

    /// Forget a session (its shell exited). Whether it was known.
    pub fn remove(&mut self, pid: u32) -> bool {
        match self.sessions.remove(&pid) {
            Some(gone) => {
                self.total -= gone.finished.len();
                true
            }
            None => false,
        }
    }

    pub fn sessions(&self) -> impl Iterator<Item = &Session> {
        self.sessions.values()
    }

    pub fn session(&self, pid: u32) -> Option<&Session> {
        self.sessions.get(&pid)
    }

    /// All finished commands kept.
    pub fn total(&self) -> usize {
        self.total
    }

    /// Newest first (the running one, then finished), filtered, at most
    /// `limit`. `None` if no such session.
    pub fn commands(
        &self,
        pid: u32,
        params: &CommandsParams,
        limit: usize,
    ) -> Option<CommandsResult> {
        let session = self.sessions.get(&pid)?;
        let wanted = |c: &&Command| {
            (!params.failed || c.exit_code.is_some_and(|e| e != 0))
                && params
                    .since_ms
                    .is_none_or(|since| c.started_ms.is_some_and(|at| at >= since))
        };
        let mut matching = session
            .running
            .iter()
            .chain(session.finished.iter().rev())
            .filter(wanted);
        let commands: Vec<Command> = matching.by_ref().take(limit).cloned().collect();
        Some(CommandsResult {
            more: matching.next().is_some(),
            commands,
        })
    }

    /// Drop the session heard from least recently if there is no room.
    fn make_room(&mut self) {
        if self.sessions.len() < MAX_SESSIONS {
            return;
        }
        let stalest = self
            .sessions
            .values()
            .min_by_key(|s| s.heard_ms)
            .map(|s| s.who.pid);
        if let Some(pid) = stalest {
            self.remove(pid);
        }
    }

    /// Keep `pid`'s history and the total within their caps.
    fn trim(&mut self, pid: u32) {
        if let Some(session) = self.sessions.get_mut(&pid)
            && session.finished.len() > MAX_COMMANDS_PER_SESSION
            && session.finished.pop_front().is_some()
        {
            self.total -= 1;
        }
        while self.total > MAX_COMMANDS {
            let oldest = self
                .sessions
                .values_mut()
                .filter(|s| !s.finished.is_empty())
                .min_by_key(|s| s.finished.front().map_or(u64::MAX, |c| c.id));
            match oldest.and_then(|s| s.finished.pop_front()) {
                Some(_dropped) => self.total -= 1,
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(pid: u32) -> Identity {
        Identity {
            shell: "nu".into(),
            pid,
            tty: format!("/dev/ttys{pid}"),
        }
    }

    fn start(pid: u32, command: &str, at_ms: u64) -> Report {
        Report {
            who: who(pid),
            event: Event::Start {
                command: command.into(),
                directory: "/w".into(),
            },
            at_ms,
        }
    }

    fn end(pid: u32, exit_code: i32) -> Report {
        Report {
            who: who(pid),
            event: Event::End {
                exit_code,
                duration_ms: 5,
            },
            at_ms: 0,
        }
    }

    fn all() -> CommandsParams {
        CommandsParams {
            node: "shell/x".parse().expect("node id"),
            limit: None,
            failed: false,
            since_ms: None,
        }
    }

    #[test]
    fn pairs_start_and_end_and_ignores_a_lone_end() {
        let mut history = History::default();
        let first = history.apply(end(1, 0));
        assert!(
            first.changed && first.finished.is_none(),
            "a lone end only creates the session"
        );
        assert!(history.apply(start(1, "make", 10)).changed);
        let done = history.apply(end(1, 2)).finished.expect("finished");
        assert_eq!(
            (done.1.command.as_str(), done.1.exit_code),
            ("make", Some(2))
        );
        assert_eq!(history.apply(end(1, 0)), Applied::default());
        assert_eq!(history.total(), 1);
    }

    #[test]
    fn lists_newest_first_with_filters() {
        let mut history = History::default();
        for (i, exit) in [0, 1, 0, 3].into_iter().enumerate() {
            let at = u64::try_from(i).expect("small") * 100;
            history.apply(start(1, &format!("c{i}"), at));
            history.apply(end(1, exit));
        }
        history.apply(start(1, "running", 1000));
        let names = |r: CommandsResult| {
            r.commands
                .into_iter()
                .map(|c| c.command)
                .collect::<Vec<_>>()
        };
        let listed = history.commands(1, &all(), 3).expect("session");
        assert!(listed.more);
        assert_eq!(names(listed), ["running", "c3", "c2"]);
        let failed = CommandsParams {
            failed: true,
            ..all()
        };
        assert_eq!(
            names(history.commands(1, &failed, 50).expect("session")),
            ["c3", "c1"]
        );
        let since = CommandsParams {
            since_ms: Some(200),
            ..all()
        };
        assert_eq!(
            names(history.commands(1, &since, 50).expect("session")),
            ["running", "c3", "c2"]
        );
        assert!(history.commands(2, &all(), 50).is_none());
    }

    #[test]
    fn caps_per_session_and_overall() {
        let mut history = History::default();
        for _ in 0..MAX_COMMANDS_PER_SESSION + 5 {
            history.apply(start(1, "x", 0));
            history.apply(end(1, 0));
        }
        let one = history.session(1).expect("session");
        assert_eq!(one.finished(), MAX_COMMANDS_PER_SESSION);
        let oldest = history
            .commands(1, &all(), usize::MAX)
            .expect("session")
            .commands
            .last()
            .map(|c| c.id);
        assert_eq!(oldest, Some(6), "the five oldest went first");
        let sessions = u32::try_from(MAX_COMMANDS / MAX_COMMANDS_PER_SESSION).expect("small");
        for pid in 2..=sessions + 1 {
            for _ in 0..MAX_COMMANDS_PER_SESSION {
                history.apply(start(pid, "y", 0));
                history.apply(end(pid, 0));
            }
        }
        assert_eq!(history.total(), MAX_COMMANDS);
        assert_eq!(
            history.session(1).map(Session::finished),
            Some(0),
            "the oldest commands overall are session 1's"
        );
        assert!(history.remove(2));
        assert_eq!(history.total(), MAX_COMMANDS - MAX_COMMANDS_PER_SESSION);
    }

    #[test]
    fn caps_sessions_and_replaces_a_reused_pid() {
        let mut history = History::default();
        for pid in 1..=u32::try_from(MAX_SESSIONS).expect("small") + 1 {
            let mut report = start(pid, "x", u64::from(pid));
            report.at_ms = u64::from(pid);
            history.apply(report);
        }
        assert_eq!(history.sessions().count(), MAX_SESSIONS);
        assert!(history.session(1).is_none(), "the stalest session went");
        let mut other = start(2, "y", 0);
        other.who.shell = "zsh".into();
        history.apply(other);
        let replaced = history.session(2).expect("session");
        assert_eq!(replaced.who.shell, "zsh");
        assert_eq!(replaced.last().map(|c| c.command.as_str()), Some("y"));
    }
}
