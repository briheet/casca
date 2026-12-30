//! The shell plugin as casca sees it: one node per live shell session,
//! attached by its tty, serving `terminal.commands`. Knows no terminal app.

use std::sync::{Mutex, MutexGuard};

use casca_plugin::proto::MAX_LABEL_BYTES;
use casca_plugin::proto::methods::terminal::{self, CommandsParams, CommandsResult};
use casca_plugin::{Answer, Interface, Name, Node, Plugin, Refusal, Terminal};

use crate::history::{History, Session};

/// The plugin id: the `hello` name and the prefix of every node id.
pub const PLUGIN_ID: &str = "shell";
/// The attach key prefix shared with terminal plugins: `tty:<path>`.
pub const TTY_KEY: &str = "tty:";
/// Longest command shown in a label.
const LABEL_COMMAND_BYTES: usize = 80;

#[derive(Debug, Default)]
pub struct Shell {
    history: Mutex<History>,
}

impl Shell {
    /// The history, also after a panic elsewhere left the lock poisoned:
    /// it holds only data, which stays consistent per call.
    pub fn history(&self) -> MutexGuard<'_, History> {
        self.history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The local node id of the session of shell `pid`. Associated, not a
    /// method: the id scheme is the plugin's, used where no `Shell` is at hand.
    pub fn local_id(pid: u32) -> Name {
        Name::new(format!("session-{pid}")).expect("digits make a valid name")
    }

    /// The inverse of `local_id`.
    fn pid_of(local: &Name) -> Option<u32> {
        local.as_str().strip_prefix("session-")?.parse().ok()
    }
}

impl Session {
    /// `nu in /dir: cargo test (exit 1)`, within `MAX_LABEL_BYTES`.
    pub fn label(&self) -> String {
        let mut label = format!("{} in {}", self.who.shell, self.directory);
        if let Some(last) = self.last() {
            let first_line = last.command.lines().next().unwrap_or_default();
            let status = match last.exit_code {
                None => "running".to_string(),
                Some(0) => "ok".to_string(),
                Some(code) => format!("exit {code}"),
            };
            label = format!(
                "{label}: {} ({status})",
                cut(first_line, LABEL_COMMAND_BYTES)
            );
        }
        cut(&label, MAX_LABEL_BYTES).to_owned()
    }

    pub fn node(&self) -> Node {
        let unsupported = ["open", "send_text", "send_keys", "output", "search"];
        let node = Node::new(Shell::local_id(self.who.pid), "shell".into(), self.label())
            .with(Interface::of::<terminal::V1>().without(&unsupported));
        if self.who.tty.is_empty() {
            node
        } else {
            node.attach(format!("{TTY_KEY}{}", self.who.tty))
        }
    }
}

impl Plugin for Shell {
    fn tree(&self) -> Vec<Node> {
        self.history().sessions().map(Session::node).collect()
    }

    fn terminal(&self) -> Option<&dyn Terminal> {
        Some(self)
    }
}

impl Terminal for Shell {
    fn commands<'a>(
        &'a self,
        node: &'a Name,
        params: &'a CommandsParams,
        limit: usize,
    ) -> Answer<'a, CommandsResult> {
        let found = Shell::pid_of(node).and_then(|pid| self.history().commands(pid, params, limit));
        Box::pin(async move {
            found.ok_or_else(|| {
                Refusal::no_node(casca_plugin::proto::NodeId::new(
                    PLUGIN_ID.into(),
                    node.clone(),
                ))
            })
        })
    }
}

/// `text` cut to at most `max` bytes at a character boundary.
pub fn cut(text: &str, max: usize) -> &str {
    let end = (0..=max.min(text.len()))
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    text.get(..end).unwrap_or_default()
}
