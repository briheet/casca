//! Trace context: the `_meta` object a request's params may carry.
//! Must not know how trace ids are generated or logged.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::message::RpcError;
use crate::name::Name;

/// Key under which trace context travels inside a request's params.
pub const META_KEY: &str = "_meta";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<i64>,
}

impl Meta {
    /// The trace context in `params`; empty if absent. A malformed one,
    /// or a trace id that is not a [`Name`], is invalid params.
    pub fn from_params(params: &Map<String, Value>) -> Result<Meta, RpcError> {
        match params.get(META_KEY) {
            None | Some(Value::Null) => Ok(Meta::default()),
            Some(meta) => {
                Meta::deserialize(meta).map_err(|e| RpcError::invalid_params(format!("_meta: {e}")))
            }
        }
    }

    /// Set (replace) the trace context in `params`.
    pub fn write_to(&self, params: &mut Map<String, Value>) {
        let value = serde_json::to_value(self).expect("Meta serializes to JSON");
        params.insert(META_KEY.into(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_and_replaces_meta() {
        let Value::Object(mut params) =
            json!({"x": 1, "_meta": {"trace_id": "abc", "parent_id": 4}})
        else {
            unreachable!()
        };
        let meta = Meta::from_params(&params).unwrap();
        assert_eq!(
            meta,
            Meta {
                trace_id: Some(Name::new("abc").unwrap()),
                parent_id: Some(4)
            }
        );
        Meta {
            trace_id: Some(Name::new("def").unwrap()),
            parent_id: Some(9),
        }
        .write_to(&mut params);
        assert_eq!(
            Value::Object(params),
            json!({"x": 1, "_meta": {"trace_id": "def", "parent_id": 9}})
        );
        for bad in [
            json!({"_meta": "nope"}),
            json!({"_meta": {"trace_id": "a\nfake line"}}),
        ] {
            let Value::Object(bad) = bad else {
                unreachable!()
            };
            assert!(Meta::from_params(&bad).is_err());
        }
    }
}
