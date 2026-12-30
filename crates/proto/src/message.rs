//! The envelope: the three JSON-RPC message kinds, their JSON encoding and
//! decoding, and the error object and codes a response can carry. Must not
//! know about any particular method, its params, or how lines are read.
//!
//! Hot path: the protocol codec (framing and JSON)

use serde::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::error::Category;

use crate::name::{MAX_NAME_BYTES, Name};

/// Longest decoding error sent back. The decoder's message can quote the
/// input, which may be a whole line.
const MAX_DECODE_ERROR_CHARS: usize = 200;

pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// No connected client registered the capability.
    pub const NO_PROVIDER: i64 = -32001;
    /// The provider disconnected while the call was pending.
    pub const PROVIDER_GONE: i64 = -32002;
    /// The provider did not answer a routed call within the core's deadline.
    pub const CALL_TIMEOUT: i64 = -32003;
    /// A per-connection or daemon-wide limit was reached.
    pub const LIMIT_EXCEEDED: i64 = -32004;
    /// A `hello` claimed a capability that another client or the core provides.
    pub const CAPABILITY_TAKEN: i64 = -32005;
    /// The node is not in the tree now (gone, or never published): list
    /// the tree again.
    pub const NO_NODE: i64 = -32006;
    /// The caller's standing does not allow this: an agent setting a
    /// budget or deciding an approval, a call outside what it may see.
    pub const NOT_ALLOWED: i64 = -32007;
    /// An `outward` call was denied, or not approved before its hold deadline.
    pub const DENIED: i64 = -32008;
    /// The task has ended (result, cancel, budget); stop working on it.
    pub const TASK_ENDED: i64 = -32009;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// `-32602`; `detail` says what is wrong with the params.
    pub fn invalid_params(detail: impl std::fmt::Display) -> Self {
        Self::new(codes::INVALID_PARAMS, format!("invalid params: {detail}"))
    }

    /// `-32601` for the full method name.
    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            codes::METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )
    }

    /// `-32006` for a node id.
    pub fn no_node(node: impl std::fmt::Display) -> Self {
        Self::new(
            codes::NO_NODE,
            format!("no node {node}; list the tree again"),
        )
    }

    /// `-32007`: what the caller may not do.
    pub fn not_allowed(what: impl std::fmt::Display) -> Self {
        Self::new(codes::NOT_ALLOWED, format!("not allowed: {what}"))
    }

    /// `-32603` with a fixed text: the cause must not reach the peer (SEC-7).
    pub fn internal() -> Self {
        Self::new(codes::INTERNAL_ERROR, "internal error")
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

/// One line on the wire. Ids are kept as raw JSON so the core can echo
/// whatever id type a caller chose.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Request {
        id: Value,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Response {
        id: Value,
        result: Result<Value, RpcError>,
    },
}

/// The JSON object of any message kind, as read. `id` and `result` keep an
/// explicit `null` (`Some(Null)`) apart from an absent field.
#[derive(Deserialize)]
struct Decoded {
    #[serde(default, deserialize_with = "Decoded::present")]
    id: Option<Value>,
    method: Option<String>,
    params: Option<Value>,
    #[serde(default, deserialize_with = "Decoded::present")]
    result: Option<Value>,
    error: Option<RpcError>,
}

impl Decoded {
    /// Field decoder that keeps an explicit `null` as `Some(Null)`.
    fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
        Value::deserialize(deserializer).map(Some)
    }
}

/// The JSON object of any message kind, as written, borrowing its parts.
/// Fields are in alphabetical order, the order `serde_json` gives a map.
#[derive(Serialize)]
struct Encoded<'a, P: Serialize> {
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a RpcError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a Value>,
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<&'a P>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a Value>,
}

impl<P: Serialize> Encoded<'_, P> {
    fn write(&self, out: &mut Vec<u8>) {
        serde_json::to_writer(&mut *out, self)
            .expect("a message has string keys and is written to memory, so it always serialises");
        out.push(b'\n');
    }
}

impl Message {
    /// Parse one line. The error is ready to send back: `PARSE_ERROR` for bad
    /// JSON, `INVALID_REQUEST` for JSON that is not a valid message.
    ///
    /// Method names must be [`Name`]s, and ids numbers or strings of at most
    /// [`MAX_NAME_BYTES`]: both are stored while a call is pending and
    /// repeated in events and replies.
    pub fn parse(line: &[u8]) -> Result<Message, RpcError> {
        let invalid = |m: &str| RpcError::new(codes::INVALID_REQUEST, m);
        let decoded: Decoded = serde_json::from_slice(line).map_err(|e| {
            let (code, what) = match e.classify() {
                Category::Data => (codes::INVALID_REQUEST, "invalid message"),
                Category::Syntax | Category::Eof | Category::Io => {
                    (codes::PARSE_ERROR, "parse error")
                }
            };
            let detail: String = e.to_string().chars().take(MAX_DECODE_ERROR_CHARS).collect();
            RpcError::new(code, format!("{what}: {detail}"))
        })?;
        let id_ok = decoded.id.as_ref().is_none_or(|id| match id {
            Value::Null | Value::Number(_) => true,
            Value::String(id) => id.len() <= MAX_NAME_BYTES,
            _ => false,
        });
        if !id_ok {
            return Err(invalid(
                "id must be a number or a string of at most 128 bytes",
            ));
        }
        let params = decoded.params.filter(|p| !p.is_null());
        if let Some(method) = decoded.method {
            if !Name::is_valid(&method) {
                return Err(invalid(
                    "method: names must be 1-128 characters of [A-Za-z0-9._-]",
                ));
            }
            // A null id is treated as absent: the message is a notification.
            return Ok(match decoded.id.filter(|id| !id.is_null()) {
                Some(id) => Message::Request { id, method, params },
                None => Message::Notification { method, params },
            });
        }
        let id = decoded
            .id
            .ok_or_else(|| invalid("message has neither method nor id"))?;
        match (decoded.error, decoded.result) {
            (Some(error), _) => Ok(Message::Response {
                id,
                result: Err(error),
            }),
            (None, Some(result)) => Ok(Message::Response {
                id,
                result: Ok(result),
            }),
            (None, None) => Err(invalid("response has neither result nor error")),
        }
    }

