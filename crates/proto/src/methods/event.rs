//! `event.*`: appending to, reading and following the event log.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Method;
use crate::event::{Event, Filter};
use crate::name::Name;

/// Notification the core sends to subscribers; params = [`Event`].
pub const EVENT_NOTIFICATION: &str = "event";

#[derive(Debug)]
pub struct Emit;
#[derive(Debug)]
pub struct Subscribe;
#[derive(Debug)]
pub struct Query;
#[derive(Debug)]
pub struct Get;

impl Method for Emit {
    const NAME: &'static str = "event.emit";
    type Params = EmitParams;
    type Output = EmitResult;
}

impl Method for Subscribe {
    const NAME: &'static str = "event.subscribe";
    type Params = SubscribeParams;
    type Output = SubscribeResult;
}

impl Method for Query {
    const NAME: &'static str = "event.query";
    type Params = QueryParams;
    type Output = QueryResult;
}

impl Method for Get {
    const NAME: &'static str = "event.get";
    type Params = GetParams;
    type Output = GetResult;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmitParams {
    pub kind: Name,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmitResult {
    pub id: i64,
    pub trace_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SubscribeParams {
    #[serde(default)]
    pub filter: Filter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubscribeResult {
    pub replayed: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueryParams {
    #[serde(default)]
    pub filter: Filter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub last: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryResult {
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GetParams {
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GetResult {
    pub event: Event,
    pub payload: Option<Value>,
}
