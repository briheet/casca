//! The event log: the store on its own thread, plus the live channel. The
//! one path by which anything records or reads an event, and the one place
//! that guarantees events reach subscribers in id order with no gaps. Owns
//! the rule for what a stored summary looks like. Must not know about
//! clients, methods or the wire.
//!
//! SQLite never runs on a runtime thread (ASYNC-1): `EventLog` sends
//! commands over a bounded channel to the storage thread, which owns the
//! `Store`. Waiting appends are committed together in one transaction.
//!
//! Hot path: event-log writes (`EventLog::append` to `Worker::commit`)

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use casca_proto::{Event, Filter};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{mpsc, oneshot};

use crate::problem::{Problem, ProblemKind};
use crate::store::{CORE_ACTOR, NewEvent, Store};

/// Events buffered per live subscriber before it is marked lagging and
/// reads from the store instead.
const LIVE_CAPACITY: usize = 1024;
/// Events read from the store at a time during replay and lag recovery; this
/// bounds what one subscription holds in memory.
const CATCH_UP_PAGE: usize = 500;
/// Most word-index batches one search runs before it answers: 16 x 4096
/// events.
const MAX_SEARCH_CATCH_UP: usize = 16;
/// Most events a `tail` replay returns, whatever the peer asks for.
pub(crate) const MAX_TAIL: usize = 1000;
/// Commands queued for the storage thread before senders wait. Also the
/// most appends one transaction can gather, since it gathers what is queued.
const QUEUE: usize = 1024;
/// How long the storage thread polls for the next command before it parks.
/// An emitter that awaits each reply sends its next append about 10 µs after
/// the previous commit (docs/benchmarks.md), and parking and waking the thread
/// costs a few µs each way. Idle, the thread spins this long once per command.
const SPIN: Duration = Duration::from_micros(50);
/// A stored summary is one line of at most this many characters.
const SUMMARY_MAX_CHARS: usize = 200;

/// Events added to the word index at a time, in their own transaction: when
/// the thread is idle, or when the index trails the log by this many. FTS5
/// pays per transaction, so 256 cost 7-12% of write throughput under load
/// and 4096 about 4% (docs/benchmarks.md). A search first catches the index
/// up, so it waits for at most about this many events to be indexed.
const WORD_BATCH: i64 = 4096;
/// The `tracing` target of the line printed for each problem. The bridge
/// skips it: the problem is already an event.
pub(crate) const PROBLEM_TARGET: &str = "casca::problem";

