//! The event store: one SQLite database (WAL). Owns the schema and its
//! migrations, the file modes, and the SQL of events and payloads; the views
//! kept beside them are in `views`. Event rows stay small; payloads live in a
//! content-addressed `blobs` table. Synchronous:
//! only the event log's storage thread calls it. Must not know about
//! subscribers, clients or the wire.
//!
//! Hot path: event-log writes (`Store::append`)

use std::fs::{OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use casca_proto::{Event, Filter};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params, params_from_iter};
use serde_json::Value;

use crate::problem::Problem;

mod views;

const COLUMNS: &str =
    "id, ts_ms, trace_id, parent_id, actor, kind, summary, payload_hash, payload_size";

/// Schema migrations; entry `n` takes the database from version `n` to
/// `n + 1` (`PRAGMA user_version`). Never edit an entry once released:
/// append a new one.
///
/// `events` has no AUTOINCREMENT: a commit writes one page less (no
/// `sqlite_sequence` update). Ids stay dense and increasing because rows
/// are never deleted (DB-5): a new id is the largest one plus 1.
const MIGRATIONS: &[&str] = &["CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        ts_ms INTEGER NOT NULL,
        trace_id TEXT NOT NULL,
        parent_id INTEGER,
        actor TEXT NOT NULL,
        kind TEXT NOT NULL,
        summary TEXT NOT NULL,
        payload_hash TEXT,
        payload_size INTEGER
    );
    CREATE TABLE blobs (hash TEXT PRIMARY KEY, data BLOB NOT NULL) WITHOUT ROWID;
    CREATE INDEX events_kind ON events (kind, id);
    CREATE INDEX events_trace ON events (trace_id, id);
    CREATE TABLE traces (
        trace_id TEXT PRIMARY KEY,
        start_ms INTEGER NOT NULL,
        last_ms INTEGER NOT NULL,
        events INTEGER NOT NULL,
        open_calls INTEGER NOT NULL,
        first_error INTEGER
    ) WITHOUT ROWID;
    CREATE TABLE problems (
        key TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        summary TEXT NOT NULL,
        count INTEGER NOT NULL,
        first_ms INTEGER NOT NULL,
        last_ms INTEGER NOT NULL,
        trace_id TEXT NOT NULL,
        event_id INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE INDEX problems_last ON problems (last_ms);
    CREATE VIRTUAL TABLE event_words USING fts5(
        kind, actor, summary, content='', detail=none, columnsize=0
    );
    CREATE TABLE event_words_done (id INTEGER PRIMARY KEY CHECK (id = 1), last_id INTEGER NOT NULL);
    INSERT INTO event_words_done VALUES (1, 0);"];

/// Most distinct values of a prefix that `query` walks one by one; past it
/// the prefix is one range scan whose rows SQLite sorts by id.
const MAX_PREFIX_VALUES: usize = 64;

/// The actor of the events the core writes about itself.
pub(crate) const CORE_ACTOR: &str = "core";

/// An event to append. `summary` is stored as given: the event log compacts it.
#[derive(Debug, Default, Clone)]
pub(crate) struct NewEvent {
    pub(crate) actor: String,
    pub(crate) kind: String,
    pub(crate) summary: String,
    pub(crate) payload: Option<Value>,
    pub(crate) trace_id: Option<String>,
    pub(crate) parent_id: Option<i64>,
    /// What the event does to its trace's count of calls in progress.
    pub(crate) edge: CallEdge,
    /// The problem this event reports, recorded in the same transaction.
    pub(crate) problem: Option<Box<Problem>>,
}

/// A trace is `running` while it has more `rpc.call` events (`Start`) than
/// `rpc.result` events (`End`). Set by the router, never by a client, so a
/// client cannot leave a trace running by emitting those kinds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallEdge {
    #[default]
    None,
    Start,
    End,
}

impl NewEvent {
    pub(crate) fn new(actor: impl Into<String>, kind: &str, summary: impl Into<String>) -> Self {
        NewEvent {
            actor: actor.into(),
            kind: kind.into(),
            summary: summary.into(),
            ..Default::default()
        }
    }
}

