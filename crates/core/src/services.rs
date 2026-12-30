//! The seam for in-process providers: a `Service` serves one method
//! namespace from inside the core. Owns the trait and what a service is
//! handed and returns. Must not know how calls reach a service (the router)
//! or how replies are written (the connection).

use std::future::Future;
use std::pin::Pin;

use casca_proto::RpcError;
use casca_proto::methods::Method;
use serde_json::Value;

use crate::outbox::Outbox;

pub(crate) mod debug;
pub(crate) mod event;
pub(crate) mod manifest;
pub(crate) mod node;
pub(crate) mod session;

/// The connection a call came from.
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    pub(crate) id: u64,
    pub(crate) out: Outbox,
}

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Work that continues after the reply has been queued, for as long as the
/// caller stays connected (for example streaming notifications).
pub(crate) type FollowUp = BoxFuture<'static, ()>;

pub(crate) struct Reply {
    pub(crate) result: Value,
    pub(crate) follow_up: Option<FollowUp>,
}

/// An in-process provider of one method namespace. Implemented by the event
/// and session services today; notification, terminal and knowledge
/// components are the planned others (docs/idea.md).
pub(crate) trait Service: Send + Sync {
    /// The part of the method name before the first `.`; `""` for methods
    /// without one.
    fn namespace(&self) -> &'static str;

    /// Serve `method` (the full name). It may await: calls of one connection
    /// run one at a time, in arrival order, off that connection's read loop.
    /// Work that outlives the reply goes in `Reply::follow_up`.
    fn call<'a>(
        &'a self,
        caller: &'a Caller,
        method: &'a str,
        params: Option<Value>,
    ) -> BoxFuture<'a, Result<Reply, RpcError>>;
}

impl Reply {
    /// The reply to `M` carrying `output`, with no follow-up.
    pub(crate) fn of<M: Method>(output: M::Output) -> Result<Reply, RpcError> {
        let result = serde_json::to_value(output).map_err(internal)?;
        Ok(Reply {
            result,
            follow_up: None,
        })
    }
}

impl Reply {
    /// This reply if its JSON is at most `max` bytes, else `LIMIT_EXCEEDED`:
    /// the guarantee behind a result's byte cap (LOG-6).
    pub(crate) fn within(self, max: usize) -> Result<Reply, RpcError> {
        let bytes = serde_json::to_vec(&self.result).map_err(internal)?.len();
        if bytes > max {
            let message = format!("result of {bytes} bytes is over the {max}-byte cap");
            return Err(RpcError::new(casca_proto::codes::LIMIT_EXCEEDED, message));
        }
        Ok(self)
    }
}

/// An internal failure: the detail goes to the diagnostic log, and the peer
/// gets a fixed text (SEC-7).
///
/// A free function: it is the conversion from any failure into `RpcError`,
/// but `From` cannot be implemented here (both types are foreign), and
/// `RpcError` itself must not log (`casca-proto` does no I/O).
pub(crate) fn internal(e: impl std::fmt::Display) -> RpcError {
    tracing::error!(error = %e, "internal error while serving a call");
    RpcError::internal()
}
