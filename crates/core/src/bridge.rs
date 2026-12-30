//! The daemon's own warnings and errors, copied from `tracing` into the event
//! log: a `tracing_subscriber` layer that turns each one into a `log.warn` or
//! `log.error` event, with the fields of the spans it happened in and the
//! trace id if one of them names it. Errors are also problems. Rate-limited,
//! never waits, and never copies what the storage thread logs, so a failing
//! store cannot feed itself. Must not know what is being logged.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::log::{EventLog, PROBLEM_TARGET};
use crate::problem::{Problem, ProblemKind};
use crate::store::{CORE_ACTOR, NewEvent};

/// Log lines copied per [`WINDOW`], for errors and for warnings each; the
/// rest are counted and the count is added to the next line copied. A loop
/// that logs on every message must not fill the event log, and a warning
/// loop must not hide errors.
const MAX_PER_WINDOW: u32 = 20;
const WINDOW: Duration = Duration::from_secs(1);

/// Hands the daemon's warnings and errors to its event log. Install it with
/// the subscriber (`registry().with(bridge.layer())`); the daemon connects
/// it to its log while it runs. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct LogBridge(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    log: Weak<EventLog>,
    /// Errors, then warnings.
    budgets: [Budget; 2],
}

#[derive(Debug, Default)]
struct Budget {
    window: Option<Instant>,
    sent: u32,
    suppressed: u32,
}

impl Budget {
    /// Whether a line may be copied now, and how many were suppressed
    /// before it.
    fn admit(&mut self, now: Instant) -> Option<u32> {
        if self
            .window
            .is_none_or(|start| now.duration_since(start) >= WINDOW)
        {
            self.window = Some(now);
            self.sent = 0;
        }
        if self.sent >= MAX_PER_WINDOW {
            self.suppressed = self.suppressed.saturating_add(1);
            return None;
        }
        self.sent += 1;
        Some(std::mem::take(&mut self.suppressed))
    }
}

/// What the bridge keeps per span: its fields as `name=value` text, and the
/// trace id if it has a `trace` field.
struct Fields {
    text: String,
    trace: Option<String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "trace" {
            self.trace = Some(value.to_owned());
        }
        // Writing to a String cannot fail.
        let _ = write!(self.text, " {}={value}", field.name());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = match field.name() {
            "message" => write!(self.text, " {value:?}"),
            name => write!(self.text, " {name}={value:?}"),
        };
    }
}

impl LogBridge {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .lock()
            .expect("log-bridge mutex poisoned: a thread panicked while holding it")
    }

    /// Copy lines into `log` from now on; dropping the log stops it.
    pub(crate) fn connect(&self, log: &Arc<EventLog>) {
        self.state().log = Arc::downgrade(log);
    }

    /// Whether a line at `level` may be copied now, and how many lines at
    /// that level were suppressed before it.
    fn admit(&self, now: Instant, level: Level) -> Option<(Arc<EventLog>, u32)> {
        let mut state = self.state();
        let log = state.log.upgrade()?;
        let [errors, warnings] = &mut state.budgets;
        let budget = if level == Level::ERROR {
            errors
        } else {
            warnings
        };
        Some((log, budget.admit(now)?))
    }

    /// The bridge as a layer that sees only what it copies: warnings,
    /// errors, and spans (for their fields). Its own filter, so that it does
    /// not change what the other layers see.
    pub fn layer<S: Subscriber + for<'a> LookupSpan<'a>>(&self) -> impl Layer<S> {
        let wanted =
            |metadata: &Metadata<'_>| metadata.is_span() || *metadata.level() <= Level::WARN;
        self.clone().with_filter(filter_fn(wanted))
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for LogBridge {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut fields = Fields {
            text: String::new(),
            trace: None,
        };
        attrs.record(&mut fields);
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(fields);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id)
            && let Some(fields) = span.extensions_mut().get_mut::<Fields>()
        {
            values.record(fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let metadata = event.metadata();
        let level = *metadata.level();
        if level > Level::WARN
            || metadata.target() == PROBLEM_TARGET
            || EventLog::on_storage_thread()
        {
            return;
        }
        let Some((log, suppressed)) = self.admit(Instant::now(), level) else {
            return;
        };
        let mut line = Fields {
            text: format!("{}:", metadata.target()),
            trace: None,
        };
        event.record(&mut line);
        let mut trace = line.trace.take();
        for span in ctx
            .event_scope(event)
            .into_iter()
            .flat_map(|scope| scope.from_root())
        {
            if let Some(fields) = span.extensions().get::<Fields>() {
                let _ = write!(line.text, " [{}{}]", span.name(), fields.text);
                trace = trace.or_else(|| fields.trace.clone());
            }
        }
        if suppressed > 0 {
            let _ = write!(line.text, " (+{suppressed} lines suppressed before this)");
        }
        let (kind, problem) = if level == Level::ERROR {
            let subject = metadata.name();
            let problem = Problem::new(ProblemKind::LogError, subject, line.text.clone());
            ("log.error", Some(problem))
        } else {
            ("log.warn", None)
        };
        // Dropped if the storage queue is full: the bridge never waits.
        log.try_record(NewEvent {
            trace_id: trace,
            problem,
            ..NewEvent::new(CORE_ACTOR, kind, line.text)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use casca_proto::Filter;
    use tracing_subscriber::layer::SubscriberExt as _;

    /// An error becomes a `log.error` event and problem with the context of
    /// its spans and the trace id they name; a burst is cut at the cap;
    /// what is below WARN is not copied.
    #[tokio::test]
    async fn errors_are_copied_with_their_context_and_bursts_are_capped() {
        let log = Arc::new(EventLog::start(Store::open_in_memory().unwrap()).unwrap());
        let bridge = LogBridge::default();
        bridge.connect(&log);
        let subscriber = tracing_subscriber::registry().with(bridge.layer());
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "call",
                client = 3,
                method = "window.list",
                trace = tracing::field::Empty
            );
            let _entered = span.enter();
            span.record("trace", "abc123");
            tracing::error!(error = "disk full", "writing the cache failed");
            tracing::info!("not copied");
            for i in 0..30 {
                tracing::warn!(i, "noisy");
            }
            tracing::error!("still copied after the warnings' budget is spent");
        });
        let events = log
            .read(|store| store.query(&Filter::default(), None, 100, false))
            .await
            .unwrap();
        assert_eq!(events.len(), MAX_PER_WINDOW as usize + 2);
        let error = &events[0];
        assert_eq!(
            (error.kind.as_str(), error.trace_id.as_str()),
            ("log.error", "abc123")
        );
        assert!(
            error
                .summary
                .contains(": writing the cache failed error=disk full ["),
            "{}",
            error.summary
        );
        assert!(
            error
                .summary
                .ends_with("[call client=3 method=window.list trace=abc123]"),
            "{}",
            error.summary
        );
        let warnings = events.iter().filter(|e| e.kind == "log.warn").count();
        assert_eq!(warnings, MAX_PER_WINDOW as usize);
        assert_eq!(events.last().map(|e| e.kind.as_str()), Some("log.error"));
        let problems = log
            .read(|store| store.problems(None, 20))
            .await
            .unwrap()
            .problems;
        assert_eq!(problems.len(), 2);
        assert!(problems.iter().all(|p| p.kind == "log.error"));
    }
}
