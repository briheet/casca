//! `terminal@1`: a terminal, a multiplexer pane, anything with a shell in
//! it. Raw screen content is never returned unasked: `commands` lists
//! command blocks, `output` and `search` read bounded ranges of output.

use serde::{Deserialize, Serialize};

use super::Method;
use crate::name::Name;
use crate::node::{Effect, NodeId, Spec};

/// Default and largest `max_bytes` of `output`.
pub const OUTPUT_DEFAULT_BYTES: usize = 4096;
pub const OUTPUT_MAX_BYTES: usize = 65_536;
/// Most entries `commands` and `search` return.
pub const MAX_ENTRIES: usize = 50;

#[derive(Debug)]
pub struct V1;

impl Spec for V1 {
    const NAME: &'static str = "terminal";
    const VERSION: u32 = 1;
    const METHODS: &'static [(&'static str, Effect)] = &[
        ("open", Effect::Act),
        ("send_text", Effect::Act),
        ("send_keys", Effect::Act),
        ("commands", Effect::Read),
        ("output", Effect::Read),
        ("search", Effect::Read),
    ];
}

#[derive(Debug)]
pub struct Open;
#[derive(Debug)]
pub struct SendText;
#[derive(Debug)]
pub struct SendKeys;
#[derive(Debug)]
pub struct Commands;
#[derive(Debug)]
pub struct Output;
#[derive(Debug)]
pub struct Search;

impl Method for Open {
    const NAME: &'static str = "terminal.open";
    type Params = OpenParams;
    type Output = Opened;
}
impl Method for SendText {
    const NAME: &'static str = "terminal.send_text";
    type Params = SendTextParams;
    type Output = ();
}
impl Method for SendKeys {
    const NAME: &'static str = "terminal.send_keys";
    type Params = SendKeysParams;
    type Output = ();
}
impl Method for Commands {
    const NAME: &'static str = "terminal.commands";
    type Params = CommandsParams;
    type Output = CommandsResult;
}
impl Method for Output {
    const NAME: &'static str = "terminal.output";
    type Params = OutputParams;
    type Output = OutputResult;
}
impl Method for Search {
    const NAME: &'static str = "terminal.search";
    type Params = SearchParams;
    type Output = SearchResult;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Window,
    #[default]
    Tab,
    Split,
}

/// Open a terminal next to `node` (a window or a terminal).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenParams {
    pub node: NodeId,
    #[serde(default)]
    pub place: Place,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Opened {
    pub node: NodeId,
}

/// Paste `text` (no key events; a newline runs nothing unless the app says so).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SendTextParams {
    pub node: NodeId,
    pub text: String,
}

/// Key events as `<modifier>-...-<key>` names: modifiers `ctrl`, `alt`,
/// `shift`, `cmd`; keys such as `enter`, `tab`, `up`, `f5`, a letter, or
/// `minus` for `-`. For example `enter`, `ctrl-c`, `cmd-shift-t`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SendKeysParams {
    pub node: NodeId,
    pub keys: Vec<Name>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandsParams {
    pub node: NodeId,
    /// Newest first; at most [`MAX_ENTRIES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Only commands that finished with a non-zero exit code.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    /// Only commands started at or after this time (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
}

/// One command block, as the shell reports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub id: u64,
    pub command: String,
    pub directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub output_bytes: u64,
    /// When it started (Unix milliseconds), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandsResult {
    pub commands: Vec<Command>,
    pub more: bool,
}

/// Output of one command (or of the screen if `command` is absent), from
/// byte `start`, at most `max_bytes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputParams {
    pub node: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<u64>,
    #[serde(default)]
    pub start: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputResult {
    pub text: String,
    pub total_bytes: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchParams {
    pub node: NodeId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Match {
    pub command: Option<u64>,
    pub line: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub matches: Vec<Match>,
    pub more: bool,
}