thread_local! {
    /// Whether this thread is the storage thread. The bridge does not turn
    /// its log lines into events: they are about the store, which may be the
    /// thing that is failing.
    static STORAGE_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Where an append's outcome goes; `None` when nobody waits for it.
type Outcome = Option<oneshot::Sender<Result<Event>>>;

enum Command {
    Append(NewEvent, Outcome),
    /// Run a read on the storage thread.
    Read(Box<dyn FnOnce(&mut Worker) + Send>),
    /// Stop after everything queued before this.
    Close,
}

/// The state owned by the storage thread.
struct Worker {
    store: Store,
    /// Only this thread sends, after each commit: that is what makes the
    /// live channel carry events in id order.
    live: broadcast::Sender<Event>,
    /// Id of the newest event.
    head: i64,
    /// Id of the newest event in the word index; `None` once indexing has
    /// failed, after which it is not retried (the failure is a problem).
    words: Option<i64>,
}

impl Worker {
    fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        STORAGE_THREAD.set(true);
        let mut held = None;
        while let Some(command) = held.take().or_else(|| self.next(&mut commands)) {
            match command {
                Command::Append(new, outcome) => {
                    // Group commit: take every append that is already waiting.
                    let (mut batch, mut outcomes) = (vec![new], vec![outcome]);
                    loop {
                        match commands.try_recv() {
                            Ok(Command::Append(new, outcome)) => {
                                batch.push(new);
                                outcomes.push(outcome);
                            }
                            Ok(other) => {
                                held = Some(other);
                                break;
                            }
                            Err(_empty_or_closed) => break,
                        }
                    }
                    self.commit(batch, outcomes);
                    if self.words.is_some_and(|w| self.head - w >= WORD_BATCH) {
                        self.index_words();
                    }
                }
                Command::Read(read) => read(&mut self),
                Command::Close => return,
            }
        }
    }

    /// The next command, spinning for up to [`SPIN`] before the thread
    /// parks. Idle time first goes to the word index.
    fn next(&mut self, commands: &mut mpsc::Receiver<Command>) -> Option<Command> {
        let mut started = Instant::now();
        loop {
            match commands.try_recv() {
                Ok(command) => return Some(command),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) if started.elapsed() < SPIN => std::hint::spin_loop(),
                Err(TryRecvError::Empty) if self.words.is_some_and(|w| w < self.head) => {
                    self.index_words();
                    started = Instant::now();
                }
                Err(TryRecvError::Empty) => return commands.blocking_recv(),
            }
        }
    }

    /// Add one batch to the word index.
    fn index_words(&mut self) {
        let Some(done) = self.words else { return };
        match self.store.index_words(done, WORD_BATCH) {
            Ok(last) => self.words = Some(last),
            Err(e) => {
                self.words = None;
                self.storage_error("indexing events for search (search stops here)", &e);
            }
        }
    }

    /// Catch the word index up with the log, by at most
    /// [`MAX_SEARCH_CATCH_UP`] batches so that one search cannot hold the
    /// storage thread for long. `false` if it is still behind.
    fn index_all_words(&mut self) -> bool {
        for _ in 0..MAX_SEARCH_CATCH_UP {
            if !self.words.is_some_and(|w| w < self.head) {
                break;
            }
            self.index_words();
        }
        !self.words.is_some_and(|w| w < self.head)
    }

    /// Store the batch, then publish each event and answer its sender. An
    /// append is answered only after its transaction is committed.
    fn commit(&mut self, batch: Vec<NewEvent>, outcomes: Vec<Outcome>) {
        match self.store.append(batch) {
            Ok(events) => self.publish(events, outcomes),
            Err(e) => {
                let count = outcomes.len();
                for outcome in outcomes.into_iter().flatten() {
                    // The receiver may have given up; nothing more to do.
                    let _ = outcome.send(Err(anyhow!("event log write failed: {e:#}")));
                }
                self.storage_error(&format!("writing a batch of {count} events"), &e);
            }
        }
    }

    fn publish(&mut self, events: Vec<Event>, outcomes: Vec<Outcome>) {
        for (event, outcome) in events.into_iter().zip(outcomes) {
            self.head = event.id;
            // Nobody subscribed: no clone. A send error only means the
            // receiver has gone.
            if self.live.receiver_count() > 0 {
                let _ = self.live.send(event.clone());
            }
            if let Some(outcome) = outcome {
                let _ = outcome.send(Ok(event));
            }
        }
    }

    /// Report a failure of the store: in the diagnostic log, and as a
    /// problem if the store can still write one. Tried once, so a store that
    /// cannot write at all does not loop.
    fn storage_error(&mut self, what: &str, e: &anyhow::Error) {
        tracing::error!(what, error = format!("{e:#}"), "event log storage failed");
        let summary = EventLog::compact(&format!("{what} failed: {e:#}"));
        let problem = Problem::new(ProblemKind::StorageError, what, summary.clone());
        let new = NewEvent {
            problem: Some(problem),
            ..NewEvent::new(CORE_ACTOR, "storage.error", summary)
        };
        match self.store.append(vec![new]) {
            Ok(events) => self.publish(events, vec![None]),
            Err(e) => tracing::error!(error = format!("{e:#}"), "storage error not recorded"),
        }
    }
}

