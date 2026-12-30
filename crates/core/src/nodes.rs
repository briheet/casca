//! Plugins' published node trees and their merged view: who owns a node,
//! what it supports, what changed between two publications, and the tree
//! across mounts. Plain data, kept per client by the registry. Must not know
//! about connections, the event log, or what any interface means.

use std::collections::{BTreeMap, HashMap, HashSet};

use casca_proto::methods::node::{Changed, TreeNode, TreeResult};
use casca_proto::{Effect, Name, Node, NodeId};

/// Most nodes in one `node.tree` result, and its deepest level.
const MAX_TREE_NODES: usize = 200;
const MAX_TREE_DEPTH: usize = 16;
/// Most ids of each list in a `node.changed` payload.
const MAX_CHANGED_IDS: usize = 20;

/// One plugin's tree, flattened so that nodes are found by local id.
pub(crate) struct Published {
    pub(crate) plugin: Name,
    /// Each node without its children, which are indexes into `nodes`.
    nodes: Vec<(Node, Vec<usize>)>,
    roots: Vec<usize>,
    index: HashMap<Name, usize>,
}

/// What a node-addressed call finds.
pub(crate) enum Lookup {
    Supported(Effect),
    /// The node is there but does not declare this interface method.
    Unsupported,
    NoNode,
}

impl Published {
    /// `roots` must have passed `Node::validate_tree` (unique ids, caps).
    pub(crate) fn new(plugin: Name, roots: Vec<Node>) -> Published {
        let mut published = Published {
            plugin,
            nodes: Vec::new(),
            roots: Vec::new(),
            index: HashMap::new(),
        };
        for root in roots {
            let at = published.add(root);
            published.roots.push(at);
        }
        published
    }

    fn add(&mut self, mut node: Node) -> usize {
        let at = self.nodes.len();
        let children = std::mem::take(&mut node.children);
        self.index.insert(node.id.clone(), at);
        self.nodes.push((node, Vec::new()));
        let children: Vec<usize> = children.into_iter().map(|c| self.add(c)).collect();
        if let Some((_, slot)) = self.nodes.get_mut(at) {
            *slot = children;
        }
        at
    }

    fn node(&self, local: &str) -> Option<&Node> {
        self.nodes
            .get(*self.index.get(local)?)
            .map(|(node, _)| node)
    }

    /// Whether `local` declares `<interface>.<method>`.
    pub(crate) fn lookup(&self, local: &str, interface: &str, method: &str) -> Lookup {
        let Some(node) = self.node(local) else {
            return Lookup::NoNode;
        };
        let effect = node
            .interfaces
            .iter()
            .filter(|i| i.name == interface)
            .find_map(|i| i.supports(method));
        effect.map_or(Lookup::Unsupported, Lookup::Supported)
    }

    /// From `old` (absent: nothing published) to `new` (absent: removed).
    /// `None` if nothing changed.
    pub(crate) fn changes(
        plugin: &Name,
        old: Option<&Published>,
        new: Option<&Published>,
    ) -> Option<Changed> {
        let mut changed = Changed {
            plugin: plugin.clone(),
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
            more: false,
        };
        let push = |list: &mut Vec<Name>, more: &mut bool, id: &Name| {
            if list.len() < MAX_CHANGED_IDS {
                list.push(id.clone());
            } else {
                *more = true;
            }
        };
        for (node, _) in new.map(|p| p.nodes.as_slice()).unwrap_or_default() {
            match old.and_then(|o| o.node(&node.id)) {
                None => push(&mut changed.added, &mut changed.more, &node.id),
                Some(before) if before != node => {
                    push(&mut changed.changed, &mut changed.more, &node.id)
                }
                Some(_) => {}
            }
        }
        for (node, _) in old.map(|p| p.nodes.as_slice()).unwrap_or_default() {
            if new.and_then(|n| n.node(&node.id)).is_none() {
                push(&mut changed.removed, &mut changed.more, &node.id);
            }
        }
        let empty =
            changed.added.is_empty() && changed.removed.is_empty() && changed.changed.is_empty();
        (!empty).then_some(changed)
    }
}

/// Every client's published tree, by client id, merged across mounts: a
/// node with `mount: K` has as further children the roots that `attach: K`.
pub(crate) struct Forest<'a>(pub(crate) BTreeMap<u64, &'a Published>);

