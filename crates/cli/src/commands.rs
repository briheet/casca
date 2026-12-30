//! The subcommands. Each is a type holding its arguments, followed by its
//! `Run` implementation; they appear in the order of `casca --help`. A
//! command talks to the daemon and prints through `render` and `output`.
//! Must not parse the command line or decide exit codes.

use std::fmt::Display;
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use casca_client::Incoming;
use casca_core::{DB_FILE, LogBridge, SOCKET_FILE, Store};
use casca_proto::methods::debug::{self, Format, ProblemsParams, SearchParams, TraceParams};
use casca_proto::methods::event::{
    self, EVENT_NOTIFICATION, EmitParams, GetParams, QueryParams, SubscribeParams,
};
use casca_proto::methods::status::{self, StatusResult};
use casca_proto::text::{Escaped, EventLine};
use casca_proto::{Event, Filter, Name, PROTOCOL_VERSION};
use serde_json::Value;
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::Layer as _;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::context::Context;
use crate::output::Output;
use crate::render::StatusReport;

/// How long `casca doctor` waits for the daemon to answer.
const DOCTOR_TIMEOUT: Duration = Duration::from_secs(2);

/// What every subcommand does: run once against the daemon home in `ctx`.
pub(crate) trait Run {
    async fn run(self, ctx: &Context) -> Result<()>;
}

/// `casca daemon`: run the core in the foreground until Ctrl-C or SIGTERM.
#[derive(clap::Args)]
pub(crate) struct Daemon;

impl Daemon {
    /// The daemon's diagnostics go to stderr, filtered by `CASCA_LOG`
    /// (default `info`; for example `debug`, or `info,casca_core=debug`);
    /// stdout stays unused. Warnings and errors also go to the event log,
    /// through the returned bridge.
    fn init_logging() -> Result<LogBridge> {
        let filter: Targets = match std::env::var("CASCA_LOG") {
            Ok(spec) => spec.parse().with_context(|| {
                format!(
                    "CASCA_LOG={spec:?} is not a log filter like `debug` or `info,casca_core=debug`"
                )
            })?,
            Err(_unset) => Targets::new().with_default(tracing::Level::INFO),
        };
        let bridge = LogBridge::default();
        let stderr = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
        tracing_subscriber::registry()
            .with(stderr.with_filter(filter))
            .with(bridge.layer())
            .init();
        Ok(bridge)
    }

    /// Resolves on SIGINT (Ctrl-C) or SIGTERM.
    fn shutdown_signal() -> Result<impl Future<Output = ()>> {
        let mut sigterm =
            signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
        Ok(async move {
            tokio::select! {
                // Either signal means "stop"; a failed ctrl_c listener also stops us.
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
        })
    }
}

impl Run for Daemon {
    async fn run(self, ctx: &Context) -> Result<()> {
        let bridge = Self::init_logging()?;
        casca_core::Crash::install_hook(&ctx.home);
        let shutdown = Self::shutdown_signal()?;
        tracing::info!(home = %ctx.home.display(), build = %casca_core::Daemon::build(), "daemon starting");
        casca_core::Daemon::run(&ctx.home, shutdown, &bridge).await
    }
}

/// `casca status`: daemon status and connected clients.
#[derive(clap::Args)]
pub(crate) struct Status;

impl Run for Status {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let status = client
            .call::<status::Status>(&())
            .await
            .context("calling status")?;
        Output::stdout().line(StatusReport(&status))?;
        Ok(())
    }
}

/// `casca emit`: append an event to the log.
#[derive(clap::Args)]
pub(crate) struct Emit {
    kind: Name,
    summary: Vec<String>,
    /// JSON payload, stored separately from the event line
    #[arg(long)]
    payload: Option<String>,
    #[arg(long)]
    trace: Option<Name>,
    #[arg(long)]
    parent: Option<i64>,
}

impl Run for Emit {
    async fn run(self, ctx: &Context) -> Result<()> {
        let payload = self
            .payload
            .map(|p| serde_json::from_str(&p).context("--payload is not valid JSON"))
            .transpose()?;
        let (client, _incoming) = ctx.connect().await?;
        let params = EmitParams {
            kind: self.kind,
            summary: self.summary.join(" "),
            payload,
            trace_id: self.trace,
            parent_id: self.parent,
        };
        let result = client
            .call::<event::Emit>(&params)
            .await
            .context("calling event.emit")?;
        Output::stdout().line(format_args!("{} {}", result.id, Escaped(&result.trace_id)))?;
        Ok(())
    }
}

