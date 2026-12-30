//! Connected clients: their identity, standing, capabilities, published
//! nodes and outbox. Owns client ids, capability lookup, node ownership,
//! the loaded manifests and what each participant may see. Must not know
//! about pending calls, tasks, the event log or the wire format.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use casca_proto::methods::agent::SELF_NODE;
use casca_proto::methods::hello::HelloParams;
use casca_proto::methods::node::{Changed, TreeParams, TreeResult};
use casca_proto::methods::task::TASK_PLUGIN;
use casca_proto::{
    ClientInfo, ClientKind, Effect, Manifest, ManifestKind, Name, Node, NodeId, RpcError, codes,
};

use crate::manifests::Manifests;
use crate::nodes::{Forest, Lookup, Published};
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
    manifests: Manifests,
}

/// What a participant may do, decided at `hello` from its kind and the
/// manifest its name matches (docs/agents.md). A manifest reload applies
/// to `hello`s after it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Standing {
    /// A CLI without a manifest.
    Person,
    /// Matched an operator manifest.
    Operator,
    /// Said kind `agent`. Without a manifest it owns nothing.
    Agent {
        manifest: Option<Arc<Manifest>>,
        /// Itself, what it owns and its grants: the participant ids whose
        /// nodes and events it may see.
        sees: Vec<Name>,
    },
    /// Matched a runtime manifest: its `runtime.failed` events are problems.
    Runtime,
    /// Anything else: plugins, adapters, not yet identified.
    Participant,
}

impl Standing {
    /// The person and the operator set budgets, decide approvals and may
    /// steer any task.
    pub(crate) fn steers(&self) -> bool {
        matches!(self, Standing::Person | Standing::Operator)
    }

    /// The participant ids this one may see; `None` for all.
    pub(crate) fn scope(&self) -> Option<&[Name]> {
        match self {
            Standing::Agent { sees, .. } => Some(sees),
            _ => None,
        }
    }

    fn owns(&self, plugin: &Name) -> bool {
        matches!(self, Standing::Agent { manifest: Some(m), .. } if m.owns.contains(plugin))
    }

    fn from_hello(
        hello: &HelloParams,
        manifest: Option<&Arc<Manifest>>,
    ) -> Result<Standing, String> {
        let Some(m) = manifest else {
            return Ok(match hello.kind {
                ClientKind::Cli => Standing::Person,
                ClientKind::Agent => Standing::Agent {
                    manifest: None,
                    sees: vec![hello.name.clone()],
                },
                _ => Standing::Participant,
            });
        };
        let kind = m.kind.client_kind();
        if hello.kind != kind {
            return Err(format!(
                "{} has a {} manifest: say hello with kind {kind}",
                m.name,
                m.kind.as_str()
            ));
        }
        Ok(match m.kind {
            ManifestKind::Operator => Standing::Operator,
            ManifestKind::Agent => {
                let mut sees = vec![m.name.clone()];
                sees.extend(m.owns.iter().chain(&m.grants).cloned());
                Standing::Agent {
                    manifest: Some(m.clone()),
                    sees,
                }
            }
            ManifestKind::Runtime => Standing::Runtime,
            ManifestKind::Plugin => Standing::Participant,
        })
    }
}

/// Finding the agent an ask goes to.
pub(crate) enum AgentLookup {
    Found(ClientInfo),
    /// No connected agent with that name, or none whose manifest owns it.
    Absent,
    /// Connected, but its `self` node does not declare `agent.ask`.
    NotAsking(ClientInfo),
}

struct Entry {
    info: ClientInfo,
    /// `info.actor()`, kept so that every emit does not format it.
    actor: String,
    out: Outbox,
    /// Whether the client's connection was (and so its disconnection will be) logged.
    announced: bool,
    subscriptions: usize,
    /// The client's node tree, if it is a plugin that published one.
    published: Option<Published>,
    standing: Standing,
    /// Whether its name matched a manifest: one connection per manifest.
    manifested: bool,
}

/// Outcome of a `hello`.
pub(crate) enum Claim {
    /// Applied; the info is present when the connection should be announced.
    Accepted(Option<ClientInfo>),
    /// Refused: `holder` (a client's actor name, or `core`) has the capability.
    Taken { capability: String, holder: String },
    /// Refused by its manifest: wrong kind, or already connected.
    Refused(String),
}

