//! What a tmux server holds right now: sessions, windows, panes and the
//! clients showing them, read with four `list-*` commands and parsed from
//! tab-separated formats. Control clients (ours included) are left out.
//! Must not know about nodes or casca.

use crate::tmux::{Tmux, TmuxError};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// In tmux's order.
    pub(crate) sessions: Vec<Session>,
    /// In session, then index, order; a window linked into several sessions
    /// is listed once, under the first.
    pub(crate) windows: Vec<Window>,
    /// In window, then index, order.
    pub(crate) panes: Vec<Pane>,
    /// Sorted by tty.
    pub(crate) clients: Vec<Client>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    pub(crate) id: u32,
    pub(crate) name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) session: u32,
    pub(crate) id: u32,
    pub(crate) index: u32,
    pub(crate) name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pane {
    pub(crate) window: u32,
    pub(crate) id: u32,
    pub(crate) tty: String,
    pub(crate) command: String,
    pub(crate) path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Client {
    pub(crate) tty: String,
    pub(crate) session: u32,
}

const SESSIONS: &str = r##"list-sessions -F "#{session_id}\t#{session_name}""##;
const WINDOWS: &str =
    r##"list-windows -a -F "#{session_id}\t#{window_id}\t#{window_index}\t#{window_name}""##;
const PANES: &str = r##"list-panes -a -F "#{window_id}\t#{pane_id}\t#{pane_tty}\t#{pane_current_command}\t#{pane_current_path}""##;
const CLIENTS: &str = r##"list-clients -F "#{client_control_mode}\t#{session_id}\t#{client_tty}""##;

impl Snapshot {
    pub(crate) async fn fetch(tmux: &dyn Tmux) -> Result<Snapshot, TmuxError> {
        let sessions = tmux.run(SESSIONS).await?;
        let windows = tmux.run(WINDOWS).await?;
        let panes = tmux.run(PANES).await?;
        let clients = tmux.run(CLIENTS).await?;
        Ok(Snapshot::parse(&sessions, &windows, &panes, &clients))
    }

    /// Lines that do not parse (tmux older than tested) are skipped.
    pub(crate) fn parse(
        sessions: &[String],
        windows: &[String],
        panes: &[String],
        clients: &[String],
    ) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for line in sessions {
            if let Some([id, name]) = Self::fields(line)
                && let Some(id) = Self::id(id, '$')
            {
                snapshot.sessions.push(Session {
                    id,
                    name: name.into(),
                });
            }
        }
        for line in windows {
            let Some([session, id, index, name]) = Self::fields(line) else {
                continue;
            };
            let (Some(session), Some(id), Ok(index)) =
                (Self::id(session, '$'), Self::id(id, '@'), index.parse())
            else {
                continue;
            };
            if !snapshot.windows.iter().any(|w| w.id == id) {
                snapshot.windows.push(Window {
                    session,
                    id,
                    index,
                    name: name.into(),
                });
            }
        }
        for line in panes {
            let Some([window, id, tty, command, path]) = Self::fields(line) else {
                continue;
            };
            let (Some(window), Some(id)) = (Self::id(window, '@'), Self::id(id, '%')) else {
                continue;
            };
            if !snapshot.panes.iter().any(|p| p.id == id) {
                let (tty, command, path) = (tty.into(), command.into(), path.into());
                snapshot.panes.push(Pane {
                    window,
                    id,
                    tty,
                    command,
                    path,
                });
            }
        }
        for line in clients {
            let Some([control, session, tty]) = Self::fields(line) else {
                continue;
            };
            if let (false, Some(session), false) =
                (control == "1", Self::id(session, '$'), tty.is_empty())
            {
                snapshot.clients.push(Client {
                    tty: tty.into(),
                    session,
                });
            }
        }
        snapshot.clients.sort_by(|a, b| a.tty.cmp(&b.tty));
        snapshot
    }

    /// Exactly `N` tab-separated fields; the last one may hold tabs.
    fn fields<const N: usize>(line: &str) -> Option<[&str; N]> {
        line.splitn(N, '\t').collect::<Vec<_>>().try_into().ok()
    }

    /// `$3`, `@3`, `%3` -> 3.
    fn id(text: &str, sigil: char) -> Option<u32> {
        text.strip_prefix(sigil)?.parse().ok()
    }

    pub(crate) fn pane(&self, id: u32) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    pub(crate) fn window(&self, id: u32) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|l| (*l).to_owned()).collect()
    }

    #[test]
    fn list_outputs_parse_and_control_clients_are_left_out() {
        let s = Snapshot::parse(
            &lines(&["$0\tmain", "$1\twith\ttab", "garbage"]),
            &lines(&["$0\t@0\t0\tnu", "$1\t@0\t3\tnu", "$1\t@2\t1\tlogs"]),
            &lines(&[
                "@0\t%0\t/dev/ttys005\tnu\t/Users/x",
                "@0\t%0\t/dev/ttys005\tnu\t/Users/x",
                "@2\t%4\t/dev/ttys007\ttail\t/tmp\tdir",
            ]),
            &lines(&["0\t$1\t/dev/ttys009", "1\t$0\t", "0\t$0\t/dev/ttys003"]),
        );
        assert_eq!(s.sessions.len(), 2);
        assert_eq!(s.sessions[1].name, "with\ttab");
        // `@0` is linked into both sessions: once, under the first.
        assert_eq!(
            s.windows
                .iter()
                .map(|w| (w.session, w.id))
                .collect::<Vec<_>>(),
            [(0, 0), (1, 2)]
        );
        assert_eq!(s.panes.len(), 2);
        assert_eq!(s.pane(4).map(|p| p.path.as_str()), Some("/tmp\tdir"));
        let ttys: Vec<&str> = s.clients.iter().map(|c| c.tty.as_str()).collect();
        assert_eq!(ttys, ["/dev/ttys003", "/dev/ttys009"]);
    }
}