/// `casca tail`: print recent events, then follow live ones.
#[derive(clap::Args)]
pub(crate) struct Tail {
    /// Number of past events to print first
    #[arg(short = 'n', default_value_t = 20)]
    n: usize,
    /// Only events whose kind starts with this
    #[arg(long)]
    kind: Option<Name>,
    /// Only events whose trace id starts with this
    #[arg(long)]
    trace: Option<Name>,
    /// Print past events and exit
    #[arg(long)]
    no_follow: bool,
}

impl Run for Tail {
    async fn run(self, ctx: &Context) -> Result<()> {
        let filter = Filter {
            kind_prefix: self.kind,
            trace_id: self.trace,
        };
        let (client, mut incoming) = ctx.connect().await?;
        let mut out = Output::stdout();
        if self.no_follow {
            let params = QueryParams {
                filter,
                after_id: None,
                limit: Some(self.n),
                last: true,
            };
            let found = client.call::<event::Query>(&params).await;
            for event in found.context("calling event.query")?.events {
                out.line(EventLine(&event))?;
            }
            return Ok(());
        }
        let params = SubscribeParams {
            filter,
            since_id: None,
            tail: Some(self.n),
        };
        client
            .call::<event::Subscribe>(&params)
            .await
            .context("calling event.subscribe")?;
        while let Some(message) = incoming.recv().await {
            let Incoming::Notification { method, params } = message else {
                continue;
            };
            if method != EVENT_NOTIFICATION {
                continue;
            }
            let event: Event =
                serde_json::from_value(params).context("malformed event from daemon")?;
            out.line(EventLine(&event))?;
        }
        bail!("daemon closed the connection")
    }
}

/// Bytes of payload `casca show` prints unless `--full` is given.
const SHOW_MAX_BYTES: usize = 4096;

/// `casca show`: one event and its payload.
#[derive(clap::Args)]
pub(crate) struct Show {
    id: i64,
    /// Print the whole payload, however long
    #[arg(long)]
    full: bool,
}

impl Run for Show {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let result = client
            .call::<event::Get>(&GetParams { id: self.id })
            .await
            .context("calling event.get")?;
        let mut out = Output::stdout();
        out.line(EventLine(&result.event))?;
        if let Some(payload) = result.payload {
            // serde escapes control characters inside strings.
            let pretty = serde_json::to_string_pretty(&payload)?;
            if self.full || pretty.len() <= SHOW_MAX_BYTES {
                out.line(pretty)?;
            } else {
                let cut = (0..=SHOW_MAX_BYTES)
                    .rev()
                    .find(|&i| pretty.is_char_boundary(i))
                    .unwrap_or(0);
                out.line(pretty.get(..cut).unwrap_or_default())?;
                out.line(format_args!(
                    "…[truncated: {cut} of {} bytes shown; --full for all]",
                    pretty.len()
                ))?;
            }
        }
        Ok(())
    }
}

/// `casca call`: any method through the bus, untyped. For testing adapters.
#[derive(clap::Args)]
pub(crate) struct Call {
    method: String,
    /// Params as a JSON object
    params: Option<String>,
}

impl Run for Call {
    async fn run(self, ctx: &Context) -> Result<()> {
        let params = match self.params {
            Some(p) => serde_json::from_str(&p).context("params is not valid JSON")?,
            None => Value::Null,
        };
        let (client, _incoming) = ctx.connect().await?;
        let result = client
            .request(&self.method, params)
            .await
            .with_context(|| format!("calling {}", self.method))?;
        Output::stdout().line(serde_json::to_string_pretty(&result)?)?;
        Ok(())
    }
}

/// Print a result that may span several lines, each escaped (SEC-8). A
/// free function: the debug commands that share it have no common type.
pub(crate) fn print_lines(text: impl Display) -> Result<()> {
    let mut out = Output::stdout();
    for line in text.to_string().lines() {
        out.line(Escaped(line))?;
    }
    Ok(())
}

/// `casca problems`: what went wrong, most recent first.
#[derive(clap::Args)]
pub(crate) struct Problems {
    /// Only problems seen in this last span of time, e.g. `10m` or `2h`
    #[arg(long)]
    since: Option<jiff::SignedDuration>,
}

impl Run for Problems {
    async fn run(self, ctx: &Context) -> Result<()> {
        let since_ms = match self.since {
            Some(span) => Some(jiff::Timestamp::now().checked_sub(span)?.as_millisecond()),
            None => None,
        };
        let (client, _incoming) = ctx.connect().await?;
        let params = ProblemsParams {
            since_ms,
            format: Format::Text,
        };
        let result = client.call::<debug::Problems>(&params).await;
        print_lines(result.context("calling debug.problems")?)
    }
}

/// `casca tree`: the merged node tree of the connected plugins.
#[derive(clap::Args)]
pub(crate) struct Tree {
    /// Start at this node (`<plugin>/<local id>`) instead of the top
    root: Option<casca_proto::NodeId>,
    /// Levels below the start (at most 16)
    #[arg(long)]
    depth: Option<usize>,
}

