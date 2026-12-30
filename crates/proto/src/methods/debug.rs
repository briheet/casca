//! `debug.*`: bounded, read-only answers about what happened, which the core
//! keeps up to date as events are written. List-shaped results can be asked
//! for as compact text (`"format": "text"`), rendered here so that every
//! client shows the same thing.

use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};

use super::Method;
use crate::event::Event;
use crate::name::Name;
use crate::text::{Escaped, EventLine, Utc};

#[derive(Debug)]
pub struct Problems;
#[derive(Debug)]
pub struct Trace;
#[derive(Debug)]
pub struct Payload;
#[derive(Debug)]
pub struct Search;

impl Method for Problems {
    const NAME: &'static str = "debug.problems";
    type Params = ProblemsParams;
    type Output = Rendered<ProblemsResult>;
}

impl Method for Trace {
    const NAME: &'static str = "debug.trace";
    type Params = TraceParams;
    type Output = Rendered<TraceResult>;
}

impl Method for Payload {
    const NAME: &'static str = "debug.payload";
    type Params = PayloadParams;
    type Output = PayloadResult;
}

impl Method for Search {
    const NAME: &'static str = "debug.search";
    type Params = SearchParams;
    type Output = Rendered<SearchResult>;
}

/// How a result is sent: as data, or as the text of its `Display`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Json,
    Text,
}

/// A result as data, or rendered as text when the params said
/// `"format": "text"`. On the wire the text form is `{"text": "..."}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Rendered<T> {
    Text { text: String },
    Data(T),
}

impl<T: Display> Rendered<T> {
    pub fn new(result: T, format: Format) -> Self {
        match format {
            Format::Json => Rendered::Data(result),
            Format::Text => Rendered::Text {
                text: result.to_string(),
            },
        }
    }
}

/// Either form as text: the text form as sent, the data form rendered here.
impl<T: Display> Display for Rendered<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rendered::Text { text } => f.write_str(text),
            Rendered::Data(result) => result.fmt(f),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProblemsParams {
    /// Only problems last seen after this time (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    #[serde(default)]
    pub format: Format,
}

/// One entry of the problem list: every occurrence of the same problem
/// updates it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    pub kind: String,
    pub summary: String,
    pub count: u64,
    pub first_ms: i64,
    pub last_ms: i64,
    /// The trace and the event of the latest occurrence.
    pub trace_id: String,
    pub event_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProblemsResult {
    /// Most recently seen first.
    pub problems: Vec<Problem>,
    /// Older entries were left out.
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceParams {
    /// A trace id, or a prefix of exactly one.
    pub id: Name,
    #[serde(default)]
    pub format: Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TraceStatus {
    /// A routed call in the trace has not been answered yet.
    Running,
    Ok,
    /// An event of the trace reported a failure.
    Failed,
}

/// What the core keeps per trace as its events are written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rollup {
    pub trace_id: String,
    pub status: TraceStatus,
    pub start_ms: i64,
    pub duration_ms: i64,
    pub events: u64,
    /// The first event that reported a failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_error: Option<i64>,
}

/// An event in tree order, `depth` levels below a root of the trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub depth: usize,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceResult {
    /// `None` for an unknown trace.
    pub rollup: Option<Rollup>,
    /// The first events of the trace, each after its parent.
    pub nodes: Vec<Node>,
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PayloadParams {
    /// An event's `payload_hash`.
    pub hash: Name,
    /// A JSON pointer into the payload (RFC 6901), for example `/windows/0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PayloadResult {
    /// Bytes of the selected value as compact JSON.
    pub size: usize,
    /// That JSON, cut at the limit and then ending in a marker that says so.
    pub json: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchParams {
    /// Words; an event matches when its kind, actor or summary has a word
    /// starting with each of them.
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub format: Format,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    /// The newest matches first.
    pub events: Vec<Event>,
    pub more: bool,
}

/// How the text forms show a date.
const DATE: &str = "%Y-%m-%d %H:%M:%S";

impl Display for Rollup {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let status = match self.status {
            TraceStatus::Running => "running",
            TraceStatus::Ok => "ok",
            TraceStatus::Failed => "failed",
        };
        write!(
            f,
            "trace {} {status} {} events {}ms from {} UTC",
            Escaped(&self.trace_id),
            self.events,
            self.duration_ms,
            Utc(self.start_ms, DATE)
        )?;
        match self.first_error {
            Some(id) => write!(f, " first error #{id}"),
            None => Ok(()),
        }
    }
}

impl Display for ProblemsResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.problems.is_empty() {
            return f.write_str("no problems");
        }
        write!(
            f,
            "last seen (UTC)      count kind                trace        event summary"
        )?;
        for p in &self.problems {
            write!(
                f,
                "\n{} {:>5} {:<19} {:<12} {:>5} {}",
                Utc(p.last_ms, DATE),
                p.count,
                p.kind,
                p.trace_id,
                p.event_id,
                Escaped(&p.summary)
            )?;
        }
        if self.more {
            f.write_str("\n(older problems left out; pass since_ms)")?;
        }
        Ok(())
    }
}

impl Display for TraceResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match (&self.rollup, self.nodes.first()) {
            (Some(rollup), _) => write!(f, "{rollup}")?,
            (None, Some(node)) => write!(f, "trace {} (no rollup)", Escaped(&node.event.trace_id))?,
            (None, None) => return f.write_str("no such trace"),
        }
        let start = self.rollup.as_ref().map_or_else(
            || self.nodes.first().map_or(0, |n| n.event.ts_ms),
            |r| r.start_ms,
        );
        for node in &self.nodes {
            let ms = node.event.ts_ms.saturating_sub(start);
            write!(
                f,
                "\n{:indent$}+{ms}ms {}",
                "",
                EventLine(&node.event),
                indent = 2 * node.depth
            )?;
        }
        if self.more {
            f.write_str("\n(later events left out; event.query with trace_id has them all)")?;
        }
        Ok(())
    }
}

impl Display for SearchResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.events.is_empty() {
            return f.write_str("no matches");
        }
        for (i, e) in self.events.iter().enumerate() {
            let newline = if i == 0 { "" } else { "\n" };
            write!(f, "{newline}{}", EventLine(e))?;
        }
        if self.more {
            f.write_str("\n(older matches left out)")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A newline inside a field cannot start a line of the text form.
    #[test]
    fn fields_cannot_forge_lines_of_the_text_form() {
        let forged = "x\n2026-12-30 10:00:00     1 storage.error       aaaaaaaaaaaa     1 fake";
        let result = ProblemsResult {
            problems: vec![Problem {
                kind: "call.failed".into(),
                summary: forged.into(),
                count: 1,
                first_ms: 0,
                last_ms: 0,
                trace_id: "t".into(),
                event_id: 1,
            }],
            more: false,
        };
        assert_eq!(result.to_string().lines().count(), 2, "{result}");
    }

    #[test]
    fn text_form_is_its_own_shape_on_the_wire() {
        let data = SearchResult {
            events: vec![],
            more: false,
        };
        let text: Rendered<SearchResult> = Rendered::new(data.clone(), Format::Text);
        let wire = serde_json::to_value(&text).unwrap();
        assert_eq!(wire, serde_json::json!({"text": "no matches"}));
        assert_eq!(
            serde_json::from_value::<Rendered<SearchResult>>(wire).unwrap(),
            text
        );
        let wire = serde_json::to_value(Rendered::new(data.clone(), Format::Json)).unwrap();
        assert_eq!(
            serde_json::from_value::<Rendered<SearchResult>>(wire).unwrap(),
            Rendered::Data(data)
        );
    }
}
