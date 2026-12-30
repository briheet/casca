//! What plugins publish: nodes (anything controllable), the interfaces a
//! node supports with their methods and side-effect classes, and mount keys
//! for nesting one plugin's nodes under another's. Must not know how nodes
//! are stored or routed. See docs/plugins.md.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::message::RpcError;
use crate::name::{MAX_NAME_BYTES, Name};

/// Most nodes one plugin may publish.
pub const MAX_NODES: usize = 1000;
/// Deepest nesting within one plugin's tree (a root is depth 0).
pub const MAX_DEPTH: usize = 8;
/// Longest node label.
pub const MAX_LABEL_BYTES: usize = 200;
/// Most interfaces on one node, and most methods in one interface.
pub const MAX_INTERFACES: usize = 8;
pub const MAX_METHODS: usize = 32;

/// A node's global id, `<plugin>/<local id>`. Local ids are chosen by the
/// plugin and stay the same while the thing exists. Once it is gone the id
/// answers `NO_NODE`; a caller lists the tree again to find what it wants.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NodeId {
    pub plugin: Name,
    pub local: Name,
}

impl NodeId {
    pub fn new(plugin: Name, local: Name) -> NodeId {
        NodeId { plugin, local }
    }
}

impl TryFrom<String> for NodeId {
    type Error = String;
    fn try_from(id: String) -> Result<NodeId, String> {
        let invalid = || "node ids are `<plugin>/<local id>`, both names".to_string();
        let (plugin, local) = id.split_once('/').ok_or_else(invalid)?;
        Ok(NodeId {
            plugin: Name::new(plugin).map_err(|_invalid| invalid())?,
            local: Name::new(local).map_err(|_invalid| invalid())?,
        })
    }
}

impl std::str::FromStr for NodeId {
    type Err = String;
    fn from_str(id: &str) -> Result<NodeId, String> {
        NodeId::try_from(id.to_string())
    }
}

impl From<NodeId> for String {
    fn from(id: NodeId) -> String {
        id.to_string()
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.plugin, self.local)
    }
}

/// What calling a method can do. For standard interfaces it comes from
/// `methods::STANDARD`; for others from the declaration. The core holds
/// every `outward` call for approval (docs/agents.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// Only reads.
    Read,
    /// Changes something inside the app (focus, type, open, close).
    Act,
    /// Reaches outside the app: send, post, delete, pay.
    Outward,
}

impl Effect {
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Read => "read",
            Effect::Act => "act",
            Effect::Outward => "outward",
        }
    }
}

/// One method a node supports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Supported {
    pub name: Name,
    pub effect: Effect,
}

/// An interface on a node, its version, and the methods of it that this
/// node supports: the capability flags generic callers check. Interfaces
/// whose name starts with `x-` are vendor extras that generic callers ignore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interface {
    pub name: Name,
    pub version: u32,
    pub methods: Vec<Supported>,
}

/// A standard interface: its name, version and every method it defines.
pub trait Spec {
    const NAME: &'static str;
    const VERSION: u32;
    const METHODS: &'static [(&'static str, Effect)];
}

impl Interface {
    /// A standard interface with all of its methods.
    pub fn of<S: Spec>() -> Interface {
        let methods = S::METHODS.iter().map(|&(name, effect)| Supported {
            name: name.into(),
            effect,
        });
        Interface {
            name: S::NAME.into(),
            version: S::VERSION,
            methods: methods.collect(),
        }
    }

    /// The same without the methods this node does not support.
    #[must_use]
    pub fn without(mut self, missing: &[&str]) -> Interface {
        self.methods.retain(|m| !missing.contains(&m.name.as_str()));
        self
    }

    /// The effect of `method` if this node supports it: from the standard
    /// table for a standard interface, else as declared.
    pub fn supports(&self, method: &str) -> Option<Effect> {
        self.methods.iter().find(|m| m.name == method)?;
        match crate::methods::standard(&self.name) {
            Some((_, methods)) => methods
                .iter()
                .find(|(name, _)| *name == method)
                .map(|&(_, effect)| effect),
            None => self
                .methods
                .iter()
                .find(|m| m.name == method)
                .map(|m| m.effect),
        }
    }

    /// A standard interface must have its version and only its methods,
    /// each with the table's effect, so that no declaration can make a
    /// method look harmless.
    pub fn check_standard(&self) -> Result<(), String> {
        let Some((version, methods)) = crate::methods::standard(&self.name) else {
            return Ok(());
        };
        if self.version != version {
            return Err(format!(
                "{}@{} is not a known version",
                self.name, self.version
            ));
        }
        for m in &self.methods {
            match methods.iter().find(|(name, _)| *name == m.name.as_str()) {
                Some(&(_, effect)) if effect == m.effect => {}
                Some(&(_, effect)) => {
                    return Err(format!(
                        "{self}.{} is {}, not {}",
                        m.name,
                        effect.as_str(),
                        m.effect.as_str()
                    ));
                }
                None => return Err(format!("{self} has no method {}", m.name)),
            }
        }
        Ok(())
    }
}