impl Run for Tree {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = casca_proto::methods::node::TreeParams {
            root: self.root,
            depth: self.depth,
            format: Format::Text,
        };
        let result = client
            .call::<casca_proto::methods::node::Tree>(&params)
            .await;
        print_lines(result.context("calling node.tree")?)
    }
}

/// `casca trace`: one trace as a tree, with its status.
#[derive(clap::Args)]
pub(crate) struct Trace {
    /// The trace id, or a prefix of it that names one trace
    id: Name,
}

impl Run for Trace {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = TraceParams {
            id: self.id,
            format: Format::Text,
        };
        let result = client.call::<debug::Trace>(&params).await;
        print_lines(result.context("calling debug.trace")?)
    }
}

/// `casca search`: the newest events whose kind, actor or summary has
/// these words.
#[derive(clap::Args)]
pub(crate) struct Search {
    #[arg(required = true)]
    text: Vec<String>,
    /// Most events to show
    #[arg(short = 'n')]
    limit: Option<usize>,
}

impl Run for Search {
    async fn run(self, ctx: &Context) -> Result<()> {
        let (client, _incoming) = ctx.connect().await?;
        let params = SearchParams {
            text: self.text.join(" "),
            limit: self.limit,
            format: Format::Text,
        };
        let result = client.call::<debug::Search>(&params).await;
        print_lines(result.context("calling debug.search")?)
    }
}

/// `casca doctor`: check the home, the daemon and the database, each with a
/// fix if it fails. Works without a running daemon.
#[derive(clap::Args)]
pub(crate) struct Doctor;

/// One check's outcome: what was found, or what is wrong and how to fix it.
enum Check {
    Pass(String),
    Fail(String, String),
    Skip(String),
}

impl Doctor {
    fn report(out: &mut Output, name: &str, check: &Check) -> Result<()> {
        match check {
            Check::Pass(found) => out.line(format_args!("PASS {name:<9} {}", Escaped(found)))?,
            Check::Skip(why) => out.line(format_args!("SKIP {name:<9} {}", Escaped(why)))?,
            Check::Fail(wrong, fix) => {
                out.line(format_args!("FAIL {name:<9} {}", Escaped(wrong)))?;
                out.line(format_args!("     fix:      {}", Escaped(fix)))?;
            }
        }
        Ok(())
    }

    fn home(ctx: &Context) -> Check {
        let home = ctx.home.display();
        match casca_core::Daemon::check_home(&ctx.home) {
            Ok(()) => {
                let mode =
                    std::fs::metadata(&ctx.home).map_or(0, |m| m.permissions().mode() & 0o777);
                Check::Pass(format!("{home} is yours, mode {mode:o}"))
            }
            Err(e) if !ctx.home.exists() => Check::Fail(
                format!("{e:#}"),
                "start the daemon (`casca daemon`), which creates it with mode 700".into(),
            ),
            Err(e) => Check::Fail(
                format!("{e:#}"),
                format!("`chmod 700 {home}` if it is yours, else use another --home"),
            ),
        }
    }

    /// Connect and ask for status, within [`DOCTOR_TIMEOUT`].
    async fn status(ctx: &Context) -> (Check, Option<StatusResult>) {
        let socket = ctx.home.join(SOCKET_FILE);
        if socket.symlink_metadata().is_err() {
            let wrong = format!("no socket at {}", socket.display());
            return (
                Check::Fail(wrong, "start the daemon: `casca daemon`".into()),
                None,
            );
        }
        let asked = tokio::time::timeout(DOCTOR_TIMEOUT, async {
            let (client, _incoming) = ctx.connect().await?;
            client
                .call::<status::Status>(&())
                .await
                .context("calling status")
        })
        .await
        .unwrap_or_else(|_| Err(anyhow!("no answer within {}s", DOCTOR_TIMEOUT.as_secs())));
        match asked {
            Ok(status) => {
                let found = format!("{} answers status", socket.display());
                (Check::Pass(found), Some(status))
            }
            Err(e) => {
                let wrong = format!("{} is present but: {e:#}", socket.display());
                let fix = "if no daemon runs, the socket is stale: start `casca daemon`, which replaces it; \
                           if one runs, see its stderr and `casca problems`";
                (Check::Fail(wrong, fix.into()), None)
            }
        }
    }