/// Outcome of looking up who serves `<capability>.<name>`.
pub(crate) enum Provider {
    /// With the method's declared effect, for a node-addressed call.
    Found(ClientInfo, Option<Effect>),
    /// The capability's provider lists its methods and `<name>` is not one.
    MethodNotServed,
    None,
    /// A node-addressed call named a node that is not in the tree.
    NoNode,
}

impl Inner {
    fn actor(&self, id: u64) -> String {
        self.clients
            .get(&id)
            .map(|c| c.actor.clone())
            .unwrap_or_default()
    }

    fn forest(&self) -> Forest<'_> {
        Forest(
            self.clients
                .iter()
                .filter_map(|(id, c)| Some((*id, c.published.as_ref()?)))
                .collect(),
        )
    }

    fn standing(&self, id: u64) -> Standing {
        self.clients
            .get(&id)
            .map_or(Standing::Participant, |c| c.standing.clone())
    }

    /// The lowest-id connected agent that passes `select`, if its `self`
    /// node declares `agent.ask`.
    fn agent(&self, select: impl Fn(&Entry) -> bool) -> AgentLookup {
        let Some(entry) = self
            .clients
            .values()
            .find(|c| c.info.kind == ClientKind::Agent && select(c))
        else {
            return AgentLookup::Absent;
        };
        let asks = entry
            .published
            .as_ref()
            .is_some_and(|p| matches!(p.lookup(SELF_NODE, "agent", "ask"), Lookup::Supported(_)));
        if asks {
            AgentLookup::Found(entry.info.clone())
        } else {
            AgentLookup::NotAsking(entry.info.clone())
        }
    }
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
                published: None,
                standing: Standing::Participant,
                manifested: false,
            },
        );
        id
    }

    /// Forget a connection and its nodes. Returns the client's info,
    /// whether its connection had been announced, and its removed nodes.
    pub(crate) fn remove(&self, id: u64) -> Option<(ClientInfo, bool, Option<Changed>)> {
        let entry = self.lock().clients.remove(&id)?;
        let removed = entry
            .published
            .as_ref()
            .and_then(|p| Published::changes(&p.plugin, Some(p), None));
        Some((entry.info, entry.announced, removed))
    }

    /// Replace the client's tree with `roots` (already validated), as
    /// plugin `<hello name>`, which no other client may be publishing as.
    pub(crate) fn publish(&self, id: u64, roots: Vec<Node>) -> Result<Option<Changed>, RpcError> {
        let mut inner = self.lock();
        let plugin = inner
            .clients
            .get(&id)
            .map(|c| c.info.name.clone())
            .ok_or_else(RpcError::internal)?;
        if plugin == TASK_PLUGIN {
            let message = format!("plugin id `{TASK_PLUGIN}` is the core's task nodes");
            return Err(RpcError::new(codes::CAPABILITY_TAKEN, message));
        }
        let taken = inner.clients.iter().any(|(other, c)| {
            *other != id && c.published.as_ref().is_some_and(|p| p.plugin == plugin)
        });
        if taken {
            let message = format!("plugin `{plugin}` is already published by another client");
            return Err(RpcError::new(codes::CAPABILITY_TAKEN, message));
        }
        let entry = inner.clients.get_mut(&id).ok_or_else(RpcError::internal)?;
        let new = Published::new(plugin.clone(), roots);
        let changed = Published::changes(&plugin, entry.published.as_ref(), Some(&new));
        entry.published = Some(new);
        Ok(changed)
    }

    /// The merged tree of every plugin `caller` may see, with the task
    /// nodes it may see (`tasks`).
    pub(crate) fn tree(&self, caller: u64, params: &TreeParams, tasks: Vec<Node>) -> TreeResult {
        let inner = self.lock();
        let standing = inner.standing(caller);
        let tasks = Published::new(TASK_PLUGIN.into(), tasks);
        let mut forest = inner.forest();
        if let Some(scope) = standing.scope() {
            forest.0.retain(|_, p| scope.contains(&p.plugin));
        }
        forest.0.insert(0, &tasks);
        forest.render(params.root.as_ref(), params.depth)
    }

    /// The caller's actor and standing, read under one lock.
    pub(crate) fn caller(&self, id: u64) -> (String, Standing) {
        let inner = self.lock();
        (inner.actor(id), inner.standing(id))
    }

    /// The connected agent named `name`.
    pub(crate) fn agent_named(&self, name: &Name) -> AgentLookup {
        self.lock().agent(|c| c.info.name == *name)
    }

    /// The connected agent whose manifest owns plugin `plugin`.
    pub(crate) fn owner_of(&self, plugin: &Name) -> AgentLookup {
        self.lock().agent(|c| c.standing.owns(plugin))
    }

    /// Every agent and operator manifest, and every connected agent without
    /// one, with the actor of its connection.
    pub(crate) fn agents(&self) -> Vec<(Name, Option<Arc<Manifest>>, Option<String>)> {
        let inner = self.lock();
        let connected = |name: &Name, manifested: bool| {
            inner
                .clients
                .values()
                .find(|c| c.info.name == *name && c.manifested == manifested)
                .map(|c| c.actor.clone())
        };
        let mut agents: Vec<_> = inner
            .manifests
            .loaded
            .iter()
            .filter(|m| matches!(m.kind, ManifestKind::Agent | ManifestKind::Operator))
            .map(|m| (m.name.clone(), Some(m.clone()), connected(&m.name, true)))
            .collect();
        agents.extend(
            inner
                .clients
                .values()
                .filter(|c| c.info.kind == ClientKind::Agent && !c.manifested)
                .map(|c| (c.info.name.clone(), None, Some(c.actor.clone()))),
        );
        agents
    }

    pub(crate) fn manifests(&self) -> Manifests {
        self.lock().manifests.clone()
    }

    /// Replace the manifests; connected participants keep their standing.
    pub(crate) fn set_manifests(&self, manifests: Manifests) {
        self.lock().manifests = manifests;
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
        let manifest = inner.manifests.find(&hello.name).cloned();
        let standing = match Standing::from_hello(&hello, manifest.as_ref()) {
            Ok(standing) => standing,
            Err(why) => return Claim::Refused(why),
        };
        let twin = inner
            .clients
            .values()
            .find(|c| c.info.id != id && c.manifested && c.info.name == hello.name);
        if let (Some(_), Some(twin)) = (&manifest, twin) {
            return Claim::Refused(format!(
                "{} is already connected as {}",
                hello.name, twin.actor
            ));
        }
        let Some(entry) = inner.clients.get_mut(&id) else {
            return Claim::Accepted(None);
        };
        entry.standing = standing;
        entry.manifested = manifest.is_some();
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

    pub(crate) fn info(&self, id: u64) -> Option<ClientInfo> {
        self.lock().clients.get(&id).map(|c| c.info.clone())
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
            Some((client, _)) => Provider::Found(client.info.clone(), None),
        };
        (provider, inner.actor(caller))
    }

    /// The plugin owning `node`, if the node declares `<interface>.<name>`
    /// and the caller may see it; and the caller's actor name, read under
    /// the same lock. A node the caller may not see is `NoNode`, as if it
    /// were not there.
    pub(crate) fn node_provider(
        &self,
        caller: u64,
        node: &NodeId,
        interface: &str,
        name: &str,
    ) -> (Provider, String) {
        let inner = self.lock();
        let visible = inner
            .standing(caller)
            .scope()
            .is_none_or(|scope| scope.contains(&node.plugin));
        let owner = inner
            .forest()
            .owner(&node.plugin)
            .filter(|_| visible)
            .map(|(id, p)| (id, p.lookup(&node.local, interface, name)));
        let provider = match owner {
            Some((id, Lookup::Supported(effect))) => match inner.clients.get(&id) {
                Some(c) => Provider::Found(c.info.clone(), Some(effect)),
                None => Provider::NoNode,
            },
            Some((_, Lookup::Unsupported)) => Provider::MethodNotServed,
            Some((_, Lookup::NoNode)) | None => Provider::NoNode,
        };
        (provider, inner.actor(caller))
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
            matches!(found, (Provider::Found(info, _), actor) if info.id == any && actor == "anon#1")
        );
        assert!(
            matches!(registry.provider(caller, "audio", "play").0, Provider::Found(info, _) if info.name == "strict")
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
        let (adapter_info, announced, _) = registry.remove(adapter).unwrap();
        assert_eq!((adapter_info.actor().as_str(), announced), ("wm2#1", true));
        assert!(!registry.remove(cli).unwrap().1);
        assert!(registry.outbox(adapter).is_none());
    }
}