pub(crate) struct EventLog {
    commands: mpsc::Sender<Command>,
    /// Taken by `close`, which joins the thread.
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl EventLog {
    /// Move `store` to its own thread. The thread ends on `close`, or when
    /// the `EventLog` is dropped.
    pub(crate) fn start(store: Store) -> Result<Self> {
        let (head, words) = (store.head()?, store.words_done()?);
        let (commands, queue) = mpsc::channel(QUEUE);
        let worker = Worker {
            store,
            live: broadcast::channel(LIVE_CAPACITY).0,
            head,
            words: Some(words),
        };
        let thread = std::thread::Builder::new()
            .name("casca-store".into())
            .spawn(move || worker.run(queue))
            .context("starting the storage thread")?;
        Ok(EventLog {
            commands,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Whether the calling thread is the storage thread.
    pub(crate) fn on_storage_thread() -> bool {
        STORAGE_THREAD.get()
    }

    /// Commit everything queued so far, stop the storage thread and wait for
    /// it. Appends after this fail.
    pub(crate) async fn close(&self) {
        // An error means the thread is already gone.
        let _ = self.commands.send(Command::Close).await;
        let thread = self
            .thread
            .lock()
            .expect("storage-thread mutex poisoned")
            .take();
        if let Some(thread) = thread {
            // The join waits for the last commit, so it runs off the runtime threads.
            match tokio::task::spawn_blocking(move || thread.join()).await {
                Ok(Ok(())) => {}
                _ => tracing::error!("the storage thread panicked"),
            }
        }
    }

    /// The summary as stored: one line, control characters become spaces,
    /// at most [`SUMMARY_MAX_CHARS`] characters.
    pub(crate) fn compact(summary: &str) -> String {
        let clean: String = summary
            .trim()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if clean.chars().count() <= SUMMARY_MAX_CHARS {
            return clean;
        }
        let mut cut: String = clean.chars().take(SUMMARY_MAX_CHARS - 1).collect();
        cut.push('…');
        cut
    }

    /// Compact the summaries; a problem is also printed to the diagnostic log.
    fn prepare(mut new: NewEvent) -> NewEvent {
        new.summary = Self::compact(&new.summary);
        if let Some(problem) = &mut new.problem {
            problem.summary = Self::compact(&problem.summary);
            tracing::warn!(target: PROBLEM_TARGET, kind = %problem.kind, summary = %problem.summary, "problem");
        }
        new
    }

    async fn send(&self, new: NewEvent, outcome: Outcome) -> Result<()> {
        let command = Command::Append(Self::prepare(new), outcome);
        let sent = self.commands.send(command).await;
        sent.map_err(|_gone| anyhow!("the event log is closed"))
    }

    /// Append one event; returns it once it is committed and published to
    /// live subscribers. Waits while the storage queue is full.
    pub(crate) async fn append(&self, new: NewEvent) -> Result<Event> {
        let (outcome, committed) = oneshot::channel();
        self.send(new, Some(outcome)).await?;
        committed
            .await
            .map_err(|_gone| anyhow!("the event log is closed"))?
    }

    /// Queue one of the core's own bookkeeping events without waiting for
    /// the commit. A failure is reported in the diagnostic log instead of
    /// failing the operation being logged.
    pub(crate) async fn record(&self, new: NewEvent) {
        let kind = new.kind.clone();
        if let Err(e) = self.send(new, None).await {
            tracing::error!(%kind, error = %e, "event not recorded");
        }
    }

    /// Queue an event without waiting, for callers that cannot wait (the
    /// tracing bridge). `false` if the queue is full or closed.
    pub(crate) fn try_record(&self, new: NewEvent) -> bool {
        let command = Command::Append(Self::prepare(new), None);
        self.commands.try_send(command).is_ok()
    }

    async fn on_worker<T: Send + 'static>(
        &self,
        read: impl FnOnce(&mut Worker) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        // The receiver may have given up; nothing more to do.
        let command = Command::Read(Box::new(move |worker| drop(reply.send(read(worker)))));
        self.commands
            .send(command)
            .await
            .map_err(|_gone| anyhow!("the event log is closed"))?;
        result
            .await
            .map_err(|_gone| anyhow!("the event log is closed"))?
    }

    /// Run `read` against the store on the storage thread, between commits.
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.on_worker(move |worker| read(&worker.store)).await
    }

    /// The newest `limit` events matching an FTS5 `query`, after catching
    /// the word index up with the log (bounded: see `index_all_words`).
    /// The flag is `false` if the index is still behind, so the newest
    /// events may be missing.
    pub(crate) async fn search(&self, query: String, limit: usize) -> Result<(Vec<Event>, bool)> {
        self.on_worker(move |worker| {
            let caught_up = worker.index_all_words();
            Ok((worker.store.search(&query, limit)?, caught_up))
        })
        .await
    }

    /// Replay, then live. `tail` replays the last N matches (after
    /// `since_id` if given), at most [`MAX_TAIL`]. `since_id` alone replays
    /// every match with a larger id, read from the store one page at a time.
    /// Neither means live only. `actor` is the subscriber, named if it lags.
    pub(crate) async fn subscribe(
        self: &Arc<Self>,
        actor: String,
        filter: Filter,
        since_id: Option<i64>,
        tail: Option<usize>,
    ) -> Result<Subscription> {
        let log = self.clone();
        // On the storage thread, between two commits: the receiver yields
        // exactly the events with id > head.
        let open = move |worker: &mut Worker| {
            let (live, head) = (worker.live.subscribe(), worker.head);
            let (backlog, cursor, behind) = match (tail, since_id) {
                (None, None) => (Vec::new(), head, false),
                (Some(tail), since) => (
                    worker
                        .store
                        .query(&filter, since, tail.min(MAX_TAIL), true)?,
                    head,
                    false,
                ),
                (None, Some(since)) => {
                    // The same paging as lag recovery, starting at `since`.
                    let page = worker
                        .store
                        .query(&filter, Some(since), CATCH_UP_PAGE, false)?;
                    let behind = page.len() == CATCH_UP_PAGE;
                    (page, since.min(head), behind)
                }
            };
            Ok(Subscription {
                log,
                actor,
                filter,
                live,
                cursor,
                backlog: backlog.into(),
                behind,
            })
        };
        self.on_worker(open).await
    }
}

/// A gap-free, duplicate-free stream of matching events.
pub(crate) struct Subscription {
    log: Arc<EventLog>,
    actor: String,
    filter: Filter,
    live: broadcast::Receiver<Event>,
    /// Highest id already handled; anything at or below it is skipped.
    cursor: i64,
    /// Events read from the store, not yet yielded.
    backlog: VecDeque<Event>,
    /// We fell behind the live channel and are reading from the store.
    behind: bool,
}

impl Subscription {
    /// Number of replayed events already read and waiting to be yielded:
    /// the whole replay, or its first page when replaying from `since_id`.
    pub(crate) fn replayed(&self) -> usize {
        self.backlog.len()
    }

    /// The next event; `None` when the log is gone or unreadable.
    pub(crate) async fn next(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.backlog.pop_front() {
                self.cursor = self.cursor.max(event.id);
                return Some(event);
            }
            if self.behind {
                let (filter, cursor) = (self.filter.clone(), self.cursor);
                let page = self
                    .log
                    .read(move |store| store.query(&filter, Some(cursor), CATCH_UP_PAGE, false))
                    .await
                    .ok()?;
                self.behind = page.len() == CATCH_UP_PAGE;
                self.backlog = page.into();
                continue;
            }
            match self.live.recv().await {
                Ok(event) if event.id > self.cursor => {
                    self.cursor = event.id;
                    if self.filter.matches(&event) {
                        return Some(event);
                    }
                }
                Ok(_) => {}
                Err(RecvError::Lagged(missed)) => {
                    self.behind = true;
                    self.report_lag(missed).await;
                }
                Err(RecvError::Closed) => return None,
            }
        }
    }

    async fn report_lag(&self, missed: u64) {
        let summary = format!(
            "subscriber {} missed {missed} live events (buffer {LIVE_CAPACITY}); catching up from the store after #{}",
            self.actor, self.cursor
        );
        let problem = Problem::new(ProblemKind::SubscriberLag, &self.actor, summary.clone());
        let new = NewEvent {
            problem: Some(problem),
            ..NewEvent::new(CORE_ACTOR, "subscriber.lagged", summary)
        };
        self.log.record(new).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_over(store: Store) -> Arc<EventLog> {
        Arc::new(EventLog::start(store).unwrap())
    }

    fn log() -> Arc<EventLog> {
        log_over(Store::open_in_memory().unwrap())
    }

    /// Bound every wait so a bug cannot hang the test run (TEST-4).
    async fn timed<F: Future>(f: F) -> F::Output {
        tokio::time::timeout(std::time::Duration::from_secs(10), f)
            .await
            .expect("timed out")
    }

    fn only(prefix: &str) -> Filter {
        Filter {
            kind_prefix: Some(casca_proto::Name::new(prefix).unwrap()),
            trace_id: None,
        }
    }

    #[tokio::test]
    async fn replay_joins_live_without_gap_or_duplicate() {
        let log = log();
        for (kind, summary) in [("a", "1"), ("b", "x"), ("a", "2"), ("a", "3")] {
            log.append(NewEvent::new("t", kind, summary)).await.unwrap();
        }
        let mut tail = log
            .subscribe("t#1".into(), only("a"), None, Some(2))
            .await
            .unwrap();
        let mut since = log
            .subscribe("t#1".into(), only("a"), Some(1), None)
            .await
            .unwrap();
        let mut live = log
            .subscribe("t#1".into(), only("a"), None, None)
            .await
            .unwrap();
        assert_eq!(
            (tail.replayed(), since.replayed(), live.replayed()),
            (2, 2, 0)
        );
        log.append(NewEvent::new("t", "b", "x")).await.unwrap();
        log.append(NewEvent::new("t", "a", "4")).await.unwrap();
        for sub in [&mut tail, &mut since] {
            for expected in ["2", "3", "4"] {
                assert_eq!(timed(sub.next()).await.unwrap().summary, expected);
            }
        }
        assert_eq!(timed(live.next()).await.unwrap().summary, "4");
    }

    #[tokio::test]
    async fn lagging_subscription_catches_up_from_the_store() {
        let log = log();
        let mut sub = log
            .subscribe("t#1".into(), only("tick"), None, None)
            .await
            .unwrap();
        let n = LIVE_CAPACITY * 2 + 10; // More than the live channel holds.
        for i in 0..n {
            log.append(NewEvent::new("t", "tick", i.to_string()))
                .await
                .unwrap();
            log.append(NewEvent::new("t", "noise", "x")).await.unwrap();
        }
        for i in 0..n {
            assert_eq!(timed(sub.next()).await.unwrap().summary, i.to_string());
        }
        log.append(NewEvent::new("t", "tick", "after"))
            .await
            .unwrap();
        assert_eq!(timed(sub.next()).await.unwrap().summary, "after");
    }

    /// SEC-2: replay is bounded however much history a subscriber asks for.
    #[tokio::test]
    async fn replay_is_clamped_for_tail_and_paged_for_since() {
        let log = log();
        let n = CATCH_UP_PAGE * 2 + 50;
        for i in 0..n {
            log.append(NewEvent::new("t", "tick", i.to_string()))
                .await
                .unwrap();
        }
        let tail = log
            .subscribe("t#1".into(), only("tick"), None, Some(usize::MAX))
            .await
            .unwrap();
        assert_eq!(tail.replayed(), MAX_TAIL);

        let mut since = log
            .subscribe("t#1".into(), only("tick"), Some(0), None)
            .await
            .unwrap();
        assert_eq!(since.replayed(), CATCH_UP_PAGE);
        log.append(NewEvent::new("t", "tick", "live"))
            .await
            .unwrap();
        for i in 0..n {
            assert!(since.backlog.len() <= CATCH_UP_PAGE);
            assert_eq!(timed(since.next()).await.unwrap().summary, i.to_string());
        }
        assert_eq!(timed(since.next()).await.unwrap().summary, "live");
    }

    #[tokio::test]
    async fn head_is_restored_and_summaries_are_compacted() {
        let mut store = Store::open_in_memory().unwrap();
        store.append(vec![NewEvent::new("t", "a", "old")]).unwrap();
        let log = log_over(store);
        assert_eq!(
            log.subscribe("t#1".into(), Filter::default(), None, None)
                .await
                .unwrap()
                .cursor,
            1
        );
        let event = log
            .append(NewEvent::new("t", "a", "line one\nline\ttwo\r\n"))
            .await
            .unwrap();
        assert_eq!(event.summary, "line one line two");
        let long = EventLog::compact(&"é".repeat(500));
        assert!(long.chars().count() == 200 && long.ends_with('…'));
        assert_eq!(EventLog::compact(&"x".repeat(200)), "x".repeat(200));
    }

    /// Group commit keeps the guarantees: every append is answered with its
    /// own event, ids are dense, and the live channel is in id order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_are_all_answered_and_published_in_id_order() {
        let log = log();
        let mut live = log
            .subscribe("t#1".into(), Filter::default(), None, None)
            .await
            .unwrap();
        let mut emitters = tokio::task::JoinSet::new();
        for emitter in 0..16 {
            let log = log.clone();
            emitters.spawn(async move {
                for i in 0..50 {
                    let summary = format!("{emitter}/{i}");
                    let event = log
                        .append(NewEvent::new("t", "tick", summary.clone()))
                        .await
                        .unwrap();
                    assert_eq!(event.summary, summary);
                }
            });
        }
        while let Some(done) = timed(emitters.join_next()).await {
            done.unwrap();
        }
        for id in 1..=800 {
            assert_eq!(timed(live.next()).await.unwrap().id, id);
        }
    }

    /// Shutdown: what was queued before `close` is committed; later appends fail.
    #[tokio::test]
    async fn close_flushes_queued_events_and_then_refuses_appends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("casca.db");
        let log = log_over(Store::open(&path).unwrap());
        for i in 0..100 {
            log.record(NewEvent::new("t", "tick", i.to_string())).await;
        }
        timed(log.close()).await;
        assert!(log.append(NewEvent::new("t", "late", "")).await.is_err());
        assert_eq!(Store::open(&path).unwrap().head().unwrap(), 100);
    }