/// What `Store::inspect` found.
#[derive(Debug)]
pub struct Health {
    /// The first line of `PRAGMA quick_check`: `ok` if nothing is wrong.
    pub quick_check: String,
    pub schema_version: usize,
    /// The newest schema version this binary knows.
    pub latest_schema_version: usize,
    /// The database file and its `-wal` and `-shm` companions that exist,
    /// with their permission bits.
    pub modes: Vec<(PathBuf, u32)>,
}

#[derive(Debug)]
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open or create the database at `path`. The file and its `-wal` and
    /// `-shm` companions are private to the owner (SEC-4).
    pub fn open(path: &Path) -> Result<Self> {
        // Created 0600 before SQLite sees it; SQLite gives `-wal` and `-shm`
        // the mode of the main file. Files of older versions are tightened.
        OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)?;
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            if file.exists() {
                std::fs::set_permissions(&file, Permissions::from_mode(0o600))?;
            }
        }
        Self::init(Connection::open(path)?, "wal")
    }

    /// Check the database at `path` read-only, without creating or
    /// migrating it, for `casca doctor`. Safe while a daemon uses it (WAL
    /// readers do not block the writer).
    pub fn inspect(path: &Path) -> Result<Health> {
        let mut modes = Vec::new();
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            if let Ok(meta) = std::fs::metadata(&file) {
                modes.push((file, meta.permissions().mode() & 0o777));
            }
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening {}", path.display()))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let quick_check: String = conn.pragma_query_value(None, "quick_check", |row| row.get(0))?;
        Ok(Health {
            quick_check,
            schema_version: usize::try_from(version).context("negative schema version")?,
            latest_schema_version: MIGRATIONS.len(),
            modes,
        })
    }

    #[cfg(test)]
    pub(crate) fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, "memory")
    }

    /// Run SQL directly, to break the store in a test.
    #[cfg(test)]
    pub(crate) fn execute_batch(&self, sql: &str) -> Result<()> {
        Ok(self.conn.execute_batch(sql)?)
    }

    /// Set and verify the pragmas (DB-3), then migrate (DB-4).
    fn init(mut conn: Connection, journal: &str) -> Result<Self> {
        let mode: String =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        ensure!(
            mode == journal,
            "journal_mode is `{mode}`, expected `{journal}`"
        );
        // NORMAL in WAL: a commit survives a crash of the process, and the
        // database stays consistent on power loss, which may lose the last commits.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let synchronous: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
        ensure!(
            synchronous == 1,
            "synchronous is {synchronous}, expected 1 (NORMAL)"
        );

        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let version = usize::try_from(version).context("negative schema version")?;
        if version > MIGRATIONS.len() {
            bail!(
                "the database has schema version {version}, but this binary only knows up to {}; \
                 use a newer casca or a different home directory",
                MIGRATIONS.len()
            );
        }
        for (done, migration) in MIGRATIONS.iter().enumerate().skip(version) {
            let tx = conn.transaction()?;
            tx.execute_batch(migration)
                .with_context(|| format!("migrating to schema version {}", done + 1))?;
            tx.pragma_update(None, "user_version", i64::try_from(done + 1)?)?;
            tx.commit()?;
        }
        Ok(Store { conn })
    }

    /// Append `batch` in one transaction (group commit): all of it is
    /// stored, with ascending ids in the given order, or none of it.
    ///
    /// The trace id is the given one, else the parent's, else a new random
    /// one. That rule lives here because the parent may be an earlier event
    /// of the same batch, visible only inside the transaction.
    pub(crate) fn append(&mut self, batch: Vec<NewEvent>) -> Result<Vec<Event>> {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        let tx = self.conn.transaction()?;
        let mut events = Vec::with_capacity(batch.len());
        for new in batch {
            let inherited = match (new.trace_id.filter(|t| !t.is_empty()), new.parent_id) {
                (Some(trace_id), _) => Some(trace_id),
                (None, Some(parent)) => tx
                    .prepare_cached("SELECT trace_id FROM events WHERE id = ?1")?
                    .query_row([parent], |row| row.get(0))
                    .optional()?,
                (None, None) => None,
            };
            // A new trace starts with this event (see `update_views`).
            let starts_trace = inherited.is_none();
            let trace_id = inherited.unwrap_or_else(Self::new_trace_id);
            let (payload_hash, payload_size) = match &new.payload {
                Some(payload) => {
                    let bytes = serde_json::to_vec(payload)?;
                    let hash = blake3::hash(&bytes).to_hex().to_string();
                    tx.prepare_cached("INSERT OR IGNORE INTO blobs (hash, data) VALUES (?1, ?2)")?
                        .execute(params![hash, bytes])?;
                    (Some(hash), Some(bytes.len() as u64))
                }
                None => (None, None),
            };
            let size = payload_size.and_then(|s| i64::try_from(s).ok());
            let (edge, problem) = (new.edge, new.problem);
            tx.prepare_cached(
                "INSERT INTO events (ts_ms, trace_id, parent_id, actor, kind, summary, payload_hash, payload_size)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?
            .execute(params![ts_ms, trace_id, new.parent_id, new.actor, new.kind, new.summary, payload_hash, size])?;
            let event = Event {
                id: tx.last_insert_rowid(),
                ts_ms,
                trace_id,
                parent_id: new.parent_id,
                actor: new.actor,
                kind: new.kind,
                summary: new.summary,
                payload_hash,
                payload_size,
            };
            Self::update_views(&tx, &event, starts_trace, edge, problem.as_deref())?;
            events.push(event);
        }
        tx.commit()?;
        Ok(events)
    }

    /// The trace id for an event that has neither its own nor a parent's.
    fn new_trace_id() -> String {
        format!("{:012x}", fastrand::u64(..) >> 16)
    }

    /// The SQL for one index walk of [`query`](Self::query) and its
    /// parameters. `exact` is a value the first filtered column must equal
    /// (one value of its prefix range), which lets the `(column, id)` index
    /// deliver rows in id order without a sort. A prefix filter is a range
    /// on an indexed column (`p <= x < end(p)`), never a function of the
    /// column, so that an index can serve it.
    fn query_sql(
        filter: &Filter,
        exact: Option<&str>,
        after_id: Option<i64>,
        limit: usize,
        last: bool,
    ) -> (String, Vec<Sql>) {
        let mut sql = format!("SELECT {COLUMNS} FROM events WHERE id > ?1");
        let mut params = vec![Sql::Integer(after_id.unwrap_or(0))];
        let mut exact = exact;
        for (column, prefix) in Self::prefixes(filter) {
            if let Some(value) = exact.take() {
                params.push(Sql::Text(value.into()));
                sql.push_str(&format!(" AND {column} = ?{}", params.len()));
                continue;
            }
            params.push(Sql::Text(prefix.into()));
            sql.push_str(&format!(" AND {column} >= ?{}", params.len()));
            if let Some(end) = Self::prefix_end(prefix) {
                params.push(Sql::Text(end));
                sql.push_str(&format!(" AND {column} < ?{}", params.len()));
            }
        }
        params.push(Sql::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        sql.push_str(&format!(
            " ORDER BY id {} LIMIT ?{}",
            if last { "DESC" } else { "ASC" },
            params.len()
        ));
        (sql, params)
    }

    /// The filter's non-empty prefixes with their columns, kind first.
    fn prefixes(filter: &Filter) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("kind", &filter.kind_prefix),
            ("trace_id", &filter.trace_id),
        ]
        .into_iter()
        .filter_map(|(column, prefix)| Some((column, prefix.as_deref().filter(|p| !p.is_empty())?)))
    }

    /// The distinct values of `column` that start with `prefix`, in order,
    /// one index seek each; `None` if there are more than `MAX_PREFIX_VALUES`.
    fn prefix_values(&self, column: &str, prefix: &str) -> Result<Option<Vec<String>>> {
        let end = Self::prefix_end(prefix);
        let next = format!(
            "SELECT {column} FROM events WHERE {column} > ?1 AND (?2 IS NULL OR {column} < ?2) ORDER BY {column} LIMIT 1"
        );
        let mut next = self.conn.prepare_cached(&next)?;
        // The prefix itself may be a value, which `>` skips.
        let itself = format!("SELECT 1 FROM events WHERE {column} = ?1 LIMIT 1");
        let mut values = Vec::new();
        if self.conn.prepare_cached(&itself)?.exists([prefix])? {
            values.push(prefix.to_owned());
        }
        let mut after = prefix.to_owned();
        while let Some(value) = next
            .query_row(params![after, end], |row| row.get::<_, String>(0))
            .optional()?
        {
            if values.len() == MAX_PREFIX_VALUES {
                return Ok(None);
            }
            values.push(value.clone());
            after = value;
        }
        Ok(Some(values))
    }

    /// The smallest string greater than every string starting with `prefix`
    /// (in code-point order, which is SQLite's byte order for UTF-8).
    /// `None` if there is none.
    fn prefix_end(prefix: &str) -> Option<String> {
        let mut end = prefix.to_owned();
        while let Some(last) = end.pop() {
            if let Some(next) =
                (u32::from(last) + 1..=u32::from(char::MAX)).find_map(char::from_u32)
            {
                end.push(next);
                return Some(end);
            }
        }
        None
    }

    /// Matching events with id > `after_id`, ascending. With `last`, the last
    /// `limit` matches (still ascending); otherwise the first `limit`.
    pub fn query(
        &self,
        filter: &Filter,
        after_id: Option<i64>,
        limit: usize,
        last: bool,
    ) -> Result<Vec<Event>> {
        // A range on the first filtered column would need a sort by id:
        // walk each of its values by index instead and merge (DB-2).
        let values = match Self::prefixes(filter).next() {
            Some((column, prefix)) => self.prefix_values(column, prefix)?,
            None => None,
        };
        let walks: Vec<Option<&str>> = match &values {
            Some(values) => values.iter().map(|v| Some(v.as_str())).collect(),
            None => vec![None],
        };
        let mut events = Vec::new();
        for exact in walks {
            let (sql, params) = Self::query_sql(filter, exact, after_id, limit, last);
            let mut statement = self.conn.prepare_cached(&sql)?;
            let rows = statement.query_map(params_from_iter(params), Self::event_from_row)?;
            for row in rows {
                events.push(row?);
            }
        }
        if last {
            events.sort_unstable_by_key(|e: &Event| std::cmp::Reverse(e.id));
        } else {
            events.sort_unstable_by_key(|e: &Event| e.id);
        }
        events.truncate(limit);
        if last {
            events.reverse();
        }
        Ok(events)
    }

    /// The event and its payload (if it has one).
    pub(crate) fn get(&self, id: i64) -> Result<Option<(Event, Option<Value>)>> {
        let sql = format!("SELECT {COLUMNS} FROM events WHERE id = ?1");
        let Some(event) = self
            .conn
            .query_row(&sql, [id], Self::event_from_row)
            .optional()?
        else {
            return Ok(None);
        };
        let payload = match &event.payload_hash {
            Some(hash) => {
                let data = self.blob(hash)?.context("payload of an event is missing")?;
                Some(serde_json::from_slice(&data)?)
            }
            None => None,
        };
        Ok(Some((event, payload)))
    }

    /// The payload with this hash, as stored (JSON bytes).
    pub(crate) fn blob(&self, hash: &str) -> Result<Option<Vec<u8>>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT data FROM blobs WHERE hash = ?1")?;
        Ok(statement.query_row([hash], |row| row.get(0)).optional()?)
    }

    /// Id of the newest event; 0 for an empty log. Also the number of
    /// events: ids are dense, because the log is append-only and a failed
    /// transaction gives its ids back.
    pub(crate) fn head(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |row| {
                row.get(0)
            })?)
    }

    /// An event from a row of [`COLUMNS`].
    fn event_from_row(row: &Row<'_>) -> rusqlite::Result<Event> {
        Ok(Event {
            id: row.get(0)?,
            ts_ms: row.get(1)?,
            trace_id: row.get(2)?,
            parent_id: row.get(3)?,
            actor: row.get(4)?,
            kind: row.get(5)?,
            summary: row.get(6)?,
            payload_hash: row.get(7)?,
            payload_size: row
                .get::<_, Option<i64>>(8)?
                .and_then(|s| u64::try_from(s).ok()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::problem::ProblemKind;
    use casca_proto::methods::debug::TraceStatus;
    use serde_json::json;

    fn ev(kind: &str, summary: &str) -> NewEvent {
        NewEvent::new("t#1", kind, summary)
    }

    fn one(store: &mut Store, new: NewEvent) -> Event {
        store.append(vec![new]).unwrap().remove(0)
    }

    #[test]
    fn trace_id_generated_inherited_or_explicit_also_within_one_batch() {
        let mut store = Store::open_in_memory().unwrap();
        let batch = vec![
            ev("a", "root"),
            NewEvent {
                parent_id: Some(1),
                ..ev("a", "child")
            },
            NewEvent {
                parent_id: Some(1),
                trace_id: Some("abc".into()),
                ..ev("a", "explicit")
            },
            NewEvent {
                parent_id: Some(9999),
                ..ev("a", "orphan")
            },
        ];
        let events = store.append(batch).unwrap();
        let [root, child, explicit, orphan] = events.as_slice() else {
            panic!("four events")
        };
        assert_eq!(
            events.iter().map(|e| e.id).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(root.trace_id.len(), 12);
        assert!(root.trace_id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            (&child.trace_id, child.parent_id),
            (&root.trace_id, Some(root.id))
        );
        assert_eq!(explicit.trace_id, "abc");
        assert_eq!(orphan.trace_id.len(), 12);
        assert_ne!(orphan.trace_id, root.trace_id);
        assert_eq!(store.get(child.id).unwrap().unwrap().0, *child);
        assert_eq!(store.head().unwrap(), 4);
    }

    #[test]
    fn payloads_are_content_addressed_and_deduplicated() {
        let mut store = Store::open_in_memory().unwrap();
        let payload = json!({"windows": [1, 2, 3]});
        let a = one(
            &mut store,
            NewEvent {
                payload: Some(payload.clone()),
                ..ev("a", "1")
            },
        );
        let b = one(
            &mut store,
            NewEvent {
                payload: Some(payload.clone()),
                ..ev("a", "2")
            },
        );
        let c = one(
            &mut store,
            NewEvent {
                payload: Some(json!("other")),
                ..ev("a", "3")
            },
        );
        let none = one(&mut store, ev("a", "4"));

        let bytes = serde_json::to_vec(&payload).unwrap();
        assert_eq!(
            a.payload_hash.as_deref(),
            Some(blake3::hash(&bytes).to_hex().as_str())
        );
        assert_eq!(a.payload_size, Some(bytes.len() as u64));
        assert_eq!(a.payload_hash, b.payload_hash);
        assert_ne!(a.payload_hash, c.payload_hash);
        assert_eq!((none.payload_hash.clone(), none.payload_size), (None, None));

        let blobs: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(blobs, 2);
        assert_eq!(store.get(b.id).unwrap().unwrap().1, Some(payload));
        assert_eq!(store.get(none.id).unwrap().unwrap().1, None);
        assert!(store.get(9999).unwrap().is_none());
    }

    fn filter(kind: Option<&str>, trace: Option<&str>) -> Filter {
        Filter {
            kind_prefix: kind.map(|k| casca_proto::Name::new(k).unwrap()),
            trace_id: trace.map(|t| casca_proto::Name::new(t).unwrap()),
        }
    }

    #[test]
    fn query_filters_pages_and_last() {
        let mut store = Store::open_in_memory().unwrap();
        for i in 0..10 {
            let kind = if i % 2 == 0 {
                "win.focus"
            } else {
                "app.launch"
            };
            one(
                &mut store,
                NewEvent {
                    trace_id: Some(format!("t{}", i % 3)),
                    ..ev(kind, &i.to_string())
                },
            );
        }
        let ids = |filter: &Filter, after, limit, last| -> Vec<i64> {
            store
                .query(filter, after, limit, last)
                .unwrap()
                .iter()
                .map(|e| e.id)
                .collect()
        };
        let (all, win) = (Filter::default(), filter(Some("win."), None));
        assert_eq!(ids(&all, None, 3, false), [1, 2, 3]);
        assert_eq!(ids(&all, None, 3, true), [8, 9, 10]);
        assert_eq!(ids(&all, Some(8), 100, false), [9, 10]);
        assert_eq!(ids(&win, None, 100, false), [1, 3, 5, 7, 9]);
        assert_eq!(ids(&win, Some(3), 2, true), [7, 9]);
        assert_eq!(
            ids(&filter(Some("win"), Some("t0")), None, 100, false),
            [1, 7]
        );
        // Prefix match is literal: `%` and `_` are not wildcards.
        assert!(ids(&filter(Some("w_"), None), None, 100, false).is_empty());
        assert_eq!(store.head().unwrap(), 10);
    }

    #[test]
    fn prefix_end_bounds_exactly_the_strings_with_the_prefix() {
        assert_eq!(Store::prefix_end("win.").as_deref(), Some("win/"));
        assert_eq!(Store::prefix_end("a\u{10FFFF}").as_deref(), Some("b"));
        assert_eq!(Store::prefix_end("\u{D7FF}").as_deref(), Some("\u{E000}"));
        assert_eq!(Store::prefix_end("\u{10FFFF}"), None);
    }

    /// DB-2: the tail, kind-prefix and trace queries are index searches.
    #[test]
    fn queries_use_an_index_instead_of_scanning() {
        let store = Store::open_in_memory().unwrap();
        let plan = |filter: &Filter, exact: Option<&str>, last| -> String {
            let (sql, params) = Store::query_sql(filter, exact, None, 20, last);
            let mut statement = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let rows = statement
                .query_map(params_from_iter(params), |row| row.get::<_, String>(3))
                .unwrap();
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("; ")
        };
        let tail = plan(&Filter::default(), None, true);
        assert!(
            tail.starts_with("SEARCH events USING INTEGER PRIMARY KEY (rowid>?)"),
            "{tail}"
        );
        // A prefix is walked one value at a time, each in id order.
        let kind = plan(&filter(Some("win."), Some("t")), Some("win.focus"), true);
        assert!(
            kind.starts_with("SEARCH events USING INDEX events_kind (kind=? AND id>?)"),
            "{kind}"
        );
        let trace = plan(&filter(None, Some("abc")), Some("abcdef"), false);
        assert!(
            trace.starts_with("SEARCH events USING INDEX events_trace (trace_id=? AND id>?)"),
            "{trace}"
        );
        for p in [&tail, &kind, &trace] {
            assert!(!p.contains("TEMP B-TREE"), "a sort: {p}");
        }
        println!("tail:  {tail}\nkind:  {kind}\ntrace: {trace}");
    }

    /// `inspect` writes nothing: it works on a read-only file, reports the
    /// files' modes, and does not create a missing database.
    #[test]
    fn inspect_is_read_only_and_reports_modes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("casca.db");
        assert!(Store::inspect(&path).is_err());
        assert!(!path.exists());
        let mut store = Store::open(&path).unwrap();
        one(&mut store, ev("a", "1"));
        drop(store);
        std::fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        let health = Store::inspect(&path).unwrap();
        assert_eq!(health.quick_check, "ok");
        assert_eq!(health.modes.first(), Some(&(path.clone(), 0o400)));
    }

    /// SEC-4, DB-3, DB-4 on a database file.
    #[test]
    fn file_is_private_wal_versioned_and_refuses_a_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("casca.db");
        // A file left world-readable by an older version is tightened.
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let mut store = Store::open(&path).unwrap();
        one(&mut store, ev("a", "1"));
        for suffix in ["", "-wal", "-shm"] {
            let file = format!("{}{suffix}", path.display());
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{file}");
        }
        let journal: String = store
            .conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let latest = i64::try_from(MIGRATIONS.len()).unwrap();
        assert_eq!((journal.as_str(), version), ("wal", latest));

        // Reopening keeps the data; a newer schema version is refused.
        store
            .conn
            .pragma_update(None, "user_version", latest + 1)
            .unwrap();
        drop(store);
        let error = Store::open(&path).unwrap_err().to_string();
        assert!(
            error.contains(&format!("schema version {}", latest + 1))
                && error.contains(&format!("only knows up to {latest}")),
            "{error}"
        );
    }

    /// The rollup counts every event, is running while a call is open, and
    /// fails at the first error; problems with one key are one entry.
    #[test]
    fn views_follow_calls_errors_and_repeats() {
        let mut store = Store::open_in_memory().unwrap();
        let start = NewEvent {
            trace_id: Some("t1".into()),
            edge: CallEdge::Start,
            ..ev("rpc.call", "a.b -> p")
        };
        store.append(vec![start]).unwrap();
        let status = |store: &Store| store.rollup("t1").unwrap().unwrap().status;
        assert_eq!(status(&store), TraceStatus::Running);
        let end = NewEvent {
            trace_id: Some("t1".into()),
            edge: CallEdge::End,
            ..ev("rpc.result", "a.b ok 1ms")
        };
        store.append(vec![end]).unwrap();
        assert_eq!(status(&store), TraceStatus::Ok);
        let failing = |n: &str| NewEvent {
            trace_id: Some("t1".into()),
            problem: Some(Problem::new(
                ProblemKind::CallFailed,
                "a.b -1",
                format!("failure {n}"),
            )),
            ..ev("rpc.result", "a.b error")
        };
        let failed = store.append(vec![failing("1"), failing("2")]).unwrap();
        let rollup = store.rollup("t1").unwrap().unwrap();
        assert_eq!(
            (rollup.status, rollup.events, rollup.first_error),
            (TraceStatus::Failed, 4, Some(failed[0].id))
        );
        let problems = store.problems(None, 20).unwrap().problems;
        assert_eq!(problems.len(), 1);
        assert_eq!(
            (
                problems[0].count,
                problems[0].summary.as_str(),
                problems[0].event_id
            ),
            (2, "failure 2", failed[1].id)
        );
        // A client's own `*.failed` event fails its trace, without a problem.
        store
            .append(vec![NewEvent {
                trace_id: Some("t2".into()),
                ..ev("task.failed", "x")
            }])
            .unwrap();
        assert_eq!(
            store.rollup("t2").unwrap().unwrap().status,
            TraceStatus::Failed
        );
        assert_eq!(store.problems(None, 20).unwrap().problems.len(), 1);
        // A unique prefix names a trace; an ambiguous one does not.
        assert_eq!(store.resolve_trace("t").unwrap(), None);
        assert_eq!(store.resolve_trace("t2").unwrap().as_deref(), Some("t2"));
        // A trace of one plain event has no row, and the same rollup as if it had.
        let single = one(&mut store, ev("note", "x"));
        let rows: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM traces", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2);
        assert_eq!(
            store
                .resolve_trace(single.trace_id.get(..4).unwrap())
                .unwrap(),
            Some(single.trace_id.clone())
        );
        let rollup = store.rollup(&single.trace_id).unwrap().unwrap();
        assert_eq!(
            (rollup.status, rollup.events, rollup.start_ms),
            (TraceStatus::Ok, 1, single.ts_ms)
        );
        // Its second event counts the first.
        store
            .append(vec![NewEvent {
                parent_id: Some(single.id),
                ..ev("note", "y")
            }])
            .unwrap();
        assert_eq!(store.rollup(&single.trace_id).unwrap().unwrap().events, 2);
        assert_eq!(store.rollup("nope").unwrap(), None);
    }

    /// Search reads the word index, which trails the log until caught up.
    #[test]
    fn search_finds_only_indexed_words_newest_first() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .append(vec![
                ev("window.focused", "Terminal"),
                ev("note", "focus lost"),
                ev("window.closed", "Mail"),
            ])
            .unwrap();
        let query = Store::search_query("window").unwrap();
        assert!(
            store.search(&query, 10).unwrap().is_empty(),
            "not indexed yet"
        );
        assert_eq!(store.index_words(0, 2).unwrap(), 2);
        assert_eq!(store.index_words(2, 2).unwrap(), 3);
        assert_eq!(store.words_done().unwrap(), 3);
        let kinds: Vec<String> = store
            .search(&query, 10)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(kinds, ["window.closed", "window.focused"]);
        // Words are prefixes and all required; query syntax is not passed on.
        let focus = Store::search_query("focus").unwrap();
        assert_eq!(store.search(&focus, 10).unwrap().len(), 2);
        let both = Store::search_query("window term").unwrap();
        assert_eq!(store.search(&both, 10).unwrap().len(), 1);
        assert_eq!(
            Store::search_query("\"(*) OR NEAR"),
            Some("\"OR\"* \"NEAR\"*".into())
        );
        assert_eq!(Store::search_query("--"), None);
    }
}
