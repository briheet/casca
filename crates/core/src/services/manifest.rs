//! `manifest.*`: the manifests the registry holds, and reloading them from
//! `<home>/manifests/`. Every load is logged as `manifest.loaded`, with a
//! `manifest.rejected` problem per file not loaded. Must not know what a
//! manifest grants.

use std::path::PathBuf;
use std::sync::Arc;

use casca_proto::methods::Method;
use casca_proto::methods::manifest::{List, ManifestsResult, Reload};
use casca_proto::{Name, RpcError};
use serde_json::Value;

use super::{BoxFuture, Caller, Reply, Service};
use crate::log::EventLog;
use crate::manifests::Manifests;
use crate::problem::{Problem, ProblemKind};
use crate::registry::Registry;
use crate::store::{CORE_ACTOR, NewEvent};

pub(crate) const NAMESPACE: &str = "manifest";

pub(crate) struct ManifestService {
    pub(crate) log: Arc<EventLog>,
    pub(crate) registry: Arc<Registry>,
    /// `None` for a core without a home.
    pub(crate) dir: Option<PathBuf>,
}

impl Service for ManifestService {
    fn namespace(&self) -> &'static str {
        NAMESPACE
    }

    fn call<'a>(
        &'a self,
        _caller: &'a Caller,
        method: &'a str,
        _params: Option<Value>,
    ) -> BoxFuture<'a, Result<Reply, RpcError>> {
        Box::pin(async move {
            match method {
                List::NAME => Reply::of::<List>(Self::result(&self.registry.manifests())),
                Reload::NAME => {
                    let loaded = match &self.dir {
                        // Reads a few small files: a rare, person-started call.
                        Some(dir) => Manifests::load(dir),
                        None => Manifests::default(),
                    };
                    self.registry.set_manifests(loaded.clone());
                    for event in Self::events(&loaded, "reload") {
                        self.log.record(event).await;
                    }
                    Reply::of::<Reload>(Self::result(&loaded))
                }
                _ => Err(RpcError::method_not_found(method)),
            }
        })
    }
}

impl ManifestService {
    fn result(manifests: &Manifests) -> ManifestsResult {
        ManifestsResult {
            manifests: manifests.loaded.iter().map(|m| (**m).clone()).collect(),
            rejected: manifests.rejected.clone(),
        }
    }

    /// `manifest.loaded`, and a problem event per rejected file. `when` is
    /// `start` or `reload`.
    pub(crate) fn events(manifests: &Manifests, when: &str) -> Vec<NewEvent> {
        let names: Vec<&str> = manifests.loaded.iter().map(|m| m.name.as_str()).collect();
        let summary = format!(
            "{when}: {} manifests [{}], {} rejected",
            names.len(),
            names.join(","),
            manifests.rejected.len()
        );
        let mut events = vec![NewEvent::new(CORE_ACTOR, "manifest.loaded", summary)];
        for why in &manifests.rejected {
            let file = why.split(':').next().unwrap_or_default();
            let problem = Problem::new(
                ProblemKind::ManifestRejected,
                Name::new(file).map_or_else(|_odd| "file".to_string(), String::from),
                format!("manifest {why}"),
            );
            events.push(NewEvent {
                problem: Some(problem),
                ..NewEvent::new(CORE_ACTOR, "manifest.rejected", format!("manifest {why}"))
            });
        }
        events
    }
}
