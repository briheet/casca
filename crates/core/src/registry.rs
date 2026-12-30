//! Connected clients: their identity, capabilities and outbox. Owns client
//! ids and capability lookup. Must not know about pending calls, the event
//! log or the wire format.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use casca_proto::methods::hello::HelloParams;
use casca_proto::{ClientInfo, ClientKind};

use crate::outbox::Outbox;

/// Most event subscriptions one connection may hold. Each one is a task and
/// a live-channel receiver.
pub(crate) const MAX_SUBSCRIPTIONS: usize = 16;

pub(crate) struct Registry(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    next_id: u64,
    /// Namespaces served by the core itself.
    reserved: Vec<&'static str>,
    /// Ordered by id so that provider lookup picks the lowest id.
    clients: BTreeMap<u64, Entry>,
}

struct Entry {
    info: ClientInfo,
    /// `info.actor()`, kept so that every emit does not format it.
    actor: String,
    out: Outbox,
    /// Whether the client's connection was (and so its disconnection will be) logged.
    announced: bool,
    subscriptions: usize,
}

/// Outcome of a `hello`.
pub(crate) enum Claim {
    /// Applied; the info is present when the connection should be announced.
    Accepted(Option<ClientInfo>),
    /// Refused: `holder` (a client's actor name, or `core`) has the capability.
    Taken { capability: String, holder: String },
}

/// Outcome of looking up who serves `<capability>.<name>`.
pub(crate) enum Provider {
    Found(ClientInfo),
    /// The capability's provider lists its methods and `<name>` is not one.
    MethodNotServed,
    None,
}

