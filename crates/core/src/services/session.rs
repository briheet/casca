//! The un-namespaced methods `hello` and `status`: who a client is and what
//! the core looks like. Must not know about routing or sockets.

use std::sync::Arc;
use std::time::Instant;

use casca_proto::methods::Method;
use casca_proto::methods::hello::{Hello, HelloResult};
use casca_proto::methods::status::{Build, Status, StatusResult};
use casca_proto::{PROTOCOL_VERSION, RpcError, codes};
use serde_json::Value;

use super::{BoxFuture, Caller, Reply, Service, internal};
use crate::log::EventLog;
use crate::problem::{Problem, ProblemKind};
use crate::registry::{Claim, Registry};
use crate::store::NewEvent;

pub(crate) struct SessionService {
    pub(crate) log: Arc<EventLog>,
    pub(crate) registry: Arc<Registry>,
    pub(crate) started: Instant,
    pub(crate) build: Build,
}

impl Service for SessionService {
    fn namespace(&self) -> &'static str {
        ""
    }

    fn call<'a>(
        &'a self,
        caller: &'a Caller,
        method: &'a str,
        params: Option<Value>,
    ) -> BoxFuture<'a, Result<Reply, RpcError>> {
        Box::pin(async move {
            match method {
                Hello::NAME => self.hello(caller, params).await,
                Status::NAME => Reply::of::<Status>(StatusResult {
                    protocol_version: PROTOCOL_VERSION,
                    uptime_ms: u64::try_from(self.started.elapsed().as_millis())
                        .unwrap_or(u64::MAX),
                    // Ids are dense, so the newest id is the count (`Store::head`).
                    event_count: self
                        .log
                        .read(|store| Ok(u64::try_from(store.head()?)?))
                        .await
                        .map_err(internal)?,
                    clients: self.registry.clients(),
                    build: Some(self.build.clone()),
                }),
                _ => Err(RpcError::method_not_found(method)),
            }
        })
    }
}

impl SessionService {
    async fn hello(&self, caller: &Caller, params: Option<Value>) -> Result<Reply, RpcError> {
        let hello = Hello::decode(params)?;
        hello.validate()?;
        let hello_name = hello.name.clone();
        match self.registry.identify(caller.id, hello) {
            Claim::Accepted(announce) => {
                if let Some(info) = announce {
                    let caps: Vec<&str> =
                        info.capabilities.iter().map(|c| c.name.as_str()).collect();
                    let summary = format!("{} {} [{}]", info.kind, info.version, caps.join(","));
                    self.log
                        .record(NewEvent::new(info.actor(), "client.connected", summary))
                        .await;
                }
                Reply::of::<Hello>(HelloResult {
                    protocol_version: PROTOCOL_VERSION,
                    client_id: caller.id,
                })
            }
            // SEC-10: the first provider of a capability keeps it.
            Claim::Taken { capability, holder } => {
                let actor = self.registry.actor(caller.id);
                let summary = format!("capability {capability} is held by {holder}");
                let problem = Problem::new(
                    ProblemKind::CapabilityRejected,
                    &capability,
                    format!(
                        "hello from {actor} ({hello_name}) claimed capability {capability}, held by {holder}"
                    ),
                );
                self.log
                    .record(NewEvent {
                        problem: Some(problem),
                        ..NewEvent::new(actor, "client.rejected", summary)
                    })
                    .await;
                Err(RpcError::new(
                    codes::CAPABILITY_TAKEN,
                    format!("capability `{capability}` is already provided by {holder}"),
                ))
            }
            Claim::Refused(why) => {
                let actor = self.registry.actor(caller.id);
                let problem = Problem::new(
                    ProblemKind::ParticipantRejected,
                    hello_name.as_str(),
                    format!("hello from {actor} as {hello_name} refused: {why}"),
                );
                self.log
                    .record(NewEvent {
                        problem: Some(problem),
                        ..NewEvent::new(actor, "client.rejected", why.clone())
                    })
                    .await;
                Err(RpcError::not_allowed(why))
            }
        }
    }
}