    /// Append this message to `out` as one line, including the newline. The
    /// parts are borrowed, and `out` can be reused across messages.
    pub fn encode(&self, out: &mut Vec<u8>) {
        let blank = Encoded::<Value> {
            error: None,
            id: None,
            jsonrpc: "2.0",
            method: None,
            params: None,
            result: None,
        };
        match self {
            Message::Request { id, method, params } => Encoded {
                id: Some(id),
                method: Some(method),
                params: params.as_ref(),
                ..blank
            },
            Message::Notification { method, params } => Encoded {
                method: Some(method),
                params: params.as_ref(),
                ..blank
            },
            Message::Response {
                id,
                result: Ok(result),
            } => Encoded {
                id: Some(id),
                result: Some(result),
                ..blank
            },
            Message::Response {
                id,
                result: Err(error),
            } => Encoded {
                id: Some(id),
                error: Some(error),
                ..blank
            },
        }
        .write(out);
    }

    /// Append a notification whose params are any serialisable value, without
    /// building a `Value` first.
    pub fn encode_notification<P: Serialize>(method: &str, params: &P, out: &mut Vec<u8>) {
        Encoded {
            error: None,
            id: None,
            jsonrpc: "2.0",
            method: Some(method),
            params: Some(params),
            result: None,
        }
        .write(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(message: &Message) -> Vec<u8> {
        let mut out = Vec::new();
        message.encode(&mut out);
        out
    }

    #[test]
    fn round_trips_each_kind() {
        let messages = [
            Message::Request {
                id: json!(7),
                method: "a.b".into(),
                params: Some(json!({"x": 1})),
            },
            Message::Notification {
                method: "event".into(),
                params: None,
            },
            Message::Response {
                id: json!("s"),
                result: Ok(json!(null)),
            },
            Message::Response {
                id: json!(1),
                result: Err(RpcError::new(codes::NO_PROVIDER, "none")),
            },
        ];
        for message in messages {
            let line = line(&message);
            assert_eq!(line.iter().filter(|&&b| b == b'\n').count(), 1);
            assert_eq!(line.last(), Some(&b'\n'));
            assert_eq!(Message::parse(&line).unwrap(), message);
        }
    }

    /// The bytes written are part of the contract with non-Rust clients.
    #[test]
    fn encoding_is_stable() {
        let request = Message::Request {
            id: json!(7),
            method: "a.b".into(),
            params: Some(json!({"x": 1})),
        };
        assert_eq!(
            line(&request),
            b"{\"id\":7,\"jsonrpc\":\"2.0\",\"method\":\"a.b\",\"params\":{\"x\":1}}\n"
        );
        let response = Message::Response {
            id: json!(null),
            result: Ok(json!(null)),
        };
        assert_eq!(
            line(&response),
            b"{\"id\":null,\"jsonrpc\":\"2.0\",\"result\":null}\n"
        );
        let mut typed = Vec::new();
        Message::encode_notification("event", &json!({"n": 1}), &mut typed);
        let untyped = Message::Notification {
            method: "event".into(),
            params: Some(json!({"n": 1})),
        };
        assert_eq!(typed, line(&untyped));
    }

    #[test]
    fn null_id_and_null_params_are_treated_as_absent_on_requests() {
        let parsed = Message::parse(br#"{"id":null,"method":"m","params":null}"#).unwrap();
        assert_eq!(
            parsed,
            Message::Notification {
                method: "m".into(),
                params: None
            }
        );
    }

    #[test]
    fn rejects_bad_input() {
        let code = |line: &str| Message::parse(line.as_bytes()).unwrap_err().code;
        assert_eq!(code("nope"), codes::PARSE_ERROR);
        assert_eq!(code("{\"id\":1"), codes::PARSE_ERROR);
        assert_eq!(code("\u{ff}"), codes::PARSE_ERROR);
        assert_eq!(code("[1]"), codes::INVALID_REQUEST);
        assert_eq!(code("{\"id\":1}"), codes::INVALID_REQUEST);
        assert_eq!(code("{\"method\":5}"), codes::INVALID_REQUEST);
        assert_eq!(code("{\"id\":1,\"error\":\"x\"}"), codes::INVALID_REQUEST);
        let long = "m".repeat(1 << 20);
        let huge =
            Message::parse(format!("{{\"id\":1,\"method\":\"{long}\"}}").as_bytes()).unwrap_err();
        assert_eq!(huge.code, codes::INVALID_REQUEST);
        assert!(huge.message.len() < 300);
        assert_eq!(
            code("{\"id\":1,\"method\":\"a\\nb\"}"),
            codes::INVALID_REQUEST
        );
        assert_eq!(
            code(&format!(
                "{{\"id\":\"{}\",\"method\":\"m\"}}",
                "i".repeat(129)
            )),
            codes::INVALID_REQUEST
        );
        assert_eq!(
            code("{\"id\":[1],\"method\":\"m\"}"),
            codes::INVALID_REQUEST
        );
        let quoted =
            Message::parse(format!("{{\"method\":{{\"x\":\"{long}\"}}}}").as_bytes()).unwrap_err();
        assert!(
            quoted.message.chars().count() <= MAX_DECODE_ERROR_CHARS + 20,
            "{}",
            quoted.message.len()
        );
    }
}
