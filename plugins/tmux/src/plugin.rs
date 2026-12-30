//! The plugin as casca sees it: the tree of the current snapshot, `gui@1`
//! on windows and panes (focus selects, close kills) and `terminal@1` on
//! panes (open, send_text as a paste, send_keys, output and search over
//! the captured screen and history). `commands` is not this plugin's: the
//! shell plugin mounted under a pane provides command blocks. Must not
//! know how tmux is reached.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use casca_plugin::{Answer, Gui, Plugin, Terminal};
use casca_proto::methods::terminal::{
    Match, OpenParams, OutputParams, OutputResult, Place, SearchResult,
};
use casca_proto::{Name, Node, RpcError};

use crate::control::Quoted;
use crate::keys::Key;
use crate::server::Server;
use crate::tmux::{Tmux, TmuxError};
use crate::tree::Target;

/// History lines read by `output` and `search`, above the visible screen.
pub(crate) const MAX_HISTORY_LINES: usize = 2000;
/// Largest `send_text`.
pub(crate) const MAX_TEXT_BYTES: usize = 16 * 1024;
/// Most keys in one `send_keys`.
pub(crate) const MAX_KEYS: usize = 64;

#[derive(Debug)]
pub(crate) struct TmuxPlugin {
    server: Arc<Server>,
    pastes: AtomicU64,
}

impl TmuxPlugin {
    pub(crate) fn new(server: Arc<Server>) -> TmuxPlugin {
        TmuxPlugin {
            server,
            pastes: AtomicU64::new(0),
        }
    }

    /// The target of `node`, if the snapshot has it.
    fn target(&self, node: &Name) -> Result<Target, RpcError> {
        let snapshot = self.server.snapshot();
        let found = match Target::parse(node) {
            Some(t @ Target::Pane(n)) => snapshot.pane(n).map(|_| t),
            Some(t @ Target::Window(n)) => snapshot.window(n).map(|_| t),
            Some(t @ Target::Session(n)) => {
                snapshot.sessions.iter().any(|s| s.id == n).then_some(t)
            }
            None => None,
        };
        found.ok_or_else(|| RpcError::no_node(node))
    }

    fn pane(&self, node: &Name) -> Result<String, RpcError> {
        match self.target(node)? {
            t @ Target::Pane(_) => Ok(t.tmux()),
            _ => Err(RpcError::invalid_params(format!("{node} is not a pane"))),
        }
    }

    async fn run(&self, line: &str) -> Result<Vec<String>, RpcError> {
        self.server.run(line).await.map_err(RpcError::from)
    }

    /// Run `lines`, then read the server again so the tree shows the result.
    async fn act(&self, lines: &[String]) -> Result<(), RpcError> {
        let mut result = Ok(());
        for line in lines {
            result = self.run(line).await.map(drop);
            if result.is_err() {
                break;
            }
        }
        self.server.refresh().await;
        result
    }

    /// The pane's history and screen, one string per line, oldest first.
    async fn capture(&self, node: &Name) -> Result<Vec<String>, RpcError> {
        let pane = self.pane(node)?;
        self.run(&format!(
            "capture-pane -p -J -t {pane} -S -{MAX_HISTORY_LINES}"
        ))
        .await
    }
}

impl Plugin for TmuxPlugin {
    fn tree(&self) -> Vec<Node> {
        let server = self.server.socket.as_deref().unwrap_or("default");
        self.server.snapshot().tree(server)
    }

    fn gui(&self) -> Option<&dyn Gui> {
        Some(self)
    }

    fn terminal(&self) -> Option<&dyn Terminal> {
        Some(self)
    }
}

impl Gui for TmuxPlugin {
    fn focus<'a>(&'a self, node: &'a Name) -> Answer<'a, ()> {
        Box::pin(async move {
            let lines = match self.target(node)? {
                Target::Pane(n) => vec![
                    format!("select-window -t %{n}"),
                    format!("select-pane -t %{n}"),
                ],
                Target::Window(n) => vec![format!("select-window -t @{n}")],
                Target::Session(_) => return Err(RpcError::method_not_found("gui.focus")),
            };
            self.act(&lines).await
        })
    }

    fn close<'a>(&'a self, node: &'a Name) -> Answer<'a, ()> {
        Box::pin(async move {
            let line = match self.target(node)? {
                Target::Pane(n) => format!("kill-pane -t %{n}"),
                Target::Window(n) => format!("kill-window -t @{n}"),
                Target::Session(_) => return Err(RpcError::method_not_found("gui.close")),
            };
            self.act(&[line]).await
        })
    }
}

