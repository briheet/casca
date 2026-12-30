//! `gui@1`, the base interface for anything on screen. Served by the plugin
//! that owns the node named in `node`; listing and watching come from the
//! core (`node.tree`, `node.changed` events).

use serde::{Deserialize, Serialize};

use super::Method;
use crate::name::Name;
use crate::node::{Effect, NodeId, Spec};

/// The interface as a node declares it: `Interface::of::<gui::V1>()`.
#[derive(Debug)]
pub struct V1;

impl Spec for V1 {
    const NAME: &'static str = "gui";
    const VERSION: u32 = 1;
    const METHODS: &'static [(&'static str, Effect)] = &[
        ("focus", Effect::Act),
        ("invoke", Effect::Act),
        ("close", Effect::Act),
    ];
}

#[derive(Debug)]
pub struct Focus;
#[derive(Debug)]
pub struct Invoke;
#[derive(Debug)]
pub struct Close;

impl Method for Focus {
    const NAME: &'static str = "gui.focus";
    type Params = Target;
    type Output = ();
}

impl Method for Invoke {
    const NAME: &'static str = "gui.invoke";
    type Params = InvokeParams;
    type Output = ();
}

impl Method for Close {
    const NAME: &'static str = "gui.close";
    type Params = Target;
    type Output = ();
}

/// Params of a method that needs only its node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub node: NodeId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InvokeParams {
    pub node: NodeId,
    /// An action the app defines, for example `new_tab` or `toggle_fullscreen`.
    pub action: Name,
}
