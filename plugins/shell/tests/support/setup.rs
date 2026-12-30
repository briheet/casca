//! A daemon and the shell plugin in this process, in a short temp home.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use casca_client::{Client, Inbox};
use casca_core::{Daemon, SOCKET_FILE};
use casca_plugin::proto::methods::debug::Rendered;
use casca_plugin::proto::methods::event::{Query, QueryParams};
use casca_plugin::proto::methods::hello::{Hello, HelloParams};
use casca_plugin::proto::methods::node::{Publish, PublishParams, Tree, TreeNode, TreeParams};
use casca_plugin::proto::methods::terminal::{Commands, CommandsParams, CommandsResult};
use casca_plugin::proto::{ClientKind, Event, Filter, Node};
use casca_shell::spool::SPOOL_DIR;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// How long any wait in these tests may take.
pub(crate) const WAIT: Duration = Duration::from_secs(20);

pub(crate) struct Setup {
    pub(crate) dir: tempfile::TempDir,
    _daemon: oneshot::Sender<()>,
    plugin_stop: Option<oneshot::Sender<()>>,
    pub(crate) plugin: Option<JoinHandle<anyhow::Result<()>>>,
    pub(crate) person: Client,
    _inbox: Inbox,
    _mounts: Vec<(Client, Inbox)>,
}

/// `check` until it gives `Some`, at most `WAIT`; `None` on timeout.
pub(crate) async fn wait<T, F: Future<Output = Option<T>>>(
    mut check: impl FnMut() -> F,
) -> Option<T> {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Some(found) = check().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .ok()
}

/// A short private temp dir (Unix socket paths are short).
pub(crate) fn short_dir(prefix: &str) -> tempfile::TempDir {
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(private)
        .tempdir()
        .expect("temp dir")
}

impl Setup {
    /// A daemon, the shell plugin joined with its spool created, and a
    /// person connected.
    pub(crate) async fn start() -> Setup {
        let dir = short_dir("sh");
        let listener = Daemon::bind(dir.path()).await.expect("bind");
        let core = Daemon::open(dir.path()).expect("open");
        let (daemon, stopped) = oneshot::channel::<()>();
        tokio::spawn(core.serve(listener, async {
            let _ = stopped.await;
        }));
        let (person, inbox) = Self::person(dir.path()).await;
        let mut setup = Setup {
            dir,
            _daemon: daemon,
            plugin_stop: None,
            plugin: None,
            person,
            _inbox: inbox,
            _mounts: Vec::new(),
        };
        setup.start_plugin();
        let spool = setup.spool();
        wait(|| {
            let exists = spool.exists();
            async move { exists.then_some(()) }
        })
        .await
        .expect("the spool appears");
        setup
    }

    pub(crate) fn start_plugin(&mut self) {
        let (stop, stopped) = oneshot::channel::<()>();
        let home = self.dir.path().to_owned();
        self.plugin = Some(tokio::spawn(async move {
            let socket = home.join(SOCKET_FILE);
            casca_shell::serve(&home, &socket, async {
                let _ = stopped.await;
            })
            .await
        }));
        self.plugin_stop = Some(stop);
    }

    /// Stop the plugin and wait for it to end.
    pub(crate) async fn stop_plugin(&mut self) -> anyhow::Result<()> {
        drop(self.plugin_stop.take());
        let plugin = self.plugin.take().expect("plugin running");
        tokio::time::timeout(WAIT, plugin)
            .await
            .expect("plugin stops")
            .expect("plugin task")
    }

    async fn person(home: &Path) -> (Client, Inbox) {
        let (client, inbox) = Client::connect(home.join(SOCKET_FILE))
            .await
            .expect("connect");
        client
            .hello("casca".into(), ClientKind::Cli, vec![])
            .await
            .expect("hello");
        (client, inbox)
    }

    pub(crate) fn spool(&self) -> PathBuf {
        self.dir.path().join(SPOOL_DIR)
    }

    pub(crate) async fn tree(&self) -> Vec<TreeNode> {
        match self.person.call::<Tree>(&TreeParams::default()).await {
            Ok(Rendered::Data(tree)) => tree.nodes,
            _ => Vec::new(),
        }
    }

    pub(crate) async fn commands(&self, pid: u32, filters: CommandsParams) -> CommandsResult {
        let node = format!("shell/session-{pid}").parse().expect("node id");
        self.person
            .call::<Commands>(&CommandsParams { node, ..filters })
            .await
            .expect("commands")
    }

    pub(crate) async fn events(&self, kind: &'static str) -> Vec<Event> {
        let params = QueryParams {
            filter: Filter {
                kind_prefix: Some(kind.into()),
                trace_id: None,
            },
            after_id: None,
            limit: Some(100),
            last: false,
        };
        self.person
            .call::<Query>(&params)
            .await
            .expect("query")
            .events
    }

    /// A terminal plugin `term` with one node mounting `key`.
    pub(crate) async fn mount(&mut self, key: &str) {
        let (client, inbox) = Client::connect(self.dir.path().join(SOCKET_FILE))
            .await
            .expect("connect");
        let hello = HelloParams {
            name: "term".into(),
            kind: ClientKind::Plugin,
            version: "1".into(),
            capabilities: Vec::new(),
        };
        client.call::<Hello>(&hello).await.expect("hello");
        let node = Node::new("t1".into(), "terminal".into(), "a terminal").mount(key);
        client
            .call::<Publish>(&PublishParams { roots: vec![node] })
            .await
            .expect("publish");
        self._mounts.push((client, inbox));
    }
}

/// No filters, the default limit.
pub(crate) fn all() -> CommandsParams {
    CommandsParams {
        node: "shell/x".parse().expect("node id"),
        limit: None,
        failed: false,
        since_ms: None,
    }
}

/// The depth of node `id` and of the node listed just before it.
pub(crate) fn placed(tree: &[TreeNode], id: &str) -> Option<(usize, Option<String>)> {
    let at = tree.iter().position(|n| n.id.to_string() == id)?;
    let node = tree.get(at)?;
    let parent = tree
        .get(..at)?
        .iter()
        .rev()
        .find(|n| n.depth + 1 == node.depth)
        .map(|n| n.id.to_string());
    Some((node.depth, parent))
}