impl Terminal for TmuxPlugin {
    fn open<'a>(&'a self, node: &'a Name, params: &'a OpenParams) -> Answer<'a, Name> {
        Box::pin(async move {
            let pane = self.pane(node)?;
            let mut line = match params.place {
                Place::Split => format!("split-window -t {pane}"),
                Place::Window | Place::Tab => format!("new-window -a -t {pane}"),
            };
            line.push_str(r##" -P -F "#{pane_id}""##);
            if let Some(dir) = &params.directory {
                line.push_str(&format!(" -c {}", Quoted(dir)));
            }
            if let Some(command) = &params.command {
                line.push_str(&format!(" {}", Quoted(command)));
            }
            let reply = self.run(&line).await?;
            let new = reply
                .first()
                .and_then(|id| id.strip_prefix('%')?.parse().ok())
                .map(Target::Pane)
                .ok_or_else(|| {
                    RpcError::from(TmuxError::Refused(format!("unexpected reply {reply:?}")))
                })?;
            // The caller may name the new pane as soon as this answers.
            self.server.refresh().await;
            self.server.publish().await;
            Ok(new.local())
        })
    }

    fn send_text<'a>(&'a self, node: &'a Name, text: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let pane = self.pane(node)?;
            if text.len() > MAX_TEXT_BYTES {
                return Err(RpcError::invalid_params(format!(
                    "text over {MAX_TEXT_BYTES} bytes"
                )));
            }
            // A buffer of our own, deleted by the paste (`-d`); `-p` pastes
            // bracketed when the program asked for it.
            let n = self.pastes.fetch_add(1, Ordering::Relaxed);
            let buffer = format!("casca-paste-{}-{n}", std::process::id());
            self.run(&format!("set-buffer -b {buffer} -- {}", Quoted(text)))
                .await?;
            let pasted = self
                .run(&format!("paste-buffer -p -d -b {buffer} -t {pane}"))
                .await;
            if pasted.is_err() {
                // Best effort: do not leave our buffer in the person's list.
                let _ = self.run(&format!("delete-buffer -b {buffer}")).await;
            }
            pasted.map(drop)
        })
    }

    fn send_keys<'a>(&'a self, node: &'a Name, keys: &'a [Name]) -> Answer<'a, ()> {
        Box::pin(async move {
            let pane = self.pane(node)?;
            if keys.is_empty() || keys.len() > MAX_KEYS {
                return Err(RpcError::invalid_params(format!("1-{MAX_KEYS} keys")));
            }
            let keys = keys
                .iter()
                .map(|k| Key::parse(k.as_str()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(RpcError::invalid_params)?;
            let keys: Vec<&str> = keys.iter().map(Key::as_str).collect();
            self.run(&format!("send-keys -t {pane} {}", keys.join(" ")))
                .await
                .map(drop)
        })
    }

    /// The text is the pane's last [`MAX_HISTORY_LINES`] lines of history
    /// and its screen; `start` is a byte offset into it (`total_bytes`
    /// minus `max_bytes` reads the end).
    fn output<'a>(&'a self, node: &'a Name, params: &'a OutputParams) -> Answer<'a, OutputResult> {
        Box::pin(async move {
            if params.command.is_some() {
                return Err(RpcError::invalid_params(
                    "tmux has no command blocks; omit `command` (the shell plugin under the pane has them)",
                ));
            }
            let text = self.capture(node).await?.join("\n");
            let max = params
                .max_bytes
                .unwrap_or(casca_proto::methods::terminal::OUTPUT_DEFAULT_BYTES)
                .min(casca_proto::methods::terminal::OUTPUT_MAX_BYTES);
            let total = text.len();
            let start = usize::try_from(params.start)
                .unwrap_or(usize::MAX)
                .min(total);
            let start = (start..=total)
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(total);
            let end = (start.saturating_add(max)).min(total);
            let end = (start..=end)
                .rev()
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(start);
            Ok(OutputResult {
                text: text.get(start..end).unwrap_or_default().to_owned(),
                total_bytes: total as u64,
                truncated: end < total,
            })
        })
    }

    /// Lines containing `text`, oldest first, numbered from the first line
    /// `output` reads.
    fn search<'a>(
        &'a self,
        node: &'a Name,
        text: &'a str,
        limit: usize,
    ) -> Answer<'a, SearchResult> {
        Box::pin(async move {
            if text.is_empty() {
                return Err(RpcError::invalid_params("search text is empty"));
            }
            let lines = self.capture(node).await?;
            let mut found = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.contains(text))
                .map(|(n, l)| Match {
                    command: None,
                    line: n as u64,
                    text: l.clone(),
                });
            let matches: Vec<Match> = found.by_ref().take(limit).collect();
            Ok(SearchResult {
                more: found.next().is_some(),
                matches,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::Reply;
    use casca_proto::codes;
    use std::sync::Mutex;

    /// Answers the four snapshot queries with one session, window and pane
    /// (`$0`, `@1`, `%2`), captures with `capture` lines, and everything else
    /// with nothing; records every line.
    #[derive(Debug, Default)]
    struct Fake {
        lines: Mutex<Vec<String>>,
        capture: Vec<String>,
    }

    impl Tmux for Fake {
        fn run<'a>(&'a self, line: &'a str) -> Reply<'a> {
            self.lines.lock().unwrap().push(line.to_owned());
            let reply: Vec<String> = match line.split(' ').next() {
                Some("list-sessions") => vec!["$0\tmain".into()],
                Some("list-windows") => vec!["$0\t@1\t0\tnu".into()],
                Some("list-panes") => vec!["@1\t%2\t/dev/ttys005\tnu\t/tmp".into()],
                Some("capture-pane") => self.capture.clone(),
                Some("split-window" | "new-window") => vec!["%7".into()],
                _ => vec![],
            };
            Box::pin(async move { Ok(reply) })
        }
    }

    async fn plugin(capture: &[&str]) -> (TmuxPlugin, Arc<Fake>) {
        let fake = Arc::new(Fake {
            capture: capture.iter().map(|l| (*l).to_owned()).collect(),
            ..Fake::default()
        });
        let server = Arc::new(Server::with(fake.clone()));
        server.refresh().await;
        fake.lines.lock().unwrap().clear();
        (TmuxPlugin::new(server), fake)
    }

    fn sent(fake: &Fake) -> Vec<String> {
        let lines = fake.lines.lock().unwrap().clone();
        lines
            .into_iter()
            .filter(|l| !l.starts_with("list-"))
            .collect()
    }

    #[tokio::test]
    async fn calls_become_tmux_commands() {
        let (p, fake) = plugin(&[]).await;
        let pane: Name = "p2".into();
        p.send_text(&pane, "echo \"$HOME\"\n").await.unwrap();
        p.send_keys(&pane, &["ctrl-c".into(), "enter".into()])
            .await
            .unwrap();
        let open = OpenParams {
            node: "tmux/p2".parse().unwrap(),
            place: Place::Split,
            directory: Some("/tmp/a b".into()),
            command: Some("top -d 1".into()),
        };
        assert_eq!(p.open(&pane, &open).await.unwrap().as_str(), "p7");
        p.focus(&pane).await.unwrap();
        p.close(&"w1".into()).await.unwrap();
        let buffer = format!("casca-paste-{}-0", std::process::id());
        assert_eq!(
            sent(&fake),
            [
                format!(r#"set-buffer -b {buffer} -- "echo \"\$HOME\"\n""#),
                format!("paste-buffer -p -d -b {buffer} -t %2"),
                "send-keys -t %2 C-c Enter".into(),
                r##"split-window -t %2 -P -F "#{pane_id}" -c "/tmp/a b" "top -d 1""##.into(),
                "select-window -t %2".into(),
                "select-pane -t %2".into(),
                "kill-window -t @1".into(),
            ]
        );
    }

    #[tokio::test]
    async fn unknown_nodes_bad_keys_and_big_text_are_refused_before_tmux() {
        let (p, fake) = plugin(&[]).await;
        let gone = p.focus(&"p99".into()).await.unwrap_err();
        assert_eq!(gone.code, codes::NO_NODE);
        let window_as_pane = p.send_text(&"w1".into(), "x").await.unwrap_err();
        assert_eq!(window_as_pane.code, codes::INVALID_PARAMS);
        let key = p.send_keys(&"p2".into(), &["kill-server".into()]).await;
        assert_eq!(key.unwrap_err().code, codes::INVALID_PARAMS);
        let big = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(p.send_text(&"p2".into(), &big).await.is_err());
        let blocks = OutputParams {
            node: "tmux/p2".parse().unwrap(),
            command: Some(1),
            start: 0,
            max_bytes: None,
        };
        assert!(p.output(&"p2".into(), &blocks).await.is_err());
        assert!(sent(&fake).is_empty());
    }

    #[tokio::test]
    async fn output_reads_byte_ranges_and_search_is_bounded() {
        let (p, _fake) = plugin(&["one", "two hits", "three hits", "héllo hits"]).await;
        let node: Name = "p2".into();
        let range = |start, max| OutputParams {
            node: "tmux/p2".parse().unwrap(),
            command: None,
            start,
            max_bytes: Some(max),
        };
        let all = p.output(&node, &range(0, 1000)).await.unwrap();
        assert_eq!(all.text, "one\ntwo hits\nthree hits\nhéllo hits");
        assert_eq!((all.total_bytes, all.truncated), (35, false));
        let middle = p.output(&node, &range(4, 3)).await.unwrap();
        assert_eq!((middle.text.as_str(), middle.truncated), ("two", true));
        // A range that would cut `é` stops before it.
        let cut = p.output(&node, &range(24, 2)).await.unwrap();
        assert_eq!(cut.text, "h");
        let found = p.search(&node, "hits", 2).await.unwrap();
        let lines: Vec<u64> = found.matches.iter().map(|m| m.line).collect();
        assert_eq!((lines, found.more), (vec![1, 2], true));
    }
}