    /// A batch that cannot be written fails its appends and is reported as
    /// a `storage.error` problem, which the store can still write.
    #[tokio::test]
    async fn a_failed_write_is_a_storage_problem() {
        let log = log_over(Store::open_in_memory().unwrap());
        timed(log.read(|store| store.execute_batch("DROP TABLE blobs")))
            .await
            .unwrap();
        let with_payload = NewEvent {
            payload: Some(serde_json::json!({"a": 1})),
            ..NewEvent::new("t#1", "note", "x")
        };
        let failed = timed(log.append(with_payload)).await.unwrap_err();
        assert!(
            format!("{failed:#}").contains("no such table: blobs"),
            "{failed:#}"
        );
        let problems = timed(log.read(|store| store.problems(None, 20)))
            .await
            .unwrap()
            .problems;
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].kind, "storage.error");
        assert!(
            problems[0]
                .summary
                .starts_with("writing a batch of 1 events failed: "),
            "{}",
            problems[0].summary
        );
    }
}

/// Where one append's time goes, without the socket: `cargo test --release -p
/// casca-core --lib breakdown -- --ignored --nocapture` (docs/benchmarks.md).
#[cfg(test)]
mod breakdown {
    use super::*;

    const N: u32 = 20_000;

    fn per_op(started: Instant) -> f64 {
        started.elapsed().as_secs_f64() * 1e6 / f64::from(N)
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn breakdown() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("inline.db")).unwrap();
        let started = Instant::now();
        for _ in 0..N {
            store
                .append(vec![NewEvent::new("b#1", "bench.tick", "one event")])
                .unwrap();
        }
        println!(
            "commit on the calling thread: {:.2} us/event",
            per_op(started)
        );
        // Events that write a rollup row: all in one trace, and each in a
        // trace of its own that is not new (the worst case).
        for (name, traced) in [
            (
                "one shared trace",
                &(|_| "shared".to_string()) as &dyn Fn(u32) -> String,
            ),
            ("a given random trace each", &|_| {
                format!("{:012x}", fastrand::u64(..) >> 16)
            }),
        ] {
            let mut store = Store::open(&dir.path().join(format!("{name}.db"))).unwrap();
            let started = Instant::now();
            for i in 0..N {
                let new = NewEvent {
                    trace_id: Some(traced(i)),
                    ..NewEvent::new("b#1", "bench.tick", "one event")
                };
                store.append(vec![new]).unwrap();
            }
            println!(
                "commit on the calling thread, {name}: {:.2} us/event",
                per_op(started)
            );
        }

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let log =
            Arc::new(EventLog::start(Store::open(&dir.path().join("log.db")).unwrap()).unwrap());
        runtime.block_on(async {
            let started = Instant::now();
            for _ in 0..N {
                log.append(NewEvent::new("b#1", "bench.tick", "one event"))
                    .await
                    .unwrap();
            }
            println!(
                "EventLog::append (hop + commit): {:.2} us/event",
                per_op(started)
            );
            let started = Instant::now();
            for _ in 0..N {
                log.read(|_store| Ok(())).await.unwrap();
            }
            println!(
                "storage-thread round trip, no SQL: {:.2} us/op",
                per_op(started)
            );
        });
    }
}
