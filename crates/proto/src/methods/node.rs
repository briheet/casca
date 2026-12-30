//! `node.*`, served by the core: a plugin publishes its tree, anyone reads
//! the merged tree, and every change is logged as a `node.changed` event.

use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};

use super::Method;
use super::debug::{Format, Rendered};
use crate::name::Name;
use crate::node::{Interface, Node, NodeId};
use crate::text::Escaped;

#[derive(Debug)]
pub struct Publish;
#[derive(Debug)]
pub struct Tree;

impl Method for Publish {
    const NAME: &'static str = "node.publish";
    type Params = PublishParams;
    type Output = PublishResult;
}

impl Method for Tree {
    const NAME: &'static str = "node.tree";
    type Params = TreeParams;
    type Output = Rendered<TreeResult>;
}

/// The plugin's whole tree; it replaces what the plugin published before.
/// The plugin is the client's `hello` name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishParams {
    pub roots: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishResult {
    pub nodes: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TreeParams {
    /// Start here instead of at the top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<NodeId>,
    /// Levels below the start; at most 16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<usize>,
    #[serde(default)]
    pub format: Format,
}

/// A node of the merged tree, in tree order with its depth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeNode {
    pub depth: usize,
    pub id: NodeId,
    pub kind: Name,
    pub label: String,
    pub interfaces: Vec<Interface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeResult {
    pub nodes: Vec<TreeNode>,
    /// Nodes were left out (count or depth cap).
    pub more: bool,
}

/// The payload of a `node.changed` event: local ids, at most 20 of each.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Changed {
    pub plugin: Name,
    pub added: Vec<Name>,
    pub removed: Vec<Name>,
    pub changed: Vec<Name>,
    /// A list was cut at 20.
    #[serde(default)]
    pub more: bool,
}

impl Display for TreeResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut newline = "";
        for node in &self.nodes {
            let indent = node.depth * 2;
            write!(
                f,
                "{newline}{:indent$}{} {} \"{}\" [",
                "",
                node.id,
                node.kind,
                Escaped(&node.label)
            )?;
            let mut space = "";
            for interface in &node.interfaces {
                write!(f, "{space}{interface}")?;
                space = " ";
            }
            f.write_str("]")?;
            if let Some(key) = &node.mount {
                write!(f, " mount {}", Escaped(key))?;
            }
            newline = "\n";
        }
        if self.nodes.is_empty() {
            f.write_str("no nodes")?;
        }
        if self.more {
            write!(f, "\n... more nodes: pass a root or a smaller depth")?;
        }
        Ok(())
    }
}
