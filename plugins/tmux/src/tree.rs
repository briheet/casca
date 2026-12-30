//! A snapshot as casca nodes, and node ids back to tmux targets.
//!
//! - One root per tmux client (kind `client`, id `c-<tty>`), attaching to
//!   `tty:<client tty>`, so the terminal showing the client holds it.
//! - A session hangs under the first client (by tty) that shows it; the
//!   other clients showing it are leaves that name it (the core renders a
//!   node once; requests2.md T4). Sessions no client shows hang under a root
//!   `server` that attaches nowhere.
//! - session `s<n>` -> window `w<n>` -> pane `p<n>` (tmux ids `$n`, `@n`,
//!   `%n`); each pane is a mount point `tty:<pane tty>` for what runs in it.
//!
//! Must not know how the snapshot was read.

use casca_proto::methods::{gui, terminal};
use casca_proto::{Interface, MAX_LABEL_BYTES, MAX_NODES, Name, Node};

use crate::snapshot::{Session, Snapshot};

/// What a local node id names in tmux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Session(u32),
    Window(u32),
    Pane(u32),
}

impl Target {
    pub(crate) fn parse(local: &Name) -> Option<Target> {
        let s = local.as_str();
        let (kind, n) = s.split_at_checked(1)?;
        let n = n.parse().ok()?;
        match kind {
            "s" => Some(Target::Session(n)),
            "w" => Some(Target::Window(n)),
            "p" => Some(Target::Pane(n)),
            _ => None,
        }
    }

    /// The tmux target: `$1`, `@1`, `%1`.
    pub(crate) fn tmux(self) -> String {
        match self {
            Target::Session(n) => format!("${n}"),
            Target::Window(n) => format!("@{n}"),
            Target::Pane(n) => format!("%{n}"),
        }
    }

    pub(crate) fn local(self) -> Name {
        let id = match self {
            Target::Session(n) => format!("s{n}"),
            Target::Window(n) => format!("w{n}"),
            Target::Pane(n) => format!("p{n}"),
        };
        Name::new(id).expect("a letter and digits are a name")
    }
}

/// One line for a label: control characters replaced, cut to the cap.
#[derive(Debug)]
struct Label;

impl Label {
    fn of(text: &str) -> String {
        let mut label: String = text
            .chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect();
        if label.len() > MAX_LABEL_BYTES {
            let cut = (0..=MAX_LABEL_BYTES)
                .rev()
                .find(|&i| label.is_char_boundary(i))
                .unwrap_or(0);
            label.truncate(cut);
        }
        label
    }
}

impl Snapshot {
    /// The roots to publish; nothing for an empty server. At most
    /// [`MAX_NODES`] nodes: panes, then windows, past it are left out.
    pub(crate) fn tree(&self, server: &str) -> Vec<Node> {
        let mut budget = MAX_NODES;
        let mut roots = Vec::new();
        let mut shown: Vec<u32> = Vec::new();
        for client in &self.clients {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let session = self.sessions.iter().find(|s| s.id == client.session);
            let name = session.map_or("?", |s| s.name.as_str());
            let id = format!(
                "c{}",
                client
                    .tty
                    .replace(|c: char| !c.is_ascii_alphanumeric(), "-")
            );
            let Ok(id) = Name::new(id) else { continue };
            let mut root = Node::new(id, "client".into(), "").attach(format!("tty:{}", client.tty));
            match session {
                Some(s) if !shown.contains(&s.id) => {
                    shown.push(s.id);
                    root.label = Label::of(&format!("tmux client {}", client.tty));
                    root = root.child(self.session(s, &mut budget));
                }
                _ => {
                    let local = Target::Session(client.session).local();
                    root.label = Label::of(&format!(
                        "tmux client {}: also shows session {name} (tmux/{local})",
                        client.tty
                    ));
                }
            }
            roots.push(root);
        }
        let unshown: Vec<&Session> = self
            .sessions
            .iter()
            .filter(|s| !shown.contains(&s.id))
            .collect();
        if !unshown.is_empty() && budget > 0 {
            budget -= 1;
            let label = Label::of(&format!("tmux server {server}: sessions no client shows"));
            let mut root = Node::new("server".into(), "server".into(), label);
            for s in unshown {
                if budget == 0 {
                    break;
                }
                root = root.child(self.session(s, &mut budget));
            }
            roots.push(root);
        }
        roots
    }