impl Registry {
    pub(crate) fn new(reserved: Vec<&'static str>) -> Self {
        Registry(Mutex::new(Inner {
            reserved,
            ..Inner::default()
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0
            .lock()
            .expect("registry mutex poisoned: a thread panicked while holding it")
    }

    /// Register a connection; it is `anon` until it says `hello`.
    pub(crate) fn add(&self, out: Outbox) -> u64 {
        let mut inner = self.lock();
        inner.next_id += 1;
        let id = inner.next_id;
        let info = ClientInfo {
            id,
            name: "anon".into(),
            kind: ClientKind::default(),
            version: String::new(),
            capabilities: vec![],
        };
        inner.clients.insert(
            id,
            Entry {
                actor: info.actor(),
                info,
                out,
                announced: false,
                subscriptions: 0,
            },
        );
        id
    }

    /// Forget a connection. Returns the client's info, and whether its
    /// connection had been announced.
    pub(crate) fn remove(&self, id: u64) -> Option<(ClientInfo, bool)> {
        let entry = self.lock().clients.remove(&id)?;
        Some((entry.info, entry.announced))
    }

    /// Apply a `hello`. A capability that another connected client already
    /// provides, or that names a namespace of the core, is refused and the
    /// client's entry is left unchanged. On success, carries the info when
    /// the connection should be announced: once per client, and never for
    /// CLI connections, which are short-lived and would drown the log.
    pub(crate) fn identify(&self, id: u64, hello: HelloParams) -> Claim {
        let mut inner = self.lock();
        for capability in &hello.capabilities {
            let holder = if inner.reserved.contains(&capability.name.as_str()) {
                Some("core".to_string())
            } else {
                let holds = |c: &&Entry| {
                    c.info
                        .capabilities
                        .iter()
                        .any(|held| held.name == capability.name)
                };
                inner
                    .clients
                    .values()
                    .filter(|c| c.info.id != id)
                    .find(holds)
                    .map(|c| c.info.actor())
            };
            if let Some(holder) = holder {
                return Claim::Taken {
                    capability: capability.name.to_string(),
                    holder,
                };
            }
        }
        let Some(entry) = inner.clients.get_mut(&id) else {
            return Claim::Accepted(None);
        };
        entry.info = ClientInfo {
            id,
            name: hello.name,
            kind: hello.kind,
            version: hello.version,
            capabilities: hello.capabilities,
        };
        entry.actor = entry.info.actor();
        let announce = !entry.announced && entry.info.kind != ClientKind::Cli;
        entry.announced |= announce;
        Claim::Accepted(announce.then(|| entry.info.clone()))
    }

    /// Count one more event subscription for the client; `false` when it
    /// already has [`MAX_SUBSCRIPTIONS`]. A subscription lasts as long as the
    /// connection, so the count never goes down.
    pub(crate) fn add_subscription(&self, id: u64) -> bool {
        let mut inner = self.lock();
        let Some(entry) = inner.clients.get_mut(&id) else {
            return false;
        };
        let allowed = entry.subscriptions < MAX_SUBSCRIPTIONS;
        entry.subscriptions += usize::from(allowed);
        allowed
    }

    pub(crate) fn actor(&self, id: u64) -> String {
        self.lock()
            .clients
            .get(&id)
            .map(|c| c.actor.clone())
            .unwrap_or_default()
    }

    pub(crate) fn outbox(&self, id: u64) -> Option<Outbox> {
        self.lock().clients.get(&id).map(|c| c.out.clone())
    }

    pub(crate) fn clients(&self) -> Vec<ClientInfo> {
        self.lock()
            .clients
            .values()
            .map(|c| c.info.clone())
            .collect()
    }

    /// The lowest-id client that registered `capability`, if it serves
    /// `name`; and the caller's actor name, read under the same lock.
    pub(crate) fn provider(&self, caller: u64, capability: &str, name: &str) -> (Provider, String) {
        let inner = self.lock();
        let found = inner.clients.values().find_map(|c| {
            c.info
                .capabilities
                .iter()
                .find(|cap| cap.name == capability)
                .map(|cap| (c, cap))
        });
        let provider = match found {
            None => Provider::None,
            Some((_, cap)) if !cap.methods.is_empty() && !cap.methods.iter().any(|m| m == name) => {
                Provider::MethodNotServed
            }
            Some((client, _)) => Provider::Found(client.info.clone()),
        };
        let caller = inner
            .clients
            .get(&caller)
            .map(|c| c.info.actor())
            .unwrap_or_default();
        (provider, caller)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use casca_proto::Capability;

    fn hello(name: &str, kind: ClientKind, capability: &str, methods: &[&str]) -> HelloParams {
        let methods = methods
            .iter()
            .map(|m| casca_proto::Name::new(*m).unwrap())
            .collect();
        HelloParams {
            name: casca_proto::Name::new(name).unwrap(),
            kind,
            version: "1".into(),
            capabilities: vec![Capability {
                name: casca_proto::Name::new(capability).unwrap(),
                methods,
                events: vec![],
            }],
        }
    }

    #[test]
    fn provider_lookup_respects_the_method_list() {
        let registry = Registry::new(vec!["event"]);
        let caller = registry.add(Outbox::channel().0);
        let any = registry.add(Outbox::channel().0);
        let strict = registry.add(Outbox::channel().0);
        registry.identify(any, hello("any", ClientKind::Adapter, "window", &[]));
        registry.identify(
            strict,
            hello("strict", ClientKind::Adapter, "audio", &["play"]),
        );
        let found = registry.provider(caller, "window", "close");
        assert!(
            matches!(found, (Provider::Found(info), actor) if info.id == any && actor == "anon#1")
        );
        assert!(
            matches!(registry.provider(caller, "audio", "play").0, Provider::Found(info) if info.name == "strict")
        );
        assert!(matches!(
            registry.provider(caller, "audio", "stop").0,
            Provider::MethodNotServed
        ));
        assert!(matches!(
            registry.provider(caller, "display", "list").0,
            Provider::None
        ));
    }

    /// SEC-10: a capability belongs to the first connected client that
    /// claimed it, and the core's namespaces belong to the core.
    #[test]
    fn taken_and_reserved_capabilities_are_refused() {
        let registry = Registry::new(vec!["event"]);
        let first = registry.add(Outbox::channel().0);
        let second = registry.add(Outbox::channel().0);
        registry.identify(first, hello("wm", ClientKind::Adapter, "window", &[]));
        let claim = registry.identify(second, hello("evil", ClientKind::Adapter, "window", &[]));
        assert!(
            matches!(claim, Claim::Taken { capability, holder } if capability == "window" && holder == "wm#1")
        );
        // The refused hello changed nothing.
        assert_eq!(registry.actor(second), "anon#2");
        let claim = registry.identify(second, hello("evil", ClientKind::Adapter, "event", &[]));
        assert!(matches!(claim, Claim::Taken { holder, .. } if holder == "core"));
        // Once the holder is gone the capability is free again.
        registry.remove(first);
        assert!(matches!(
            registry.identify(second, hello("wm2", ClientKind::Adapter, "window", &[])),
            Claim::Accepted(_)
        ));
    }

    #[test]
    fn announces_once_and_never_for_cli() {
        let registry = Registry::new(vec!["event"]);
        let adapter = registry.add(Outbox::channel().0);
        let cli = registry.add(Outbox::channel().0);
        assert_eq!(registry.actor(adapter), "anon#1");
        let announced = |claim| matches!(claim, Claim::Accepted(Some(_)));
        assert!(announced(registry.identify(
            adapter,
            hello("wm", ClientKind::Adapter, "window", &[])
        )));
        // The same client may say hello again and keep its capability.
        let again = registry.identify(adapter, hello("wm2", ClientKind::Adapter, "window", &[]));
        assert!(matches!(again, Claim::Accepted(None)));
        assert!(!announced(
            registry.identify(cli, hello("casca", ClientKind::Cli, "x", &[]))
        ));
        assert_eq!(registry.clients().len(), 2);
        let (adapter_info, announced) = registry.remove(adapter).unwrap();
        assert_eq!((adapter_info.actor().as_str(), announced), ("wm2#1", true));
        assert!(!registry.remove(cli).unwrap().1);
        assert!(registry.outbox(adapter).is_none());
    }
}
