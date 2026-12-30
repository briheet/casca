//! The built-in methods, one module per namespace. Each method is a unit
//! struct implementing [`Method`], which ties its wire name to its params and
//! result types. Must not know how a method is served.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::RpcError;
use crate::node::{Effect, Spec};

pub mod agent;
pub mod approval;
pub mod debug;
pub mod event;
pub mod gui;
pub mod hello;
pub mod manifest;
pub mod node;
pub mod runtime;
pub mod status;
pub mod task;
pub mod terminal;

/// A standard interface's methods and their effects (`Spec::METHODS`).
pub type Methods = &'static [(&'static str, Effect)];

/// The standard interfaces: name, version and every method with its
/// effect. A node may declare a subset; the effects here are the ones the
/// core applies, whatever a plugin declares.
pub const STANDARD: &[(&str, u32, Methods)] = &[
    (agent::V1::NAME, agent::V1::VERSION, agent::V1::METHODS),
    (gui::V1::NAME, gui::V1::VERSION, gui::V1::METHODS),
    (
        runtime::V1::NAME,
        runtime::V1::VERSION,
        runtime::V1::METHODS,
    ),
    (task::V1::NAME, task::V1::VERSION, task::V1::METHODS),
    (
        terminal::V1::NAME,
        terminal::V1::VERSION,
        terminal::V1::METHODS,
    ),
];

/// The methods of standard interface `name`, if it is one, with its version.
pub fn standard(name: &str) -> Option<(u32, Methods)> {
    STANDARD
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|&(_, version, methods)| (version, methods))
}

pub trait Method {
    const NAME: &'static str;
    type Params: Serialize + DeserializeOwned;
    type Output: Serialize + DeserializeOwned;

    /// Decode a request's params; absent params count as `{}`.
    fn decode(params: Option<Value>) -> Result<Self::Params, RpcError> {
        serde_json::from_value(params.unwrap_or_else(|| Value::Object(Default::default())))
            .map_err(RpcError::invalid_params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Capability, ClientKind, Filter, Message};
    use serde_json::json;
    use std::fmt::Debug;

    /// Params survive a trip through a request line under the method's name.
    fn round_trip<M: Method>(params: M::Params)
    where
        M::Params: PartialEq + Debug,
    {
        let request = Message::Request {
            id: json!(1),
            method: M::NAME.into(),
            params: Some(serde_json::to_value(&params).unwrap()),
        };
        let mut line = Vec::new();
        request.encode(&mut line);
        let Message::Request {
            method,
            params: wire,
            ..
        } = Message::parse(&line).unwrap()
        else {
            panic!("not a request");
        };
        assert_eq!(method, M::NAME);
        assert_eq!(
            serde_json::from_value::<M::Params>(wire.unwrap_or(json!({}))).unwrap(),
            params
        );
    }

    #[test]
    fn params_round_trip() {
        round_trip::<hello::Hello>(hello::HelloParams {
            name: "wm".into(),
            kind: ClientKind::Adapter,
            version: "1".into(),
            capabilities: vec![Capability {
                name: "window".into(),
                methods: vec!["list".into()],
                events: vec![],
            }],
        });
        round_trip::<event::Emit>(event::EmitParams {
            kind: "a.b".into(),
            summary: "s".into(),
            payload: Some(json!([1])),
            trace_id: None,
            parent_id: Some(3),
        });
        round_trip::<event::Subscribe>(event::SubscribeParams {
            filter: Filter::default(),
            since_id: Some(2),
            tail: None,
        });
        round_trip::<event::Query>(event::QueryParams {
            filter: Filter {
                kind_prefix: Some("a".into()),
                trace_id: None,
            },
            after_id: None,
            limit: Some(5),
            last: true,
        });
        round_trip::<event::Get>(event::GetParams { id: 9 });
    }

    #[test]
    fn hello_and_emit_reject_bad_names_and_oversize_lists() {
        let hello = |json: serde_json::Value| {
            serde_json::from_value::<hello::HelloParams>(json)
                .map_err(RpcError::invalid_params)
                .and_then(|h| h.validate())
        };
        assert!(hello(json!({"name": "wm", "kind": "adapter", "capabilities": [{"name": "window", "methods": ["list"]}]})).is_ok());
        assert!(hello(json!({"name": "bad name"})).is_err());
        assert!(hello(json!({"name": "wm", "kind": "bad\u{1b}kind"})).is_err());
        assert!(hello(json!({"name": "wm", "version": "1\n2"})).is_err());
        assert!(hello(json!({"name": "wm", "capabilities": [{"name": "a.b"}]})).is_err());
        let many: Vec<_> = (0..=hello::MAX_CAPABILITIES)
            .map(|i| json!({"name": format!("c{i}")}))
            .collect();
        assert!(hello(json!({"name": "wm", "capabilities": many})).is_err());
        let methods: Vec<_> = (0..=hello::MAX_CAPABILITY_ENTRIES)
            .map(|i| format!("m{i}"))
            .collect();
        assert!(
            hello(json!({"name": "wm", "capabilities": [{"name": "c", "methods": methods}]}))
                .is_err()
        );

        let emit =
            |params: serde_json::Value| serde_json::from_value::<event::EmitParams>(params).is_ok();
        assert!(emit(
            json!({"kind": "window.focused", "trace_id": "feedfacecafe"})
        ));
        assert!(!emit(json!({"kind": ""})));
        assert!(!emit(json!({"kind": "has space"})));
        assert!(!emit(json!({"kind": "k", "trace_id": "bad\ntrace"})));
        assert!(!emit(json!({"kind": "k", "trace_id": "t".repeat(400_000)})));
    }

    #[test]
    fn optional_params_default_when_absent() {
        assert_eq!(
            serde_json::from_value::<event::QueryParams>(json!({})).unwrap(),
            event::QueryParams::default()
        );
        let hello: hello::HelloParams = serde_json::from_value(json!({"name": "x"})).unwrap();
        assert_eq!(hello.kind, ClientKind::Other("unknown".into()));
    }
}