    fn session(&self, s: &Session, budget: &mut usize) -> Node {
        *budget = budget.saturating_sub(1);
        let mut node = Node::new(
            Target::Session(s.id).local(),
            "session".into(),
            Label::of(&s.name),
        );
        let gui = Interface::of::<gui::V1>().without(&["invoke"]);
        let pane_terminal = Interface::of::<terminal::V1>().without(&["commands"]);
        for w in self.windows.iter().filter(|w| w.session == s.id) {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let label = Label::of(&format!("{}: {}", w.index, w.name));
            let mut window =
                Node::new(Target::Window(w.id).local(), "window".into(), label).with(gui.clone());
            for p in self.panes.iter().filter(|p| p.window == w.id) {
                if *budget == 0 {
                    break;
                }
                *budget -= 1;
                let label = Label::of(&format!("{} {}", p.command, p.path));
                let pane = Node::new(Target::Pane(p.id).local(), "pane".into(), label)
                    .with(gui.clone())
                    .with(pane_terminal.clone())
                    .mount(format!("tty:{}", p.tty));
                window = window.child(pane);
            }
            node = node.child(window);
        }
        node
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{Client, Pane, Window};

    fn snapshot() -> Snapshot {
        let session = |id, name: &str| Session {
            id,
            name: name.into(),
        };
        let window = |session, id| Window {
            session,
            id,
            index: id,
            name: format!("win{id}"),
        };
        let pane = |window, id| Pane {
            window,
            id,
            tty: format!("/dev/ttys10{id}"),
            command: "nu".into(),
            path: "/tmp".into(),
        };
        Snapshot {
            sessions: vec![session(0, "main"), session(1, "other"), session(2, "idle")],
            windows: vec![window(0, 0), window(1, 1), window(2, 2)],
            panes: vec![pane(0, 0), pane(0, 1), pane(1, 2), pane(2, 3)],
            clients: vec![
                Client {
                    tty: "/dev/ttys001".into(),
                    session: 0,
                },
                Client {
                    tty: "/dev/ttys002".into(),
                    session: 0,
                },
                Client {
                    tty: "/dev/ttys003".into(),
                    session: 1,
                },
            ],
        }
    }

    /// `depth id kind attach/mount label`, one per node.
    fn lines(nodes: &[Node], depth: usize, out: &mut Vec<String>) {
        for n in nodes {
            let key = n
                .attach
                .as_ref()
                .or(n.mount.as_ref())
                .cloned()
                .unwrap_or_default();
            out.push(format!("{depth} {} {} {key} {}", n.id, n.kind, n.label));
            lines(&n.children, depth + 1, out);
        }
    }

    #[test]
    fn clients_attach_sessions_once_and_unshown_sessions_go_under_the_server() {
        let mut out = Vec::new();
        lines(&snapshot().tree("casca-test"), 0, &mut out);
        assert_eq!(
            out,
            [
                "0 c-dev-ttys001 client tty:/dev/ttys001 tmux client /dev/ttys001",
                "1 s0 session  main",
                "2 w0 window  0: win0",
                "3 p0 pane tty:/dev/ttys100 nu /tmp",
                "3 p1 pane tty:/dev/ttys101 nu /tmp",
                "0 c-dev-ttys002 client tty:/dev/ttys002 tmux client /dev/ttys002: also shows session main (tmux/s0)",
                "0 c-dev-ttys003 client tty:/dev/ttys003 tmux client /dev/ttys003",
                "1 s1 session  other",
                "2 w1 window  1: win1",
                "3 p2 pane tty:/dev/ttys102 nu /tmp",
                "0 server server  tmux server casca-test: sessions no client shows",
                "1 s2 session  idle",
                "2 w2 window  2: win2",
                "3 p3 pane tty:/dev/ttys103 nu /tmp",
            ]
        );
        assert!(Node::validate_tree(&snapshot().tree("x")).is_ok());
        assert!(Snapshot::default().tree("x").is_empty());
    }

    #[test]
    fn panes_declare_terminal_without_commands_and_ids_round_trip() {
        let tree = snapshot().tree("x");
        let pane = &tree[0].children[0].children[0].children[0];
        let terminal = pane
            .interfaces
            .iter()
            .find(|i| i.name.as_str() == "terminal")
            .unwrap();
        assert_eq!(terminal.supports("commands"), None);
        assert!(terminal.supports("output").is_some());
        for t in [Target::Session(3), Target::Window(0), Target::Pane(12)] {
            assert_eq!(Target::parse(&t.local()), Some(t));
        }
        assert_eq!(Target::Pane(12).tmux(), "%12");
        assert_eq!(Target::parse(&"server".into()), None);
    }

    #[test]
    fn labels_are_one_bounded_line_and_nodes_are_capped() {
        let mut big = snapshot();
        big.sessions[0].name = format!("a\nb{}", "é".repeat(300));
        big.panes = (0..2000)
            .map(|id| Pane {
                window: 0,
                id,
                tty: format!("/dev/p{id}"),
                command: "sh".into(),
                path: "/".into(),
            })
            .collect();
        let tree = big.tree("x");
        let label = &tree[0].children[0].label;
        assert!(label.starts_with("a?b") && label.len() <= MAX_LABEL_BYTES);
        assert!(Node::validate_tree(&tree).unwrap() <= MAX_NODES);
    }
}
