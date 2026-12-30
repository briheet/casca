//! The views kept beside the log so that `debug.*` answers without scans:
//! per-trace rollups and the problem list, written in the same transaction
//! as each event; and the word index for search, filled in batches. Also the
//! bounded reads of them. Must not know about clients or the wire beyond the
//! `debug` result types.
//!
//! Hot path: event-log writes (`update_views` runs in every `Store::append`)

use anyhow::Result;
use casca_proto::Event;
use casca_proto::methods::debug::{Problem as Entry, ProblemsResult, Rollup, TraceStatus};
use rusqlite::{OptionalExtension, Transaction, params};

use super::{COLUMNS, CallEdge, Store};
use crate::problem::Problem;

/// Most words a search uses; the rest of the text is ignored.
const MAX_SEARCH_WORDS: usize = 8;

impl Store {
    /// Count `event` in its trace's rollup and record the problem it reports.
    /// A trace fails at its first event that reports a problem or whose kind
    /// ends in `.failed` or `.error` (the convention for clients' events).
    ///
    /// A trace whose only event is a plain one that `starts_trace` has no
    /// row: its rollup follows from that event (see `rollup`), and most
    /// traces are one emit, so this saves a random-key insert per event
    /// (docs/benchmarks.md). The row is made when a second event arrives,
    /// counting the first from `events`. So a trace with no row always is
    /// one ok event.
    pub(super) fn update_views(
        tx: &Transaction<'_>,
        event: &Event,
        starts_trace: bool,
        edge: CallEdge,
        problem: Option<&Problem>,
    ) -> Result<()> {
        let failed =
            problem.is_some() || event.kind.ends_with(".failed") || event.kind.ends_with(".error");
        let open = match edge {
            CallEdge::None => 0,
            CallEdge::Start => 1,
            CallEdge::End => -1,
        };
        let first_error = failed.then_some(event.id);
        if !(starts_trace && first_error.is_none() && open == 0) {
            let updated = tx
                .prepare_cached(
                    "UPDATE traces SET
                         last_ms = MAX(last_ms, ?2),
                         events = events + 1,
                         open_calls = open_calls + ?3,
                         first_error = COALESCE(first_error, ?4)
                     WHERE trace_id = ?1",
                )?
                .execute(params![event.trace_id, event.ts_ms, open, first_error])?;
            if updated == 0 {
                // The events before this one, if any, were plain: they add
                // no open call and no error.
                tx.prepare_cached(
                    "INSERT INTO traces (trace_id, start_ms, last_ms, events, open_calls, first_error)
                     SELECT ?1, MIN(ts_ms), MAX(ts_ms), COUNT(*), ?2, ?3 FROM events WHERE trace_id = ?1",
                )?
                .execute(params![event.trace_id, open, first_error])?;
            }
        }
        if let Some(problem) = problem {
            tx.prepare_cached(
                "INSERT INTO problems (key, kind, summary, count, first_ms, last_ms, trace_id, event_id)
                 VALUES (?1, ?2, ?3, 1, ?4, ?4, ?5, ?6)
                 ON CONFLICT (key) DO UPDATE SET
                     summary = excluded.summary,
                     count = count + 1,
                     last_ms = excluded.last_ms,
                     trace_id = excluded.trace_id,
                     event_id = excluded.event_id",
            )?
            .execute(params![
                problem.key(),
                problem.kind.as_str(),
                problem.summary,
                event.ts_ms,
                event.trace_id,
                event.id
            ])?;
        }
        Ok(())
    }

