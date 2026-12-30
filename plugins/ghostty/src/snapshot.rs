//! What Ghostty has at one poll: windows, their tabs, their terminals, as
//! the helper reads them, and the node tree published for it. Must not know
//! how it is read or when it is published.

use casca_plugin::proto::methods::{gui, terminal};
use casca_plugin::proto::{MAX_LABEL_BYTES, MAX_NODES};
use casca_plugin::{Interface, Name, Node};
use serde::{Deserialize, Serialize};

use crate::bridge::{Element, Kind};

/// The local id of the root node, the app itself.
pub const APP_NODE: &str = "app";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub windows: Vec<Window>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub tabs: Vec<Tab>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub terminals: Vec<Terminal>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terminal {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// The device path, `/dev/ttys003`; empty if Ghostty did not say.
    #[serde(default)]
    pub tty: String,
}

impl Snapshot {
    /// The window, tab or terminal with Ghostty id `id`.
    pub fn find(&self, id: &str) -> Option<Element> {
        let element = |kind, window: &Window| {
            Some(Element {
                kind,
                id: id.into(),
                window: window.id.clone(),
            })
        };
        for w in &self.windows {
            if w.id == id {
                return element(Kind::Window, w);
            }
            for t in &w.tabs {
                if t.id == id {
                    return element(Kind::Tab, w);
                }
                if t.terminals.iter().any(|x| x.id == id) {
                    return element(Kind::Terminal, w);
                }
            }
        }
        None
    }

    /// The tree: the app, its windows, their tabs, their terminals, each
    /// terminal a mount keyed by its tty. Ids that are not valid names are
    /// left out, and so is everything past the node cap.
    pub fn tree(&self) -> Vec<Node> {
        let mut left = MAX_NODES - 1;
        let mut take = |id: &str| match Name::new(id) {
            Ok(name) if left > 0 => {
                left -= 1;
                Some(name)
            }
            _ => None,
        };
        let open_only = || {
            Interface::of::<terminal::V1>().without(&[
                "send_text",
                "send_keys",
                "commands",
                "output",
                "search",
            ])
        };
        let gui_no_invoke = || Interface::of::<gui::V1>().without(&["invoke"]);
        let label = format!("Ghostty {}", self.version);
        let mut app =
            Node::new(APP_NODE.into(), "app".into(), Self::label(&label)).with(open_only());
        for w in &self.windows {
            let Some(id) = take(&w.id) else { continue };
            let mut window = Node::new(id, "window".into(), Self::label(&w.name))
                .with(gui_no_invoke())
                .with(open_only());
            for t in &w.tabs {
                let Some(id) = take(&t.id) else { continue };
                let mut tab =
                    Node::new(id, "tab".into(), Self::label(&t.name)).with(gui_no_invoke());
                for x in &t.terminals {
                    let Some(id) = take(&x.id) else { continue };
                    let mut node = Node::new(id, "terminal".into(), Self::label(&x.name))
                        .with(Interface::of::<gui::V1>())
                        .with(
                            Interface::of::<terminal::V1>()
                                .without(&["commands", "output", "search"]),
                        );
                    if !x.tty.is_empty() {
                        node = node.mount(format!("tty:{}", x.tty));
                    }
                    tab = tab.child(node);
                }
                window = window.child(tab);
            }
            app = app.child(window);
        }
        vec![app]
    }

    /// `text` as a label: control characters as spaces, cut to the cap.
    fn label(text: &str) -> String {
        let mut label = String::new();
        for c in text.chars() {
            if label.len() + c.len_utf8() > MAX_LABEL_BYTES {
                break;
            }
            label.push(if c.is_control() { ' ' } else { c });
        }
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(windows: usize, tabs: usize, terminals: usize) -> Snapshot {
        let window = |w| Window {
            id: format!("tab-group-{w}"),
            name: format!("w{w}"),
            tabs: (0..tabs)
                .map(|t| Tab {
                    id: format!("tab-{w}-{t}"),
                    name: "t".into(),
                    terminals: (0..terminals)
                        .map(|x| Terminal {
                            id: format!("T-{w}-{t}-{x}"),
                            name: "zsh\u{1b}]0;x".into(),
                            tty: format!("/dev/ttys{w}{t}{x}"),
                        })
                        .collect(),
                })
                .collect(),
        };
        Snapshot {
            version: "1.4.0".into(),
            windows: (0..windows).map(window).collect(),
        }
    }

    #[test]
    fn finds_elements_with_their_window() {
        let s = snapshot(2, 2, 2);
        let found = s.find("T-1-0-1").unwrap();
        assert_eq!(
            (found.kind, found.window.as_str()),
            (Kind::Terminal, "tab-group-1")
        );
        assert_eq!(s.find("tab-0-1").unwrap().kind, Kind::Tab);
        assert!(s.find("nope").is_none());
    }

    #[test]
    fn the_tree_is_bounded_and_its_labels_are_clean() {
        let roots = snapshot(20, 10, 10).tree();
        assert!(Node::validate_tree(&roots).is_ok());
        let count = |n: &Node| -> usize {
            fn walk(n: &Node) -> usize {
                1 + n.children.iter().map(walk).sum::<usize>()
            }
            walk(n)
        };
        assert_eq!(count(&roots[0]), MAX_NODES);
        let long = Snapshot::label(&"é".repeat(300));
        assert!(long.len() <= MAX_LABEL_BYTES && long.is_char_boundary(long.len()));
    }
}