    /// Open the database without creating it, quick-check it and read its
    /// schema version, off the runtime threads.
    async fn database(ctx: &Context) -> [Check; 4] {
        let db = ctx.home.join(DB_FILE);
        let found = if db.exists() {
            let path = db.clone();
            tokio::task::spawn_blocking(move || Store::inspect(&path))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|inspected| inspected)
        } else {
            Err(anyhow!("{} does not exist", db.display()))
        };
        let health = match found {
            Ok(health) => health,
            Err(e) => {
                let skip = || Check::Skip("the database did not open".into());
                let fix = "start the daemon once to create it; if it exists, check its owner and mode (0600)";
                return [
                    Check::Fail(format!("{e:#}"), fix.into()),
                    skip(),
                    skip(),
                    skip(),
                ];
            }
        };
        let opened = Check::Pass(format!("{} opens read-only", db.display()));
        let modes = Self::modes(&health.modes);
        let quick_check = match health.quick_check.as_str() {
            "ok" => Check::Pass("PRAGMA quick_check: ok".into()),
            other => Check::Fail(
                format!("PRAGMA quick_check: {other}"),
                "stop the daemon, copy the home aside, and start with a fresh --home; the copy keeps the old events".into(),
            ),
        };
        let (have, know) = (health.schema_version, health.latest_schema_version);
        let schema = match have.cmp(&know) {
            std::cmp::Ordering::Equal => Check::Pass(format!("schema version {have}")),
            std::cmp::Ordering::Less => Check::Fail(
                format!("schema version {have}; this binary migrates it to {know}"),
                "start this version's daemon, which migrates on start".into(),
            ),
            std::cmp::Ordering::Greater => Check::Fail(
                format!("schema version {have} is newer than this binary knows ({know})"),
                "use the newer casca that wrote it".into(),
            ),
        };
        [opened, modes, quick_check, schema]
    }

    /// The database files must be private to the owner (SEC-4).
    fn modes(modes: &[(std::path::PathBuf, u32)]) -> Check {
        let open: Vec<String> = modes
            .iter()
            .filter(|(_, mode)| mode & 0o077 != 0)
            .map(|(file, mode)| format!("{} is mode {mode:o}", file.display()))
            .collect();
        if open.is_empty() {
            let shown: Vec<String> = modes.iter().map(|(_, mode)| format!("{mode:o}")).collect();
            return Check::Pass(format!("{} files, modes {}", modes.len(), shown.join(" ")));
        }
        let fix = "`chmod 600` them; the daemon also tightens them when it starts";
        Check::Fail(open.join(", "), fix.into())
    }

    fn versions(status: Option<&StatusResult>) -> [Check; 2] {
        let Some(status) = status else {
            let skip = || Check::Skip("no daemon answered".into());
            return [skip(), skip()];
        };
        let protocol = match status.protocol_version {
            PROTOCOL_VERSION => Check::Pass(format!("protocol {PROTOCOL_VERSION} on both sides")),
            theirs => Check::Fail(
                format!("daemon speaks protocol {theirs}, this CLI {PROTOCOL_VERSION}"),
                "restart the daemon with this binary".into(),
            ),
        };
        let mine = casca_core::Daemon::build();
        let build = match &status.build {
            Some(theirs) if *theirs == mine => Check::Pass(theirs.to_string()),
            Some(theirs) => Check::Fail(
                format!("daemon is {theirs}; this CLI is {mine}"),
                "restart the daemon with this binary".into(),
            ),
            None => Check::Fail(
                "daemon does not report its build (older than this CLI)".into(),
                "restart the daemon with this binary".into(),
            ),
        };
        [protocol, build]
    }
}

impl Run for Doctor {
    async fn run(self, ctx: &Context) -> Result<()> {
        let home = Self::home(ctx);
        let (socket, status) = Self::status(ctx).await;
        let [opened, modes, quick_check, schema] = Self::database(ctx).await;
        let [protocol, build] = Self::versions(status.as_ref());
        let checks = [
            ("home", home),
            ("socket", socket),
            ("database", opened),
            ("files", modes),
            ("integrity", quick_check),
            ("schema", schema),
            ("protocol", protocol),
            ("build", build),
        ];
        let mut out = Output::stdout();
        for (name, check) in &checks {
            Self::report(&mut out, name, check)?;
        }
        let failed = checks
            .iter()
            .filter(|(_, c)| matches!(c, Check::Fail(..)))
            .count();
        if failed > 0 {
            bail!("{failed} of {} checks failed", checks.len());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn doctor_fails_database_files_that_others_can_read() {
        let file = |name: &str, mode| (PathBuf::from(name), mode);
        let private = [file("casca.db", 0o600), file("casca.db-wal", 0o600)];
        assert!(
            matches!(Doctor::modes(&private), Check::Pass(found) if found == "2 files, modes 600 600")
        );
        let open = [file("casca.db", 0o600), file("casca.db-shm", 0o644)];
        assert!(
            matches!(Doctor::modes(&open), Check::Fail(wrong, _) if wrong == "casca.db-shm is mode 644")
        );
    }
}