    /// Up to `limit` problems last seen after `since_ms`, most recent first.
    pub fn problems(&self, since_ms: Option<i64>, limit: usize) -> Result<ProblemsResult> {
        let mut statement = self.conn.prepare_cached(
            "SELECT kind, summary, count, first_ms, last_ms, trace_id, event_id FROM problems
             WHERE last_ms > ?1 ORDER BY last_ms DESC, event_id DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(
            params![since_ms.unwrap_or(i64::MIN), Self::sql_limit(limit, 1)],
            |row| {
                Ok(Entry {
                    kind: row.get(0)?,
                    summary: row.get(1)?,
                    count: row.get::<_, i64>(2)?.try_into().unwrap_or(0),
                    first_ms: row.get(3)?,
                    last_ms: row.get(4)?,
                    trace_id: row.get(5)?,
                    event_id: row.get(6)?,
                })
            },
        )?;
        let mut problems = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let more = problems.len() > limit;
        problems.truncate(limit);
        Ok(ProblemsResult { problems, more })
    }

    /// The trace whose id is `id`, or else the only one whose id starts
    /// with it.
    pub(crate) fn resolve_trace(&self, id: &str) -> Result<Option<String>> {
        // From `events` (its trace index), not `traces`: a trace of one
        // event has no row there.
        let mut statement = self.conn.prepare_cached(
            "SELECT DISTINCT trace_id FROM events WHERE trace_id >= ?1 ORDER BY trace_id LIMIT 2",
        )?;
        let found = statement
            .query_map([id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(match found.as_slice() {
            [first, ..] if first == id => Some(id.to_owned()),
            [only] if only.starts_with(id) => Some(only.clone()),
            [first, second] if first.starts_with(id) && !second.starts_with(id) => {
                Some(first.clone())
            }
            _ => None,
        })
    }

    /// Up to `limit` traces with calls still open, newest first, with how
    /// many are open.
    pub(crate) fn open_traces(&self, limit: usize) -> Result<Vec<(String, i64)>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT trace_id, open_calls FROM traces WHERE open_calls > 0 ORDER BY last_ms DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([i64::try_from(limit)?], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn rollup(&self, trace_id: &str) -> Result<Option<Rollup>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT start_ms, last_ms, events, open_calls, first_error FROM traces WHERE trace_id = ?1",
        )?;
        let row = statement.query_row([trace_id], |row| {
            let (start_ms, last_ms): (i64, i64) = (row.get(0)?, row.get(1)?);
            let first_error: Option<i64> = row.get(4)?;
            let status = match (first_error, row.get::<_, i64>(3)?) {
                (Some(_), _) => TraceStatus::Failed,
                (None, open) if open > 0 => TraceStatus::Running,
                (None, _) => TraceStatus::Ok,
            };
            Ok(Rollup {
                trace_id: trace_id.to_owned(),
                status,
                start_ms,
                duration_ms: last_ms.saturating_sub(start_ms),
                events: row.get::<_, i64>(2)?.try_into().unwrap_or(0),
                first_error,
            })
        });
        if let Some(rollup) = row.optional()? {
            return Ok(Some(rollup));
        }
        // No row: the trace is one ok event, or does not exist.
        let only = self.trace_events(trace_id, 2)?;
        Ok(match only.as_slice() {
            [event] => Some(Rollup {
                trace_id: trace_id.to_owned(),
                status: TraceStatus::Ok,
                start_ms: event.ts_ms,
                duration_ms: 0,
                events: 1,
                first_error: None,
            }),
            _ => None,
        })
    }

    /// The first `limit` events of exactly this trace, by id.
    pub fn trace_events(&self, trace_id: &str, limit: usize) -> Result<Vec<Event>> {
        let sql = format!("SELECT {COLUMNS} FROM events WHERE trace_id = ?1 ORDER BY id LIMIT ?2");
        let mut statement = self.conn.prepare_cached(&sql)?;
        let rows = statement.query_map(
            params![trace_id, Self::sql_limit(limit, 0)],
            Self::event_from_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Add up to `max` events after `done` to the word index, in one
    /// transaction. Returns the id of the last event now indexed.
    pub(crate) fn index_words(&mut self, done: i64, max: i64) -> Result<i64> {
        let limit = max;
        let tx = self.conn.transaction()?;
        let last: i64 = tx
            .prepare_cached(
                "SELECT COALESCE(MAX(id), ?1) FROM (SELECT id FROM events WHERE id > ?1 ORDER BY id LIMIT ?2)",
            )?
            .query_row(params![done, limit], |row| row.get(0))?;
        tx.prepare_cached(
            "INSERT INTO event_words (rowid, kind, actor, summary)
             SELECT id, kind, actor, summary FROM events WHERE id > ?1 AND id <= ?2",
        )?
        .execute(params![done, last])?;
        tx.prepare_cached("UPDATE event_words_done SET last_id = ?1")?
            .execute([last])?;
        tx.commit()?;
        Ok(last)
    }

    /// The id of the last event in the word index.
    pub(crate) fn words_done(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT last_id FROM event_words_done", [], |row| row.get(0))?)
    }

    /// The search text as an FTS5 query: each word as a quoted prefix, all
    /// required. `None` if the text has no word. Words are split as the
    /// index's tokenizer splits them, at anything not alphanumeric, so a
    /// word cannot carry query syntax.
    pub(crate) fn search_query(text: &str) -> Option<String> {
        let words: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .take(MAX_SEARCH_WORDS)
            .map(|w| format!("\"{w}\"*"))
            .collect();
        (!words.is_empty()).then(|| words.join(" "))
    }

    /// The newest `limit` indexed events that match `query` (from
    /// [`search_query`](Self::search_query)), newest first.
    pub(crate) fn search(&self, query: &str, limit: usize) -> Result<Vec<Event>> {
        let sql = format!(
            "SELECT {COLUMNS} FROM events WHERE id IN (
                 SELECT rowid FROM event_words WHERE event_words MATCH ?1 ORDER BY rowid DESC LIMIT ?2
             ) ORDER BY id DESC"
        );
        let mut statement = self.conn.prepare_cached(&sql)?;
        let rows = statement.query_map(
            params![query, Self::sql_limit(limit, 0)],
            Self::event_from_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// `limit + extra` as an SQL `LIMIT`.
    fn sql_limit(limit: usize, extra: usize) -> i64 {
        i64::try_from(limit.saturating_add(extra)).unwrap_or(i64::MAX)
    }
}