impl fmt::Display for Interface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

/// Anything controllable: a window, a terminal, a pane, a chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// Unique within the plugin.
    pub id: Name,
    pub kind: Name,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub interfaces: Vec<Interface>,
    /// This node's content is provided by whichever plugin attaches here
    /// with the same key (for a terminal, `tty:<path>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<String>,
    /// On a root only: attach this tree under the node mounted with this key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
}

impl Node {
    pub fn new(id: Name, kind: Name, label: impl Into<String>) -> Node {
        Node {
            id,
            kind,
            label: label.into(),
            interfaces: Vec::new(),
            mount: None,
            attach: None,
            children: Vec::new(),
        }
    }

    #[must_use]
    pub fn with(mut self, interface: Interface) -> Node {
        self.interfaces.push(interface);
        self
    }

    #[must_use]
    pub fn child(mut self, child: Node) -> Node {
        self.children.push(child);
        self
    }

    #[must_use]
    pub fn mount(mut self, key: impl Into<String>) -> Node {
        self.mount = Some(key.into());
        self
    }

    #[must_use]
    pub fn attach(mut self, key: impl Into<String>) -> Node {
        self.attach = Some(key.into());
        self
    }

    /// Check a plugin's whole tree against the caps above; the number of
    /// nodes. Labels and keys end up in agents' context and in terminals.
    pub fn validate_tree(roots: &[Node]) -> Result<usize, RpcError> {
        let mut stack: Vec<(&Node, usize)> = roots.iter().map(|r| (r, 0)).collect();
        let mut ids = std::collections::HashSet::new();
        while let Some((node, depth)) = stack.pop() {
            let invalid = |what: &str| {
                Err(RpcError::invalid_params(format!(
                    "node {}: {what}",
                    node.id
                )))
            };
            if ids.len() == MAX_NODES {
                return Err(RpcError::invalid_params(format!(
                    "more than {MAX_NODES} nodes"
                )));
            }
            if !ids.insert(&node.id) {
                return invalid("id used twice");
            }
            if depth > MAX_DEPTH {
                return invalid("nested deeper than the cap");
            }
            if node.label.len() > MAX_LABEL_BYTES || node.label.chars().any(char::is_control) {
                return invalid("label over the cap or with control characters");
            }
            let bad_key = |k: &Option<String>| {
                k.as_ref().is_some_and(|k| {
                    k.is_empty() || k.len() > MAX_NAME_BYTES || k.chars().any(char::is_control)
                })
            };
            if bad_key(&node.mount) || bad_key(&node.attach) || (depth > 0 && node.attach.is_some())
            {
                return invalid("bad mount or attach key (attach is for roots only)");
            }
            if node.interfaces.len() > MAX_INTERFACES
                || node
                    .interfaces
                    .iter()
                    .any(|i| i.methods.len() > MAX_METHODS)
            {
                return invalid("too many interfaces or methods");
            }
            for interface in &node.interfaces {
                interface
                    .check_standard()
                    .map_err(|e| RpcError::invalid_params(format!("node {}: {e}", node.id)))?;
            }
            stack.extend(node.children.iter().map(|c| (c, depth + 1)));
        }
        Ok(ids.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_trees_are_checked() {
        let id: NodeId = serde_json::from_value(json!("ghostty/t1")).unwrap();
        assert_eq!((id.plugin.as_str(), id.local.as_str()), ("ghostty", "t1"));
        for bad in ["t1", "a/b/c", "a/", "x y/t"] {
            assert!(
                serde_json::from_value::<NodeId>(json!(bad)).is_err(),
                "{bad}"
            );
        }
        let leaf = |id: &'static str| Node::new(id.into(), "pane".into(), "");
        let ok = [leaf("a").child(leaf("b").mount("tty:/dev/ttys001"))];
        assert_eq!(Node::validate_tree(&ok), Ok(2));
        let twice = [leaf("a").child(leaf("a"))];
        let deep = (0..=MAX_DEPTH).fold(leaf("x"), |n, i| {
            Node::new(Name::new(format!("n{i}")).unwrap(), "k".into(), "").child(n)
        });
        let nested_attach = [leaf("a").child(leaf("b").attach("k"))];
        let label = [Node::new("a".into(), "k".into(), "line\nbreak")];
        let mut harmless = Interface::of::<crate::methods::terminal::V1>();
        for m in &mut harmless.methods {
            m.effect = Effect::Read;
        }
        let relabelled = [leaf("a").with(harmless)];
        let mut invented = Interface::of::<crate::methods::gui::V1>();
        invented.methods.push(Supported {
            name: "erase".into(),
            effect: Effect::Read,
        });
        let invented = [leaf("a").with(invented)];
        for bad in [
            &twice[..],
            &[deep],
            &nested_attach,
            &label,
            &relabelled,
            &invented,
        ] {
            assert!(Node::validate_tree(bad).is_err());
        }
    }
}