impl Forest<'_> {
    /// The plugin that published `plugin`, if connected.
    pub(crate) fn owner(&self, plugin: &str) -> Option<(u64, &Published)> {
        self.0
            .iter()
            .find(|(_, p)| p.plugin == plugin)
            .map(|(id, p)| (*id, *p))
    }

    /// The tree from `root` (or from the top: roots that attach nowhere
    /// mounted), to `depth` levels, in tree order; at most [`MAX_TREE_NODES`].
    pub(crate) fn render(&self, root: Option<&NodeId>, depth: Option<usize>) -> TreeResult {
        let depth = depth.unwrap_or(MAX_TREE_DEPTH).min(MAX_TREE_DEPTH);
        let mounted: HashSet<&str> = self
            .nodes()
            .filter_map(|(_, _, n)| n.0.mount.as_deref())
            .collect();
        let mut stack: Vec<(u64, usize, usize)> = match root {
            Some(id) => self
                .owner(&id.plugin)
                .and_then(|(client, p)| Some((client, *p.index.get(&id.local)?, 0)))
                .into_iter()
                .collect(),
            None => self.roots(|key| key.is_none_or(|k| !mounted.contains(k.as_str()))),
        };
        stack.reverse();
        let (mut nodes, mut more, mut seen) = (Vec::new(), false, HashSet::new());
        while let Some((client, at, level)) = stack.pop() {
            let Some(((node, children), plugin)) = self
                .0
                .get(&client)
                .and_then(|p| Some((p.nodes.get(at)?, &p.plugin)))
            else {
                continue;
            };
            if !seen.insert((client, at)) {
                continue;
            }
            if nodes.len() == MAX_TREE_NODES {
                more = true;
                break;
            }
            nodes.push(TreeNode {
                depth: level,
                id: NodeId::new(plugin.clone(), node.id.clone()),
                kind: node.kind.clone(),
                label: node.label.clone(),
                interfaces: node.interfaces.clone(),
                mount: node.mount.clone(),
            });
            let mut below: Vec<(u64, usize, usize)> =
                children.iter().map(|&c| (client, c, level + 1)).collect();
            if let Some(key) = &node.mount {
                below.extend(
                    self.roots(|k| k == Some(key))
                        .into_iter()
                        .map(|(c, r, _)| (c, r, level + 1)),
                );
            }
            if level == depth {
                more |= !below.is_empty();
                continue;
            }
            stack.extend(below.into_iter().rev());
        }
        TreeResult { nodes, more }
    }

    /// Roots whose attach key passes `select`, by client then publication order.
    fn roots(&self, select: impl Fn(Option<&String>) -> bool) -> Vec<(u64, usize, usize)> {
        let all = self
            .0
            .iter()
            .flat_map(|(client, p)| p.roots.iter().map(move |&r| (*client, r, p)));
        all.filter(|(_, r, p)| {
            p.nodes
                .get(*r)
                .is_some_and(|(n, _)| select(n.attach.as_ref()))
        })
        .map(|(client, r, _)| (client, r, 0))
        .collect()
    }

    fn nodes(&self) -> impl Iterator<Item = (u64, usize, &(Node, Vec<usize>))> {
        self.0.iter().flat_map(|(client, p)| {
            p.nodes
                .iter()
                .enumerate()
                .map(move |(i, n)| (*client, i, n))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use casca_proto::Interface;
    use casca_proto::methods::terminal;

    fn node(id: &'static str) -> Node {
        Node::new(id.into(), "k".into(), id)
    }

    #[test]
    fn mounts_merge_trees_and_changes_are_diffed() {
        let app = Published::new(
            "app".into(),
            vec![
                node("w").child(
                    node("t")
                        .mount("tty:1")
                        .with(Interface::of::<terminal::V1>().without(&["search"])),
                ),
            ],
        );
        let mux = Published::new(
            "mux".into(),
            vec![node("p").attach("tty:1"), node("lost").attach("tty:9")],
        );
        assert!(matches!(
            app.lookup("t", "terminal", "output"),
            Lookup::Supported(Effect::Read)
        ));
        assert!(matches!(
            app.lookup("t", "terminal", "search"),
            Lookup::Unsupported
        ));
        assert!(matches!(
            app.lookup("x", "terminal", "output"),
            Lookup::NoNode
        ));
        let forest = Forest(BTreeMap::from([(1, &app), (2, &mux)]));
        let ids = |r: TreeResult| {
            r.nodes
                .iter()
                .map(|n| format!("{}:{}", n.depth, n.id))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(forest.render(None, None)),
            ["0:app/w", "1:app/t", "2:mux/p", "0:mux/lost"]
        );
        let shallow = forest.render(None, Some(0));
        assert!(shallow.more);
        assert_eq!(
            ids(forest.render(Some(&NodeId::new("app".into(), "t".into())), None)),
            ["0:app/t", "1:mux/p"]
        );

        let renamed = Published::new(
            "app".into(),
            vec![Node::new("w".into(), "k".into(), "new label")],
        );
        let changed = Published::changes(&"app".into(), Some(&app), Some(&renamed)).unwrap();
        assert_eq!(
            (changed.added.len(), changed.removed, changed.changed),
            (0, vec![Name::from("t")], vec![Name::from("w")])
        );
        assert!(Published::changes(&"app".into(), Some(&app), Some(&app)).is_none());
        assert_eq!(
            Published::changes(&"app".into(), Some(&app), None)
                .unwrap()
                .removed
                .len(),
            2
        );
    }
}
