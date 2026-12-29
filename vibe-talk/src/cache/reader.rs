//! The two read-only connections, and the queries they run.
//!
//! Each query here is plain SQL against one connection; the generation and epoch checks that
//! decide whether its answer may be served are in [`super::MessageCache::read`], around it.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use rusqlite::{params, Connection, InterruptHandle, OpenFlags, OptionalExtension as _};

use super::coverage::{Head, Interval, Source};
use super::rows::{self, CachedMessage, ChanKey, Scope};
use super::schema::{apply_per_open, sqlite_code};
use super::shadow::{Query, View};
use super::{
    search, Account, CacheError, CarriedTranscript, Counts, ThreadFact, ThreadFactReply,
    ThreadRecord,
};
use crate::classification::Excluded;
use crate::model::{MessageId, UserId};

/// Two read-only connections. A read takes whichever is free.
pub(crate) struct Readers {
    connections: [Mutex<Connection>; 2],
    interrupts: [InterruptHandle; 2],
}

impl Readers {
    pub(crate) fn open(path: &Path) -> Result<Self, CacheError> {
        Self::open_with(path, OpenFlags::empty())
    }

    /// The same two connections onto a shared-cache in-memory database
    /// (`#2846 serve-off-upstream-first`): read-only by `query_only`, as a
    /// read-only open is refused a memory database it did not create.
    pub(crate) fn open_uri(uri: &str) -> Result<Self, CacheError> {
        Self::open_with(
            Path::new(uri),
            OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
    }

    fn open_with(path: &Path, extra: OpenFlags) -> Result<Self, CacheError> {
        let open = || -> Result<Connection, CacheError> {
            let connection = Connection::open_with_flags(
                path,
                (if extra.is_empty() {
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                } else {
                    extra
                }) | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|e| CacheError::Sqlite(sqlite_code(&e)))?;
            apply_per_open(&connection).map_err(|e| CacheError::Sqlite(sqlite_code(&e)))?;
            connection
                .pragma_update(None, "query_only", "ON")
                .map_err(|e| CacheError::Sqlite(sqlite_code(&e)))?;
            Ok(connection)
        };
        let first = open()?;
        let second = open()?;
        let interrupts = [first.get_interrupt_handle(), second.get_interrupt_handle()];
        Ok(Self {
            connections: [Mutex::new(first), Mutex::new(second)],
            interrupts,
        })
    }

    pub(crate) fn with<T>(
        &self,
        mut work: impl FnMut(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        // A shared-cache table lock answers SQLITE_LOCKED, which the busy
        // timeout does not absorb: the statement is run again, briefly,
        // rather than surfacing the lock (`#2846` D1).
        for attempt in 0..100 {
            let result = {
                let mut ran = None;
                for slot in &self.connections {
                    if let Ok(connection) = slot.try_lock() {
                        ran = Some(work(&connection));
                        break;
                    }
                }
                match ran {
                    Some(result) => result,
                    None => {
                        let connection = self.connections[0]
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        work(&connection)
                    }
                }
            };
            match result {
                Err(error) if attempt < 99 && locked_or_busy(&error) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                result => return result,
            }
        }
        unreachable!("the retry loop returns on its last attempt")
    }

    /// Occupied bytes of the database: page_count × page_size. The memory
    /// backing's `bytes_on_disk` (`#2846` D1).
    pub(crate) fn occupied_bytes(&self) -> u64 {
        self.with(|connection| {
            let pages: i64 = connection.query_row("PRAGMA page_count", [], |row| row.get(0))?;
            let size: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
            Ok(pages.max(0) as u64 * size.max(0) as u64)
        })
        .unwrap_or(0)
    }

    /// Interrupt whatever statement either connection is running.
    pub(crate) fn interrupt_all(&self) {
        for handle in &self.interrupts {
            handle.interrupt();
        }
    }

    /// Run `work` on each connection in turn: the per-open assertion checks both.
    #[cfg(test)]
    pub(crate) fn each<T>(
        &self,
        mut work: impl FnMut(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Vec<T>> {
        self.connections
            .iter()
            .map(|slot| work(&slot.lock().unwrap_or_else(PoisonError::into_inner)))
            .collect()
    }
}

/// Whether SQLite refused the statement for a lock another connection holds.
pub(crate) fn locked_or_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseLocked | rusqlite::ErrorCode::DatabaseBusy
            )
    )
}

/// The interned id of a channel, if it has one.
pub(crate) fn chan_id(connection: &Connection, chan: &ChanKey) -> rusqlite::Result<Option<i64>> {
    Ok(chan_row(connection, chan)?.map(|(id, _)| id))
}

/// The interned id of a channel, and the latest drop of an offer for it the file records.
fn chan_row(
    connection: &Connection,
    chan: &ChanKey,
) -> rusqlite::Result<Option<(i64, Option<i64>)>> {
    connection
        .query_row(
            "SELECT chan, dropped_ms FROM channel WHERE provider_key = ?1 AND channel_id = ?2",
            params![chan.provider_key, chan.channel_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
}

/// The latest drop of an offer for `chan` the file records. `#603 server-side-search`.
pub(crate) fn dropped_ms(connection: &Connection, chan: &ChanKey) -> rusqlite::Result<Option<i64>> {
    Ok(chan_row(connection, chan)?.and_then(|(_, dropped)| dropped))
}

/// Whether anything held of `chan` is in doubt after the latest drop of an offer for it, the
/// file's or `memory`'s: a row observed no later, or a head whose scope's newest end was last read
/// no later. Nothing held is nothing in doubt.
pub(crate) fn in_doubt(
    connection: &Connection,
    chan: &ChanKey,
    memory: Option<i64>,
) -> rusqlite::Result<bool> {
    let snapshot = connection.unchecked_transaction()?;
    let Some((chan_id, file)) = chan_row(&snapshot, chan)? else {
        return Ok(false);
    };
    let dropped = match (file, memory) {
        (Some(a), Some(b)) => a.max(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return Ok(false),
    };
    let doubt = snapshot.query_row(
        "SELECT EXISTS (SELECT 1 FROM message WHERE chan = ?1 AND observed_ms <= ?2)
             OR EXISTS (SELECT 1 FROM scope_head
                        WHERE chan = ?1 AND COALESCE(checked_ms, head_listed_ms) <= ?2)",
        params![chan_id, dropped],
        |row| row.get(0),
    )?;
    snapshot.finish()?;
    Ok(doubt)
}

pub(super) const MESSAGE_COLUMNS: &str =
    "m.message_id, m.author_id, m.author, m.author_is_bot, m.reply_to,
     m.content, m.extra, m.created_ms, m.observed_ms, m.content_partial";

pub(super) fn cached(channel_id: &str, row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedMessage> {
    let message = rows::reconstruct(
        channel_id,
        &row.get::<_, String>(0)?,
        &row.get::<_, String>(1)?,
        &row.get::<_, String>(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        &row.get::<_, String>(6)?,
    );
    Ok(CachedMessage {
        message,
        created_ms: row.get(7)?,
        observed_ms: row.get(8)?,
        content_partial: row.get(9)?,
        vouched_ms: None,
    })
}

/// A row read through one scope: [`MESSAGE_COLUMNS`], then that membership's `vouched_ms`.
pub(super) fn scoped(channel_id: &str, row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedMessage> {
    Ok(CachedMessage {
        vouched_ms: row.get(10)?,
        ..cached(channel_id, row)?
    })
}

pub(crate) fn newest(
    connection: &Connection,
    chan: &ChanKey,
    scope_key: &str,
    limit: usize,
) -> rusqlite::Result<Vec<CachedMessage>> {
    let Some(id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let mut statement = connection.prepare(&format!(
        "SELECT {MESSAGE_COLUMNS}, s.vouched_ms
         FROM message_scope s JOIN message m ON m.row_id = s.row_id
         WHERE s.chan = ?1 AND s.scope_key = ?2
         ORDER BY s.created_ms DESC, m.numeric_id DESC, m.message_id DESC LIMIT ?3"
    ))?;
    let mut rows = statement
        .query_map(
            params![id, scope_key, i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| scoped(&chan.channel_id, row),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    Ok(rows)
}

/// A scope's oldest `limit` messages created in `[from_ms, until_ms)`, oldest first.
fn span(
    connection: &Connection,
    chan: &ChanKey,
    chan_id: i64,
    scope_key: &str,
    (from_ms, until_ms): (i64, i64),
    limit: usize,
) -> rusqlite::Result<Vec<CachedMessage>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {MESSAGE_COLUMNS}, s.vouched_ms
         FROM message_scope s JOIN message m ON m.row_id = s.row_id
         WHERE s.chan = ?1 AND s.scope_key = ?2 AND s.created_ms >= ?3 AND s.created_ms < ?4
         ORDER BY s.created_ms, m.numeric_id, m.message_id LIMIT ?5"
    ))?;
    let rows = statement
        .query_map(
            params![
                chan_id,
                scope_key,
                from_ms,
                until_ms,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            |row| scoped(&chan.channel_id, row),
        )?
        .collect();
    rows
}

/// A scope's newest `limit` messages created before `at_ms`, or at it and not the message `id`,
/// oldest first. `#650 cache-first-older-reads`.
fn below(
    connection: &Connection,
    chan: &ChanKey,
    chan_id: i64,
    scope_key: &str,
    (at_ms, id): (i64, &str),
    limit: usize,
) -> rusqlite::Result<Vec<CachedMessage>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {MESSAGE_COLUMNS}, s.vouched_ms
         FROM message_scope s JOIN message m ON m.row_id = s.row_id
         WHERE s.chan = ?1 AND s.scope_key = ?2
           AND (s.created_ms < ?3 OR (s.created_ms = ?3 AND m.message_id != ?4))
         ORDER BY s.created_ms DESC, m.numeric_id DESC, m.message_id DESC LIMIT ?5"
    ))?;
    let mut rows = statement
        .query_map(
            params![
                chan_id,
                scope_key,
                at_ms,
                id,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            |row| scoped(&chan.channel_id, row),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    Ok(rows)
}

/// Which side of a message [`beside`] reads.
#[derive(Clone, Copy)]
enum Side {
    /// Before it in the scope's order.
    Older,
    /// After it.
    Newer,
}

/// A scope's messages beside one of its own rows, in the order every read here pages by,
/// `(created_ms, numeric_id, message_id)` with a missing number first: the newest `limit` before
/// `at` or the oldest `limit` after it, oldest first. `#2426`, slice A.
///
/// Not [`below`]'s same-millisecond rule. A step back from a page keeps every other message of the
/// page's oldest millisecond, because that message need not be the first of its millisecond in this
/// order (a repeat is harmless there, a skip is not). Here `at` is a row of the scope itself, read
/// in the same snapshot, so its place in the order is exact, and the two sides split its millisecond
/// between them: no row on both sides of the target, and none on neither.
fn beside(
    connection: &Connection,
    chan: &ChanKey,
    chan_id: i64,
    scope_key: &str,
    (at_ms, at_numeric, at_id): (i64, Option<i64>, &str),
    side: Side,
    limit: usize,
) -> rusqlite::Result<Vec<CachedMessage>> {
    // The plain bound on `created_ms` lets the scope's index start its walk at the target rather
    // than at an end of the scope. `IS` compares a missing number as equal to a missing number;
    // `<` and `>` are false against one, so the first clause of each places a missing number
    // before every present one, as the ascending sort does.
    let (place, order) = match side {
        Side::Older => (
            "s.created_ms <= ?3 AND (s.created_ms < ?3 OR (s.created_ms = ?3 AND (
                 (m.numeric_id IS NULL AND ?4 IS NOT NULL)
                 OR m.numeric_id < ?4
                 OR (m.numeric_id IS ?4 AND m.message_id < ?5))))",
            "s.created_ms DESC, m.numeric_id DESC, m.message_id DESC",
        ),
        Side::Newer => (
            "s.created_ms >= ?3 AND (s.created_ms > ?3 OR (s.created_ms = ?3 AND (
                 (m.numeric_id IS NOT NULL AND ?4 IS NULL)
                 OR m.numeric_id > ?4
                 OR (m.numeric_id IS ?4 AND m.message_id > ?5))))",
            "s.created_ms, m.numeric_id, m.message_id",
        ),
    };
    let mut statement = connection.prepare(&format!(
        "SELECT {MESSAGE_COLUMNS}, s.vouched_ms
         FROM message_scope s JOIN message m ON m.row_id = s.row_id
         WHERE s.chan = ?1 AND s.scope_key = ?2 AND {place}
         ORDER BY {order} LIMIT ?6"
    ))?;
    let mut rows = statement
        .query_map(
            params![
                chan_id,
                scope_key,
                at_ms,
                at_numeric,
                at_id,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            |row| scoped(&chan.channel_id, row),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if matches!(side, Side::Older) {
        rows.reverse();
    }
    Ok(rows)
}

/// The message `id` as a row of a scope, with at most `below` of the scope's messages before it and
/// `above` after it ([`beside`]), oldest first with the message among them. Empty when the scope
/// does not hold the message. `#2426`, slice A.
fn around(
    connection: &Connection,
    chan: &ChanKey,
    chan_id: i64,
    scope_key: &str,
    id: &str,
    (below, above): (usize, usize),
) -> rusqlite::Result<Vec<CachedMessage>> {
    let target = connection
        .query_row(
            &format!(
                "SELECT {MESSAGE_COLUMNS}, s.vouched_ms, m.numeric_id, s.created_ms
                 FROM message m
                 JOIN message_scope s ON s.row_id = m.row_id AND s.chan = m.chan AND s.scope_key = ?2
                 WHERE m.chan = ?1 AND m.message_id = ?3"
            ),
            params![chan_id, scope_key, id],
            |row| {
                Ok((
                    scoped(&chan.channel_id, row)?,
                    row.get::<_, Option<i64>>(11)?,
                    row.get::<_, i64>(12)?,
                ))
            },
        )
        .optional()?;
    let Some((target, numeric, at_ms)) = target else {
        return Ok(Vec::new());
    };
    let at = (at_ms, numeric, id);
    let mut rows = beside(connection, chan, chan_id, scope_key, at, Side::Older, below)?;
    rows.push(target);
    rows.extend(beside(
        connection,
        chan,
        chan_id,
        scope_key,
        at,
        Side::Newer,
        above,
    )?);
    Ok(rows)
}

/// A thread record the view hasn't left out, as SQL over a `thread` row
/// with the excluded thread ids bound at `?2` and their root message ids
/// at `?3` (both JSON, from [`excluded_json`], over a `thread t` row). The root stands beside
/// the thread id because a record can name a root the classification
/// knows only by that root, and counting it would describe a thread the
/// rows beside the count haven't got.
const THREAD_KEPT: &str = "t.thread_id NOT IN (SELECT value FROM json_each(?2)) \
                           AND (t.root_id IS NULL \
                                OR t.root_id NOT IN (SELECT value FROM json_each(?3)))";

/// A thread record a count may describe as a thread, as SQL over a
/// `thread t` row (`#3470`).
///
/// A clearing read that finds no record leaves one carrying a name clock
/// and nothing else — no replies, no held name — since the clock is the
/// only thing an older page can lose to. That record isn't a thread yet,
/// so totals, `has_threads`, the unlisted count and All's exactness all
/// skip it, exactly as the writer once refused to create it. The clock in
/// the predicate is what keeps the refusal narrow: a zero-reply record no
/// name observation ever touched is an inventory state a provider's list
/// can leave behind, and it goes on counting. A held reply rescues a
/// clock record too, because a reply-derived record keeps the clearing
/// read's count of none until some read counts the thread again, and the
/// thread plainly exists by then. [`thread_list`] and the unlisted count
/// beside it spell the same `EXISTS`, since a thread a total describes
/// and a list won't carry is the split this rescue exists to stop.
pub(crate) const THREAD_COUNTED: &str = "NOT (t.reply_count IS 0 AND t.held_name IS NULL \
                                          AND t.held_name_ms IS NOT NULL \
                                          AND NOT EXISTS (SELECT 1 FROM message rm \
                                            WHERE rm.chan = t.chan \
                                              AND rm.thread_id = t.thread_id \
                                              AND rm.is_root = 0))";

/// `excluded` as the two JSON lists [`THREAD_KEPT`] binds, sorted so two
/// identical views build identical queries.
fn excluded_json(excluded: &Excluded) -> (String, String) {
    let json = |ids: Vec<String>| serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_owned());
    (
        json(excluded.thread_id_list()),
        json(excluded.root_message_id_list()),
    )
}

/// What a shadow evaluation reads, in ONE read transaction: every part of it is of the same
/// moment, so a batch the writer commits meanwhile is either wholly in it or not at all.
///
/// `excluded` decides `has_threads` alone (`#3470`). The rows, the head
/// and the coverage stay raw whatever it holds, because the serve rule
/// judges the copy against what upstream would say and a page's cursors
/// describe the unfiltered stretch; a caller counting for nobody — a
/// shadow comparison, an internal read — passes an empty set.
pub(crate) fn shadow_view(
    connection: &Connection,
    chan: &ChanKey,
    query: &Query,
    excluded: &Excluded,
) -> rusqlite::Result<View> {
    let snapshot = connection.unchecked_transaction()?;
    let Some((chan_id, dropped_ms)) = chan_row(&snapshot, chan)? else {
        return Ok(View::default());
    };
    // Read here, in the snapshot, for whichever query asked: a served page answers it as of
    // the rows it is served with, never as of some later fill.
    let (threads, roots) = excluded_json(excluded);
    let has_threads: bool = snapshot.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM thread t WHERE t.chan = ?1 AND {THREAD_KEPT} \
               AND {THREAD_COUNTED})"
        ),
        params![chan_id, threads, roots],
        |row| row.get(0),
    )?;
    let view = match query {
        Query::Newest { scope, limit } => {
            let key = scope.key();
            let head = head_by_id(&snapshot, chan_id, &key)?;
            View {
                head: head.map(|record| record.head),
                head_checked_ms: head.map(|record| record.checked_ms),
                head_checked_from_ms: head.and_then(|record| record.checked_from_ms),
                coverage: coverage_by_id(&snapshot, chan_id, &key)?,
                rows: newest(&snapshot, chan, &key, *limit)?,
                home: None,
                has_threads,
                dropped_ms,
            }
        }
        Query::Span {
            scope,
            from_ms,
            until_ms,
            limit,
        } => {
            let key = scope.key();
            let head = head_by_id(&snapshot, chan_id, &key)?;
            View {
                head: head.map(|record| record.head),
                head_checked_ms: head.map(|record| record.checked_ms),
                head_checked_from_ms: head.and_then(|record| record.checked_from_ms),
                coverage: coverage_by_id(&snapshot, chan_id, &key)?,
                rows: span(
                    &snapshot,
                    chan,
                    chan_id,
                    &key,
                    (*from_ms, until_ms.unwrap_or(i64::MAX)),
                    *limit,
                )?,
                home: None,
                has_threads,
                dropped_ms,
            }
        }
        Query::Below {
            scope,
            at_ms,
            id,
            limit,
        } => {
            let key = scope.key();
            let head = head_by_id(&snapshot, chan_id, &key)?;
            View {
                head: head.map(|record| record.head),
                head_checked_ms: head.map(|record| record.checked_ms),
                head_checked_from_ms: head.and_then(|record| record.checked_from_ms),
                coverage: coverage_by_id(&snapshot, chan_id, &key)?,
                rows: below(&snapshot, chan, chan_id, &key, (*at_ms, id), *limit)?,
                home: None,
                has_threads,
                dropped_ms,
            }
        }
        Query::Around {
            scope: Some(scope),
            id,
            below,
            above,
        } => {
            let key = scope.key();
            let head = head_by_id(&snapshot, chan_id, &key)?;
            View {
                head: head.map(|record| record.head),
                head_checked_ms: head.map(|record| record.checked_ms),
                head_checked_from_ms: head.and_then(|record| record.checked_from_ms),
                coverage: coverage_by_id(&snapshot, chan_id, &key)?,
                rows: around(&snapshot, chan, chan_id, &key, id, (*below, *above))?,
                home: None,
                has_threads,
                dropped_ms,
            }
        }
        // The message alone, at home wherever it is (so a block of that scope stops the read).
        Query::Around {
            scope: None, id, ..
        } => match message_and_home(&snapshot, chan, &MessageId(id.clone()))? {
            Some((row, home)) => View {
                rows: vec![row],
                home: Scope::parse(&home),
                has_threads,
                dropped_ms,
                ..View::default()
            },
            None => View {
                has_threads,
                dropped_ms,
                ..View::default()
            },
        },
        Query::Message { id } => match message_and_home(&snapshot, chan, id)? {
            Some((row, home)) => View {
                coverage: coverage_by_id(&snapshot, chan_id, &home)?,
                rows: vec![row],
                home: Scope::parse(&home),
                dropped_ms,
                ..View::default()
            },
            None => View {
                dropped_ms,
                ..View::default()
            },
        },
    };
    snapshot.finish()?;
    Ok(view)
}

/// The `scope_key` a row's `home_scope` and thread column name. A reply's
/// home is its thread; a root lives in Main whatever thread its record
/// names, which is why the column alone doesn't answer this.
fn home_key(home_scope: &str, thread_id: Option<String>) -> String {
    match home_scope {
        "thread" => Scope::Thread(thread_id.unwrap_or_default()),
        "flat" => Scope::Flat,
        _ => Scope::Main,
    }
    .key()
}

/// One message, and the `scope_key` of its home scope.
pub(crate) fn message_and_home(
    connection: &Connection,
    chan: &ChanKey,
    id: &MessageId,
) -> rusqlite::Result<Option<(CachedMessage, String)>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(None);
    };
    connection
        .query_row(
            &format!(
                "SELECT {MESSAGE_COLUMNS}, m.home_scope, m.thread_id FROM message m
                 WHERE m.chan = ?1 AND m.message_id = ?2"
            ),
            params![chan_id, id.as_str()],
            |row| {
                let home = home_key(
                    &row.get::<_, String>(10)?,
                    row.get::<_, Option<String>>(11)?,
                );
                Ok((cached(&chan.channel_id, row)?, home))
            },
        )
        .optional()
}

/// Which thread each of `ids` stands in, for the rows the file holds, with
/// each row's home scope key (`#3453 vibe-talk-system-messages`).
///
/// Ids and thread ids only, never text: a dismissal naming bare ids needs
/// to know where a message stands, and asking for the message would put
/// this under the gates that refuse a push snippet — which is precisely
/// the copy a fresh envelope is likely to be. The provider's thread record
/// in `extra` answers before the column does, since an unanswered root has
/// no thread column and still names its own thread there. Rows the file
/// doesn't hold are simply absent, and a held row naming no thread answers
/// `None`.
pub(crate) fn threads_of(
    connection: &Connection,
    chan: &ChanKey,
    ids: &[String],
) -> rusqlite::Result<Vec<(String, Option<String>, String)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    // Bounded placeholder counts, as `thread_facts` binds its ids: a
    // timeline's reply marks can outnumber SQLite's variable limit.
    for chunk in ids.chunks(400) {
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT m.message_id, m.thread_id, m.home_scope, m.extra FROM message m
             WHERE m.chan = ? AND m.message_id IN ({marks})"
        );
        let mut statement = connection.prepare(&sql)?;
        let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
        values.push(chan_id.into());
        values.extend(chunk.iter().map(|id| id.clone().into()));
        let rows = statement
            .query_map(rusqlite::params_from_iter(values), |row| {
                let column: Option<String> = row.get(1)?;
                let home = home_key(&row.get::<_, String>(2)?, column.clone());
                let extra: rows::Extra =
                    serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default();
                Ok((
                    row.get::<_, String>(0)?,
                    extra.thread.map(|thread| thread.id).or(column),
                    home,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        found.extend(rows);
    }
    Ok(found)
}

/// Which of `ids` the file holds whole in `chan`, with each row's home
/// scope key (`#3462 wtf-grounding-page`).
///
/// Ids alone, never text, as [`threads_of`] returns ids: the glossary
/// asks whether a definition's source still links, and reading the
/// message to answer that materialised its whole row per learned term.
/// A row held only as a push no read proved whole stays out, which is
/// the refusal the per-message read made after the fact and the query
/// makes here instead. Rows the file doesn't hold, and rows another
/// channel holds under the same id, are simply absent. A row whose
/// columns don't decode as the text they should be is absent too, and
/// only itself: the per-message read lost that one message, while
/// collecting this query whole let one damaged row fail its channel
/// and dangle every source in it. A failure to step the query still
/// travels, since the file couldn't answer at all.
pub(crate) fn held_whole_ids(
    connection: &Connection,
    chan: &ChanKey,
    ids: &[String],
) -> rusqlite::Result<Vec<(String, String)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    // Bounded placeholder counts, as `threads_of` binds its ids: a
    // glossary's sources can outnumber SQLite's variable limit.
    for chunk in ids.chunks(400) {
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT m.message_id, m.home_scope, m.thread_id FROM message m
             WHERE m.chan = ? AND m.content_partial = 0 AND m.message_id IN ({marks})"
        );
        let mut statement = connection.prepare(&sql)?;
        let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
        values.push(chan_id.into());
        values.extend(chunk.iter().map(|id| id.clone().into()));
        let mut rows = statement.query(rusqlite::params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            let decoded = (|| {
                Ok::<_, rusqlite::Error>((
                    row.get::<_, String>(0)?,
                    home_key(&row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?),
                ))
            })();
            if let Ok(held) = decoded {
                found.push(held);
            }
        }
    }
    Ok(found)
}

/// Held rows whose text might be the fixed weekly title (`#3470`): the
/// trigram index chooses them, and the caller judges each whole root
/// through the typed entry point, so a long root discussing the title is
/// a candidate and nothing more. This is what lets a surface holding no
/// rows at all — channel layout, pinned threads, a dismissal — agree
/// with the timeline about a title nobody has recorded, without scanning
/// the channel's content. Push snippets stay out: a text no read has
/// proven whole shouldn't class its thread, and replies stay out whole
/// (`#3470`): a reply can't class anything by its text, so every message
/// discussing this feature used to come back in full on every resolve. A
/// root is a row the file marks one, or a top-level row with no thread
/// column — the threadless root included. Each row carries its home
/// scope key, as [`threads_of`]'s rows do, so the caller can leave a
/// blocked scope's row out without discarding the rest.
pub(crate) fn definition_title_candidates(
    connection: &Connection,
    chan: &ChanKey,
) -> rusqlite::Result<Vec<(CachedMessage, String)>> {
    title_candidates(
        connection,
        chan,
        crate::system_threads::DEFINITION_TITLE_SEARCH_PHRASE,
    )
}

/// [`definition_title_candidates`]'s question, for whichever fixed title
/// `phrase` chooses candidates for (`#3470`). The evidence asks it twice,
/// because the classification already judges a root for both titles and
/// only the weekly one ever reached it from the copy: a Discord or bridge
/// trace root carries no metadata for anybody to form a class from, and a
/// copy written before the writer learned to keep a held class may hold a
/// Slack row a classless re-read stripped. Neither is a new policy, and
/// neither is visible to the carried classes beside them, which is why
/// this is a second query rather than a wider index.
fn title_candidates(
    connection: &Connection,
    chan: &ChanKey,
    phrase: &str,
) -> rusqlite::Result<Vec<(CachedMessage, String)>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let query = search::fts_query(&[phrase.to_owned()]);
    let mut statement = connection.prepare(&format!(
        "SELECT {MESSAGE_COLUMNS}, m.home_scope, m.thread_id \
         FROM (SELECT rowid AS r FROM message_fts \
         WHERE message_fts MATCH ?2) AS f \
         CROSS JOIN message AS m ON m.row_id = f.r \
         WHERE m.chan = ?1 AND m.content_partial = 0 \
           AND (m.is_root = 1 OR m.thread_id IS NULL) ORDER BY m.created_ms"
    ))?;
    let rows = statement
        .query_map(params![chan_id, query], |row| {
            let home = home_key(
                &row.get::<_, String>(10)?,
                row.get::<_, Option<String>>(11)?,
            );
            Ok((cached(&chan.channel_id, row)?, home))
        })?
        .collect();
    rows
}

/// A thread record from the columns every record read here selects, in
/// order, starting at `at`.
fn thread_record(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<ThreadRecord> {
    Ok(ThreadRecord {
        thread_id: row.get(at)?,
        root_id: row.get::<_, Option<String>>(at + 1)?.map(MessageId),
        reply_count: row
            .get::<_, Option<i64>>(at + 2)?
            .and_then(|n| u64::try_from(n).ok()),
        reply_count_exact: row.get(at + 3)?,
        last_activity_ms: row.get(at + 4)?,
        held_name: row.get(at + 5)?,
        held_name_observed: false,
    })
}

/// The columns [`thread_record`] reads, over a `thread t` row.
const THREAD_COLUMNS: &str =
    "t.thread_id, t.root_id, t.reply_count, t.reply_count_exact, t.last_activity_ms, t.held_name";

/// A held-name record beside its whole root and that root's home, where the
/// copy holds one.
pub(crate) type HeldNameRow = (ThreadRecord, Option<(CachedMessage, String)>);

/// Thread records whose held name might be either fixed title (`#3470`),
/// each with its root where the copy holds that root whole and the root's
/// home scope key: what a resolver judges through
/// `definition_week_of_summary` and the transcript title's guard beside
/// it, so a forum thread classes without a store and without a fresh
/// provider read. `thread` narrows to one thread, for live egress. The
/// transcript phrase belongs here for the reason its candidate query
/// exists: Discord holds a forum trace's title as the thread's name while
/// its root is the first entry, so a weekly-only question left the copy
/// holding the one piece of evidence nobody asked it for.
///
/// Only plausible names come back — the copy keeps every forum name, and a
/// resolve shouldn't carry them all — and a name is only ever a candidate,
/// as a title candidate is. A partial or missing root answers rootless,
/// which is Discord's own shape where the lookup withheld it: a snippet
/// nobody proved whole mustn't answer before the name does, and the name
/// still classes the thread. The record's `root_id` travels either way, so
/// the join isn't lost with the root.
pub(crate) fn held_name_records(
    connection: &Connection,
    chan: &ChanKey,
    thread: Option<&str>,
) -> rusqlite::Result<Vec<HeldNameRow>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let records = {
        let mut statement = connection.prepare(&format!(
            "SELECT {THREAD_COLUMNS} FROM thread t
             WHERE t.chan = ?1 AND t.held_name IS NOT NULL
               AND (instr(t.held_name, ?2) > 0 OR instr(t.held_name, ?3) > 0)
               AND (?4 IS NULL OR t.thread_id = ?4)
             ORDER BY t.thread_id"
        ))?;
        let rows = statement
            .query_map(
                params![
                    chan_id,
                    crate::system_threads::DEFINITION_TITLE_SEARCH_PHRASE,
                    crate::transcripts::TITLE_SEARCH_PHRASE,
                    thread
                ],
                |row| thread_record(row, 0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut roots: std::collections::HashMap<String, (CachedMessage, String)> =
        std::collections::HashMap::new();
    let ids: Vec<String> = records
        .iter()
        .filter_map(|record| record.root_id.as_ref().map(|id| id.as_str().to_owned()))
        .collect();
    for chunk in ids.chunks(400) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut statement = connection.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS}, m.home_scope, m.thread_id FROM message m
             WHERE m.chan = ? AND m.content_partial = 0 AND m.message_id IN ({marks})"
        ))?;
        let mut values: Vec<rusqlite::types::Value> = vec![chan_id.into()];
        values.extend(chunk.iter().cloned().map(rusqlite::types::Value::from));
        let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
            let home = home_key(
                &row.get::<_, String>(10)?,
                row.get::<_, Option<String>>(11)?,
            );
            Ok((cached(&chan.channel_id, row)?, home))
        })?;
        for row in rows {
            let (root, home) = row?;
            roots.insert(root.message.id.as_str().to_owned(), (root, home));
        }
    }
    Ok(records
        .into_iter()
        .map(|record| {
            // Cloned rather than taken, because two records can name one
            // root and each of them needs it (`#3470` delta review).
            // Removing it handed the second record a rootless summary, and
            // a rootless summary's name stands on its own, so a long root
            // the first record had correctly refused classed the second
            // thread whole. Nothing a consistent provider writes looks like
            // this, which is no reason to leave a plain bug standing.
            let root = record
                .root_id
                .as_ref()
                .and_then(|id| roots.get(id.as_str()).cloned());
            (record, root)
        })
        .collect())
}

/// The `(thread_id, root_id)` joins the file's thread records name, for the
/// threads in `threads` and the roots in `roots` (`#3470`).
///
/// A record is enough, and no reply has to be read for it: the writer derives
/// one from every reply that names its root ([`super::writer`]), and a later
/// reply naming one fills a record that started without it. What this joins
/// is the threadless weekly root whose reply the copy holds — nothing in a
/// title candidate says which thread it belongs to — and the transcript or
/// system thread whose store row names no root.
pub(crate) fn thread_joins(
    connection: &Connection,
    chan: &ChanKey,
    threads: &[String],
    roots: &[MessageId],
) -> rusqlite::Result<Vec<(String, MessageId)>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for (column, ids) in [
        (
            "t.thread_id",
            threads.iter().map(String::as_str).collect::<Vec<_>>(),
        ),
        (
            "t.root_id",
            roots.iter().map(MessageId::as_str).collect::<Vec<_>>(),
        ),
    ] {
        for chunk in ids.chunks(400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut statement = connection.prepare(&format!(
                "SELECT t.thread_id, t.root_id FROM thread t
                 WHERE t.chan = ? AND t.root_id IS NOT NULL AND {column} IN ({marks})"
            ))?;
            let mut values: Vec<rusqlite::types::Value> = vec![chan_id.into()];
            values.extend(
                chunk
                    .iter()
                    .map(|id| rusqlite::types::Value::from((*id).to_owned())),
            );
            let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    MessageId(row.get::<_, String>(1)?),
                ))
            })?;
            for row in rows {
                found.push(row?);
            }
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// The thread record naming `root` as its root, when the file holds one
/// (`#3470`): what live egress asks for a threadless message, whose own text
/// usually isn't the title where the thread is a forum one.
pub(crate) fn thread_by_root(
    connection: &Connection,
    chan: &ChanKey,
    root: &MessageId,
) -> rusqlite::Result<Option<ThreadRecord>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(None);
    };
    connection
        .query_row(
            &format!(
                "SELECT {THREAD_COLUMNS} FROM thread t
                 WHERE t.chan = ?1 AND t.root_id = ?2 ORDER BY t.thread_id LIMIT 1"
            ),
            params![chan_id, root.as_str()],
            |row| thread_record(row, 0),
        )
        .optional()
}

/// The whole root the file holds for `thread`, with its home scope key, where
/// the root row itself names the thread — in its column once a reply
/// answered it, or in its `extra` while it stands unanswered (`#3470`).
///
/// What live egress asks where a reply names no root and no record stands
/// for its thread: the resolved view classes that thread from the title
/// candidates, and this is the same root without running the trigram query
/// for every frame. A partial root answers nothing, as a candidate doesn't.
pub(crate) fn held_root_for_thread(
    connection: &Connection,
    chan: &ChanKey,
    thread: &str,
) -> rusqlite::Result<Option<(CachedMessage, String)>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(None);
    };
    connection
        .query_row(
            &format!(
                "SELECT {MESSAGE_COLUMNS}, m.home_scope, m.thread_id FROM message m
                 WHERE m.chan = ?1 AND m.is_root = 1 AND m.content_partial = 0
                   AND (m.thread_id = ?2
                        OR (m.thread_id IS NULL
                            AND json_extract(m.extra, '$.thread.id') = ?2))
                 ORDER BY m.created_ms LIMIT 1"
            ),
            params![chan_id, thread],
            |row| {
                let home = home_key(
                    &row.get::<_, String>(10)?,
                    row.get::<_, Option<String>>(11)?,
                );
                Ok((cached(&chan.channel_id, row)?, home))
            },
        )
        .optional()
}

/// The transcript classes this channel's whole rows carry (`#3470`), each
/// with the home scope key of a row that carried it: what a resolver
/// classes a trace from before the copy counts anything, whether or not
/// anybody has recorded that trace yet.
///
/// `message_by_transcript_class` answers this on its own, and the query
/// repeats the index's partial predicate word for word because the
/// planner scans the table without it. `DISTINCT` reads only the index
/// cursor, where the equivalent `GROUP BY` goes back to the table for
/// `extra` on every row, and that's the difference between a resolve
/// paying for the classed entries and one paying for their text. The home
/// and the root stay in the distinct set on purpose. A trace root in Main
/// and its entries in the thread scope then arrive as two rows, which lets
/// the blocked-scope filter drop the entries without losing the root
/// nobody doubted, and a busy day's entries still collapse to the one row
/// they all repeat.
///
/// A row whose class won't parse is skipped rather than failing the
/// resolve, and a root standing in `extra` as something other than text
/// simply goes missing beside a class that still stands. The writer only ever serialises its own typed record,
/// so neither shape is one a provider can produce; taking a whole channel
/// away over corruption in one row's evidence would be the worse answer,
/// and the row itself still stands for whatever else can place it. A
/// thread id has to be nonempty text for the same reason, since an empty
/// one names no thread a classification could hold.
fn carried_transcripts(
    connection: &Connection,
    chan: &ChanKey,
) -> rusqlite::Result<Vec<(CarriedTranscript, String)>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let mut statement = connection.prepare(
        "SELECT DISTINCT json_extract(extra, '$.thread.id'),
                json_extract(extra, '$.thread.class'), home_scope, thread_id,
                (CASE WHEN is_root = 1 THEN message_id
                      ELSE json_extract(extra, '$.thread.root_message_id') END)
         FROM message
         WHERE chan = ?1 AND json_extract(extra, '$.thread.class') IS NOT NULL
           AND content_partial = 0
           AND typeof(json_extract(extra, '$.thread.id')) = 'text'
           AND json_extract(extra, '$.thread.id') <> ''",
    )?;
    let rows = statement
        .query_map(params![chan_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, rusqlite::types::Value>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, rusqlite::types::Value>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let text = |value: rusqlite::types::Value| match value {
        rusqlite::types::Value::Text(text) if !text.is_empty() => Some(text),
        _ => None,
    };
    let mut carried: Vec<(CarriedTranscript, String)> = rows
        .into_iter()
        .filter_map(|(thread_id, class, home_scope, column, root)| {
            let class =
                serde_json::from_str::<crate::transcripts::ThreadClass>(&text(class)?).ok()?;
            // The column answers where there is one, and the thread the
            // row names in its `extra` answers otherwise: an unanswered
            // root has no column, and asking `home_key` for a thread home
            // without either would name the empty thread.
            let home = home_key(&home_scope, column.or_else(|| Some(thread_id.clone())));
            Some((
                CarriedTranscript {
                    thread_id,
                    class,
                    root_id: text(root).map(MessageId),
                },
                home,
            ))
        })
        .collect();
    // One thread can carry two classes — a root edited between days, an
    // entry whose metadata disagrees with its root's title — and the
    // classification keeps the first it meets unless the owner overrode
    // one. Sorting here is what makes that choice the same on every
    // resolve, rather than whatever order the index happened to walk.
    carried.sort_by(|(left, left_home), (right, right_home)| {
        (
            &left.thread_id,
            left_home,
            left.root_id.as_ref().map(MessageId::as_str),
            &left.class.agent,
            &left.class.day,
            left.class.source.as_str(),
            &left.class.team,
        )
            .cmp(&(
                &right.thread_id,
                right_home,
                right.root_id.as_ref().map(MessageId::as_str),
                &right.class.agent,
                &right.class.day,
                right.class.source.as_str(),
                &right.class.team,
            ))
    });
    Ok(carried)
}

/// Everything one channel's classification can learn from the copy, in ONE
/// read transaction (`#3470`): the title candidates for both fixed
/// titles, the plausible held names with their whole roots, the transcript
/// classes whole rows carry, and the joins that place any of them.
///
/// One snapshot because separate reads can answer from separate moments,
/// and a candidate root joined by a record read a moment later is a thread
/// the answer beside it may not hold. `threads` are the threads the caller
/// already knows from the store, whose roots only a record names; the joins
/// also cover every candidate root, every held name and every carried
/// class, since the caller can't know which candidates are threadless until
/// it has observed them. They don't cover every record in the channel. A
/// channel's thread table is every thread it ever held, and a resolve
/// shouldn't carry thousands of joins for threads nothing here classes.
///
/// The carried classes are what this snapshot used to leave out, on the
/// reasoning that a page meeting such a row would teach it and re-run the
/// counts beside it. Nothing re-ran them. A cached thread list spent its
/// limit on a trace it then dropped, All hid every trace row while its
/// notice counted the trace as the one long thread, and layout kept the
/// root standing while the timeline hid it — permanently, where no store
/// remembered a decision between reads. Schema 9 indexes the class, so
/// the resolver knows it before the copy counts anything, and without a
/// store each read re-derives it from the copy instead of leaning on a
/// recording that never happened. That also states the limit honestly:
/// this evidence follows the copy, so evicting the last whole classed row
/// loses the class while the thread record stands and still counts, and
/// only a recording read before the eviction makes the decision durable.
///
/// The snapshot is this read's own unless the caller already holds one,
/// in which case it joins theirs and leaves it open (`#3468`). The
/// server hands in a pooled reader in autocommit and gets exactly the
/// transaction it always got, ended here whatever the queries do. A
/// cache-only command holds something wider: its channel list, every
/// channel's evidence, the held replies and the final listing have to
/// answer from one moment, since a weekly root the live writer commits
/// between the evidence and the listing is a thread the classification
/// has never seen and nothing will stamp. SQLite won't begin a
/// transaction inside one, so joining is the only way that run can
/// reuse this evidence at all, and finishing a transaction this read
/// didn't open would end the caller's snapshot a channel early.
pub(crate) fn classification_evidence(
    connection: &Connection,
    chan: &ChanKey,
    threads: &[String],
) -> rusqlite::Result<super::RawClassificationEvidence> {
    if !connection.is_autocommit() {
        return classification_evidence_in(connection, chan, threads);
    }
    let snapshot = connection.unchecked_transaction()?;
    let evidence = classification_evidence_in(&snapshot, chan, threads)?;
    snapshot.finish()?;
    Ok(evidence)
}

/// [`classification_evidence`]'s queries, on a connection whose
/// transaction the caller has already settled: its own, or the one the
/// wrapper opened for it.
fn classification_evidence_in(
    snapshot: &Connection,
    chan: &ChanKey,
    threads: &[String],
) -> rusqlite::Result<super::RawClassificationEvidence> {
    // The weekly roots first, and a root both questions chose only once.
    // Order is the veto here as much as it is inside one message: a caller
    // observes these in the order they stand, so a system row has to land
    // before a transcript title for a thread that somehow holds both roots
    // can write the class the veto exists to prevent.
    let mut candidates = definition_title_candidates(snapshot, chan)?;
    let mut seen: std::collections::HashSet<MessageId> = candidates
        .iter()
        .map(|(row, _)| row.message.id.clone())
        .collect();
    for candidate in title_candidates(snapshot, chan, crate::transcripts::TITLE_SEARCH_PHRASE)? {
        if seen.insert(candidate.0.message.id.clone()) {
            candidates.push(candidate);
        }
    }
    let held_names = held_name_records(snapshot, chan, None)?;
    let transcripts = carried_transcripts(snapshot, chan)?;
    let roots: Vec<MessageId> = candidates
        .iter()
        .map(|(row, _)| row.message.id.clone())
        .chain(
            held_names
                .iter()
                .filter_map(|(record, _)| record.root_id.clone()),
        )
        .chain(
            transcripts
                .iter()
                .filter_map(|(carried, _)| carried.root_id.clone()),
        )
        .collect();
    let mut wanted: Vec<String> = threads.to_vec();
    wanted.extend(
        held_names
            .iter()
            .map(|(record, _)| record.thread_id.clone()),
    );
    wanted.extend(
        transcripts
            .iter()
            .map(|(carried, _)| carried.thread_id.clone()),
    );
    wanted.sort();
    wanted.dedup();
    let mut joins = thread_joins(snapshot, chan, &wanted, &roots)?;
    // The pairs the classed rows name directly, beside the records'. An
    // unanswered trace root has no record to join through, and a trace
    // whose record a scope erase took hasn't either, so without these the
    // class would stand with nothing answering for its root.
    joins.extend(transcripts.iter().filter_map(|(carried, _)| {
        carried
            .root_id
            .clone()
            .map(|root| (carried.thread_id.clone(), root))
    }));
    joins.sort();
    joins.dedup();
    Ok(super::RawClassificationEvidence {
        candidates,
        held_names,
        transcripts,
        joins,
    })
}

/// One row a cache search tests: the message, and what the matcher needs beyond it.
pub(crate) struct SearchRow {
    pub(crate) message: CachedMessage,
    /// The `search_text` column: lower-cased author, content, drawn text and link addresses,
    /// capped at [`super::search_text::MAX_BYTES`].
    pub(crate) search_text: String,
    /// Whether the row is a thread reply.
    pub(crate) in_thread: bool,
    /// Whether the row stands in a transcript the caller named (`#3468`),
    /// decided in SQL. False where the caller partitions nothing, as the
    /// label scan and mention people don't.
    pub(crate) transcript: bool,
}

/// The newest rows of `chan` created in `[from_ms, below_ms)` (`window`) in the scopes
/// `scope_sql` selects (a condition on `s.scope_key`), newest first: `budget` of them, and then
/// every other row sharing the last one's millisecond, so a batch always ends on a whole
/// millisecond and a continuation below it skips nothing. Also whether older rows remain in the
/// window. `#2425`: the lower bound is in the SQL, so a row older than the window is never read.
/// `excluded` stands in the SQL too, before `LIMIT` (`#3467`): the label
/// scan's budget is rows it may count, and infrastructure filtered after
/// the scan would spend that budget on traffic nobody sees. Search passes
/// the same set for the same reason (`#3468`), with `transcripts` beside
/// it as a flag on each row rather than a filter, since a trace match
/// rides in its own bucket instead of leaving. Mention people still pass
/// empty sets until their own slice decides.
pub(crate) fn search_rows(
    connection: &Connection,
    chan: &ChanKey,
    scope_sql: &str,
    window: (i64, i64),
    budget: usize,
    excluded: &Excluded,
    transcripts: &Excluded,
) -> rusqlite::Result<(Vec<SearchRow>, bool)> {
    let (from_ms, below_ms) = window;
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok((Vec::new(), false));
    };
    let (threads, roots) = super::layout::excluded_lists(excluded);
    let excluded = super::layout::ExcludedSql {
        threads: threads.as_deref(),
        roots: roots.as_deref(),
    };
    let (trace_threads, trace_roots) = super::layout::excluded_lists(transcripts);
    let transcripts = super::layout::ExcludedSql {
        threads: trace_threads.as_deref(),
        roots: trace_roots.as_deref(),
    };
    let kept = excluded.kept(5, 6);
    let transcript = transcripts.flagged(7, 8);
    let select = |condition: &str, limit: i64, upper_ms: i64| -> rusqlite::Result<Vec<SearchRow>> {
        let mut statement = connection.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS}, m.search_text, m.thread_id IS NOT NULL AND m.is_root = 0,
                    {transcript}
             FROM message m
             WHERE m.chan = ?1 AND {condition} AND m.created_ms >= ?4 AND {kept}
               AND EXISTS (SELECT 1 FROM message_scope s
                           WHERE s.row_id = m.row_id AND s.chan = ?1 AND ({scope_sql}))
             ORDER BY m.created_ms DESC, m.numeric_id DESC, m.message_id DESC LIMIT ?3"
        ))?;
        let rows = statement
            .query_map(
                params![
                    chan_id,
                    upper_ms,
                    limit,
                    from_ms,
                    excluded.threads_json(),
                    excluded.roots_json(),
                    transcripts.threads_json(),
                    transcripts.roots_json()
                ],
                |row| {
                    Ok(SearchRow {
                        message: cached(&chan.channel_id, row)?,
                        search_text: row.get(10)?,
                        in_thread: row.get(11)?,
                        transcript: row.get(12)?,
                    })
                },
            )?
            .collect();
        rows
    };
    let limit = i64::try_from(budget).unwrap_or(i64::MAX);
    let mut rows = select("m.created_ms < ?2", limit, below_ms)?;
    let Some(last_ms) = rows.last().map(|r| r.message.created_ms) else {
        let more = budget == 0 && !select("m.created_ms < ?2", 1, below_ms)?.is_empty();
        return Ok((rows, more));
    };
    // The rest of the last millisecond, whatever the budget.
    rows.retain(|r| r.message.created_ms != last_ms);
    rows.extend(select("m.created_ms = ?2", i64::MAX, last_ms)?);
    let more = !select("m.created_ms < ?2", 1, last_ms)?.is_empty();
    Ok((rows, more))
}

/// [`search_rows`] driven by the full-text index (`#604 server-side-search`): only the rows whose
/// folded `search_text` holds every one of `patterns` (`LIKE`, which the trigram index answers
/// without positions), created in `[from_ms, below_ms)` (`window`, `#2425`), newest first,
/// `budget` of them and the rest of the last one's millisecond; and whether older such rows
/// remain. Every row a query whose required terms are these patterns could match is among
/// them, so a continuation below the last skips nothing. `excluded` and
/// `transcripts` answer as they do in [`search_rows`] (`#3468`): the
/// exclusion stands before `LIMIT`, because an index candidate the answer
/// would only drop still spends the budget exactly as a scanned row does.
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_candidates(
    connection: &Connection,
    chan: &ChanKey,
    scope_sql: &str,
    window: (i64, i64),
    patterns: &[String],
    budget: usize,
    excluded: &Excluded,
    transcripts: &Excluded,
) -> rusqlite::Result<(Vec<SearchRow>, bool)> {
    let (from_ms, below_ms) = window;
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok((Vec::new(), false));
    };
    let (threads, roots) = super::layout::excluded_lists(excluded);
    let excluded = super::layout::ExcludedSql {
        threads: threads.as_deref(),
        roots: roots.as_deref(),
    };
    let (trace_threads, trace_roots) = super::layout::excluded_lists(transcripts);
    let transcripts = super::layout::ExcludedSql {
        threads: trace_threads.as_deref(),
        roots: trace_roots.as_deref(),
    };
    let kept = excluded.kept(5, 6);
    let transcript = transcripts.flagged(7, 8);
    // The patterns stand after the two fixed sets, so neither renumbers
    // the other however many terms the query carries.
    let likes = (0..patterns.len())
        .map(|n| format!("search_text LIKE ?{}", n + 9))
        .collect::<Vec<_>>()
        .join(" AND ");
    let select = |condition: &str, limit: i64, upper_ms: i64| -> rusqlite::Result<Vec<SearchRow>> {
        let mut statement = connection.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS}, m.search_text, m.thread_id IS NOT NULL AND m.is_root = 0,
                    {transcript}
             FROM (SELECT rowid AS r FROM message_fts WHERE {likes}) AS f
             CROSS JOIN message AS m ON m.row_id = f.r
             WHERE m.chan = ?1 AND {condition} AND m.created_ms >= ?4 AND {kept}
               AND EXISTS (SELECT 1 FROM message_scope s
                           WHERE s.row_id = m.row_id AND s.chan = ?1 AND ({scope_sql}))
             ORDER BY m.created_ms DESC, m.numeric_id DESC, m.message_id DESC LIMIT ?3"
        ))?;
        let mut values: Vec<rusqlite::types::Value> = vec![
            chan_id.into(),
            upper_ms.into(),
            limit.into(),
            from_ms.into(),
            excluded.threads_json().to_owned().into(),
            excluded.roots_json().to_owned().into(),
            transcripts.threads_json().to_owned().into(),
            transcripts.roots_json().to_owned().into(),
        ];
        values.extend(
            patterns
                .iter()
                .map(|p| rusqlite::types::Value::from(p.clone())),
        );
        let rows = statement
            .query_map(rusqlite::params_from_iter(values), |row| {
                Ok(SearchRow {
                    message: cached(&chan.channel_id, row)?,
                    search_text: row.get(10)?,
                    in_thread: row.get(11)?,
                    transcript: row.get(12)?,
                })
            })?
            .collect();
        rows
    };
    let limit = i64::try_from(budget).unwrap_or(i64::MAX);
    let mut rows = select("m.created_ms < ?2", limit, below_ms)?;
    let Some(last_ms) = rows.last().map(|r| r.message.created_ms) else {
        let more = budget == 0 && !select("m.created_ms < ?2", 1, below_ms)?.is_empty();
        return Ok((rows, more));
    };
    rows.retain(|r| r.message.created_ms != last_ms);
    rows.extend(select("m.created_ms = ?2", i64::MAX, last_ms)?);
    let more = !select("m.created_ms < ?2", 1, last_ms)?.is_empty();
    Ok((rows, more))
}

/// How many rows of `chan` in the scopes `scope_sql` selects, created in `[from_ms, below_ms)`,
/// hold a `search_text` cut at its cap: the rows an index-driven search may have missed a term in,
/// past the cap, without testing them (`#604 server-side-search`). The length of the column's
/// bytes, which SQLite reads from the record without loading the text.
/// `excluded` leaves with the search's own rows (`#3468`): a hidden system
/// row past the cap isn't a hit this answer may have missed, since it
/// wouldn't have handed the row out however the term landed.
pub(crate) fn capped_rows(
    connection: &Connection,
    chan: &ChanKey,
    scope_sql: &str,
    from_ms: i64,
    below_ms: i64,
    excluded: &Excluded,
) -> rusqlite::Result<usize> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(0);
    };
    let (threads, roots) = super::layout::excluded_lists(excluded);
    let excluded = super::layout::ExcludedSql {
        threads: threads.as_deref(),
        roots: roots.as_deref(),
    };
    let kept = excluded.kept(5, 6);
    let floor = i64::try_from(super::search_text::MAX_BYTES).unwrap_or(i64::MAX) - 4;
    let count: i64 = connection.query_row(
        &format!(
            "SELECT COUNT(*) FROM message m
             WHERE m.chan = ?1 AND m.created_ms >= ?2 AND m.created_ms < ?3
               AND length(CAST(m.search_text AS BLOB)) >= ?4 AND {kept}
               AND EXISTS (SELECT 1 FROM message_scope s
                           WHERE s.row_id = m.row_id AND s.chan = ?1 AND ({scope_sql}))"
        ),
        params![
            chan_id,
            from_ms,
            below_ms,
            floor,
            excluded.threads_json(),
            excluded.roots_json()
        ],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

pub(crate) fn tombstoned(
    connection: &Connection,
    chan: &ChanKey,
    id: &MessageId,
) -> rusqlite::Result<bool> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(false);
    };
    connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM tombstone WHERE chan = ?1 AND message_id = ?2)",
        params![chan_id, id.as_str()],
        |row| row.get(0),
    )
}

pub(crate) fn coverage_by_id(
    connection: &Connection,
    chan_id: i64,
    scope_key: &str,
) -> rusqlite::Result<Vec<Interval>> {
    let mut statement = connection.prepare(
        "SELECT t0_ms, t1_ms, listed_ms, full_ms, complete, source FROM coverage
         WHERE chan = ?1 AND scope_key = ?2 ORDER BY t0_ms",
    )?;
    let intervals = statement
        .query_map(params![chan_id, scope_key], |row| {
            Ok(Interval {
                t0_ms: row.get(0)?,
                t1_ms: row.get(1)?,
                listed_ms: row.get(2)?,
                full_ms: row.get(3)?,
                complete: row.get(4)?,
                source: Source::parse(&row.get::<_, String>(5)?).unwrap_or(Source::Read),
            })
        })?
        .collect();
    intervals
}

pub(crate) fn coverage(
    connection: &Connection,
    chan: &ChanKey,
    scope_key: &str,
) -> rusqlite::Result<Vec<Interval>> {
    match chan_id(connection, chan)? {
        Some(id) => coverage_by_id(connection, id, scope_key),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn head(
    connection: &Connection,
    chan: &ChanKey,
    scope_key: &str,
) -> rusqlite::Result<Option<Head>> {
    let Some(id) = chan_id(connection, chan)? else {
        return Ok(None);
    };
    Ok(head_by_id(connection, id, scope_key)?.map(|record| record.head))
}

/// A scope's head, with what the file records of the latest read of its newest end. `#603
/// server-side-search`.
pub(crate) fn head_record(
    connection: &Connection,
    chan: &ChanKey,
    scope_key: &str,
) -> rusqlite::Result<Option<HeadRecord>> {
    match chan_id(connection, chan)? {
        Some(id) => head_by_id(connection, id, scope_key),
        None => Ok(None),
    }
}

/// A scope's head, with what the file records of the latest read of its newest end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeadRecord {
    /// The head.
    pub(crate) head: Head,
    /// When that read began, local time: the head's own listing time where no later one was
    /// written.
    pub(crate) checked_ms: i64,
    /// Where that read's listing began, provider time: it listed every message it saw from there
    /// up. `None` where the file does not say (a head written before cache schema 3).
    pub(crate) checked_from_ms: Option<i64>,
}

/// A scope's head, and what the file records of the latest read of its newest end.
pub(crate) fn head_by_id(
    connection: &Connection,
    chan_id: i64,
    scope_key: &str,
) -> rusqlite::Result<Option<HeadRecord>> {
    connection
        .query_row(
            "SELECT head_ms, unsettled_from_ms, head_listed_ms,
                    COALESCE(checked_ms, head_listed_ms), checked_from_ms
             FROM scope_head WHERE chan = ?1 AND scope_key = ?2",
            params![chan_id, scope_key],
            |row| {
                Ok(HeadRecord {
                    head: Head {
                        head_ms: row.get(0)?,
                        unsettled_from_ms: row.get(1)?,
                        head_listed_ms: row.get(2)?,
                    },
                    checked_ms: row.get(3)?,
                    checked_from_ms: row.get(4)?,
                })
            },
        )
        .optional()
}

pub(crate) fn memberships(
    connection: &Connection,
    chan: &ChanKey,
    id: &MessageId,
) -> rusqlite::Result<Vec<Scope>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let mut statement = connection.prepare(
        "SELECT s.scope_key FROM message_scope s JOIN message m ON m.row_id = s.row_id
         WHERE m.chan = ?1 AND m.message_id = ?2 ORDER BY s.scope_key",
    )?;
    let scopes = statement
        .query_map(params![chan_id, id.as_str()], |row| row.get::<_, String>(0))?
        .filter_map(|key| key.map(|k| Scope::parse(&k)).transpose())
        .collect();
    scopes
}

pub(crate) fn thread(
    connection: &Connection,
    chan: &ChanKey,
    thread_id: &str,
) -> rusqlite::Result<Option<ThreadRecord>> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(None);
    };
    connection
        .query_row(
            "SELECT root_id, reply_count, reply_count_exact, last_activity_ms, held_name FROM thread
             WHERE chan = ?1 AND thread_id = ?2",
            params![chan_id, thread_id],
            |row| {
                Ok(ThreadRecord {
                    thread_id: thread_id.to_owned(),
                    root_id: row.get::<_, Option<String>>(0)?.map(MessageId),
                    reply_count: row
                        .get::<_, Option<i64>>(1)?
                        .and_then(|n| u64::try_from(n).ok()),
                    reply_count_exact: row.get(2)?,
                    last_activity_ms: row.get(3)?,
                    held_name: row.get(4)?,
                    held_name_observed: false,
                })
            },
        )
        .optional()
}

/// Every reply the file holds for each of `thread_ids`, oldest first, in ONE indexed read
/// (`message_by_thread` is `(chan, thread_id, created_ms)`): what a serve-time thread summary
/// is counted from (`#1986 vibe-talk-one-page-complete-rows`). Ids are bound, never spliced
/// into the SQL beyond the placeholder count, which is the page's own thread count. Threads
/// with no held replies are absent from the answer.
pub(crate) fn thread_facts(
    connection: &Connection,
    chan: &ChanKey,
    thread_ids: &[String],
) -> rusqlite::Result<Vec<ThreadFact>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok(Vec::new());
    };
    let marks = vec!["?"; thread_ids.len()].join(",");
    let sql = format!(
        "SELECT thread_id, message_id, author, author_id, author_is_bot, created_ms, content, content_partial
         FROM message
         WHERE chan = ? AND thread_id IN ({marks}) AND is_root = 0
         ORDER BY thread_id, created_ms, numeric_id"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(thread_ids.len() + 1);
    values.push(chan_id.into());
    values.extend(thread_ids.iter().map(|id| id.clone().into()));
    let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
        Ok((
            row.get::<_, String>(0)?,
            ThreadFactReply {
                id: MessageId(row.get::<_, String>(1)?),
                author: row.get(2)?,
                author_id: UserId(row.get::<_, String>(3)?),
                author_is_bot: row.get(4)?,
                created_ms: row.get(5)?,
                content: row.get(6)?,
                content_partial: row.get(7)?,
            },
        ))
    })?;
    let mut facts: Vec<ThreadFact> = Vec::new();
    for row in rows {
        let (thread_id, reply) = row?;
        match facts.last_mut() {
            Some(fact) if fact.thread_id == thread_id => fact.replies.push(reply),
            _ => facts.push(ThreadFact {
                thread_id,
                replies: vec![reply],
            }),
        }
    }
    Ok(facts)
}

/// Held root pins for `agents` newer than `after_ms`, newest first, and how many rows the
/// scan examined (`#2812`): ONE newest-first scan of `message_by_time` capped at
/// [`super::MAX_PIN_SCAN_ROWS`] rows **examined** (the cap is on the inner scan, before any
/// filter — none of the pin filters is indexed), then the pin predicate in Rust: top-level
/// (`is_root = 1 OR thread_id IS NULL`, so an unanswered root counts), human-authored, first
/// word `!@NAME` for an agent in `agents`, and not in `excluded` (`#3453` — the always-excluded
/// set, whatever the page is showing, since showing infrastructure shouldn't let it bind an
/// agent; filtered here, after the bounded scan, because the examined-row cap is deliberately
/// applied before any filter). The thread id is the row's `thread_id`, else the
/// held record's `thread.id` from `extra` (an unanswered root's row has no `thread_id`).
pub(crate) fn bang_pins(
    connection: &Connection,
    chan: &ChanKey,
    after_ms: i64,
    agents: &std::collections::HashSet<String>,
    excluded: &Excluded,
) -> rusqlite::Result<(Vec<super::BangPin>, usize)> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok((Vec::new(), 0));
    };
    let mut statement = connection.prepare(
        "SELECT message_id, created_ms, numeric_id, author_is_bot, is_root, thread_id, content, extra
         FROM message
         WHERE chan = ?1 AND created_ms > ?2
         ORDER BY created_ms DESC, numeric_id DESC LIMIT ?3",
    )?;
    let rows = statement.query_map(
        params![
            chan_id,
            after_ms,
            i64::try_from(super::MAX_PIN_SCAN_ROWS).unwrap_or(i64::MAX)
        ],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
            ))
        },
    )?;
    let mut pins = Vec::new();
    let mut examined = 0_usize;
    for row in rows {
        let (message_id, created_ms, numeric_id, author_is_bot, is_root, thread_id, content, extra) =
            row?;
        examined += 1;
        if author_is_bot || !(is_root || thread_id.is_none()) {
            continue;
        }
        let Some(agent) = crate::threads::bang_agent_of(&content) else {
            continue;
        };
        if !agents.contains(agent) {
            continue;
        }
        let thread_id = thread_id
            .filter(|id| !id.is_empty())
            .or_else(|| {
                serde_json::from_str::<serde_json::Value>(&extra)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("thread")
                            .and_then(|thread| thread.get("id"))
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
            })
            .unwrap_or_else(|| message_id.clone());
        if excluded.covers(Some(&thread_id), &message_id) {
            continue;
        }
        pins.push(super::BangPin {
            thread_id,
            root_message_id: MessageId(message_id),
            agent: agent.to_owned(),
            created_ms,
            numeric_id,
        });
    }
    Ok((pins, examined))
}

/// The `limit` threads of `chan` with the latest activity this view may list, newest first,
/// each with its root as the file holds it: a thread whose root the file does not hold, or that
/// says it has no replies while the file holds none for it, is not listed. A held reply rescues
/// a zero count here under the same `EXISTS` [`THREAD_COUNTED`] uses (`#3470`), because a reply
/// arriving after a clearing read keeps that read's count of none until some read counts the
/// thread again, and the totals already described it while this list dropped it. The predicate
/// is the place for it rather than the writer, since a held reply that names no root is one the
/// writer couldn't place on a record that way. Also when the latest read of Main's newest end
/// began, and whether a further listable thread stands past the limit. In ONE read transaction.
/// `#614 timeline-read-failures`; see [`super::MessageCache::thread_list`].
///
/// The limit applies after exclusion (`#3470`), and that's the whole point of this read's shape.
/// The list carries no cursor, so a limit the hidden weekly thread filled used to empty the
/// answer and offer no way back to the ordinary threads under it. `excluded` and `blocked`
/// therefore leave the SQL before `LIMIT` does, a root held only as a partial text doesn't spend
/// a place either (those threads all come back beside the limit, for the caller's unlisted
/// count), and one thread past the limit is what `has_more` answers from. A caller scanning for
/// nobody — the All synthesis looking for threads rooted before its stretch — passes an empty
/// set and keeps the whole file's list.
pub(crate) fn thread_list(
    connection: &Connection,
    chan: &ChanKey,
    limit: usize,
    excluded: &Excluded,
    blocked: &std::collections::HashSet<String>,
) -> rusqlite::Result<super::ThreadList> {
    let snapshot = connection.unchecked_transaction()?;
    let Some(chan_id) = chan_id(&snapshot, chan)? else {
        return Ok(super::ThreadList::default());
    };
    let main_checked_ms =
        head_by_id(&snapshot, chan_id, &Scope::Main.key())?.map(|record| record.checked_ms);
    let (threads, roots) = excluded_json(excluded);
    let mut blocked: Vec<&String> = blocked.iter().collect();
    blocked.sort();
    let blocked = serde_json::to_string(&blocked).unwrap_or_else(|_| "[]".to_owned());
    let read = |partial: i64, take: i64| -> rusqlite::Result<Vec<(ThreadRecord, CachedMessage)>> {
        let mut statement = snapshot.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS}, t.thread_id, t.reply_count, t.reply_count_exact,
                    t.last_activity_ms, t.held_name
             FROM thread t JOIN message m ON m.chan = t.chan AND m.message_id = t.root_id
             WHERE t.chan = ?1 AND {THREAD_KEPT}
               AND t.thread_id NOT IN (SELECT value FROM json_each(?4))
               AND m.is_root = 1
               AND (COALESCE(t.reply_count, 1) > 0
                    OR EXISTS (SELECT 1 FROM message rm
                                 WHERE rm.chan = t.chan
                                   AND rm.thread_id = t.thread_id
                                   AND rm.is_root = 0))
               AND m.content_partial = ?5
             ORDER BY t.last_activity_ms DESC, t.thread_id DESC LIMIT ?6"
        ))?;
        let rows = statement
            .query_map(
                params![chan_id, threads, roots, blocked, partial, take],
                |row| {
                    let root = cached(&chan.channel_id, row)?;
                    Ok((
                        ThreadRecord {
                            thread_id: row.get(10)?,
                            root_id: Some(root.message.id.clone()),
                            reply_count: row
                                .get::<_, Option<i64>>(11)?
                                .and_then(|n| u64::try_from(n).ok()),
                            reply_count_exact: row.get(12)?,
                            last_activity_ms: row.get(13)?,
                            held_name: row.get(14)?,
                            held_name_observed: false,
                        },
                        root,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    };
    let mut listed = read(
        0,
        i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX),
    )?;
    let has_more = listed.len() > limit;
    listed.truncate(limit);
    listed.extend(read(1, i64::MAX)?);
    listed.sort_by(|a, b| {
        b.0.last_activity_ms
            .cmp(&a.0.last_activity_ms)
            .then_with(|| b.0.thread_id.cmp(&a.0.thread_id))
    });
    snapshot.finish()?;
    Ok(super::ThreadList {
        threads: listed,
        has_more,
        main_checked_ms,
    })
}

/// One keyset page of `chan`'s effectively pinned threads ([`super::MessageCache::pinned_threads`]),
/// in ONE read transaction. Bang-bound defaults are found exactly, not through the bounded
/// binding scan: SQL prefilters to roots that can pin (`!@` first, top-level), Rust validates
/// the agent name with the same rule the page derives a default pin by, and past
/// [`super::MAX_PINNED_BANG_CANDIDATES`] examined roots the answer is marked incomplete.
/// `excluded` is the view's own set (`#3470`), dropped before paging so `total` stays honest —
/// by thread id, and by the root a record names where the classification knows only that root,
/// since an explicit pin for a threadless weekly root's thread shouldn't survive hiding on the
/// strength of a thread id nobody classed;
/// `no_bang` is the always-excluded one, because a shown system thread shouldn't acquire a
/// bang default pin even though a pin the owner recorded for it still stands. Excluded
/// candidates still consume the bang scan's cap, so `complete` stays conservative.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pinned_threads(
    connection: &Connection,
    chan: &ChanKey,
    explicit: &[(String, bool, i64)],
    excluded: &Excluded,
    no_bang: &Excluded,
    blocked: &std::collections::HashSet<String>,
    limit: usize,
    before: Option<(i64, &str)>,
) -> rusqlite::Result<super::PinnedThreads> {
    use std::collections::{BTreeMap, HashMap};

    // The effective set before the file is consulted: explicit pins by their pin time.
    let mut pin_ms: BTreeMap<String, i64> = BTreeMap::new();
    let mut unpinned: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (id, pinned, updated_ms) in explicit {
        if *pinned {
            pin_ms.insert(id.clone(), *updated_ms);
        } else {
            unpinned.insert(id.as_str());
        }
    }
    let page_of = |rows: Vec<super::PinnedThreadRow>, complete: bool| {
        let total = u64::try_from(rows.len()).unwrap_or(u64::MAX);
        let rest: Vec<super::PinnedThreadRow> = match before {
            Some((ms, id)) => rows
                .into_iter()
                .filter(|row| {
                    row.activity_ms < ms || (row.activity_ms == ms && row.thread_id.as_str() < id)
                })
                .collect(),
            None => rows,
        };
        let has_more = rest.len() > limit;
        let page: Vec<super::PinnedThreadRow> = rest.into_iter().take(limit).collect();
        let next_before = if has_more {
            page.last()
                .map(|row| format!("{}:{}", row.activity_ms, row.thread_id))
        } else {
            None
        };
        super::PinnedThreads {
            rows: page,
            total,
            has_more,
            next_before,
            complete,
        }
    };
    let snapshot = connection.unchecked_transaction()?;
    let Some(chan_id) = chan_id(&snapshot, chan)? else {
        // The file does not hold this channel: the explicit pins stand bare, and the
        // answer says it may be short (bang-bound defaults are unknowable here).
        let mut rows: Vec<super::PinnedThreadRow> = pin_ms
            .into_iter()
            .filter(|(id, _)| !excluded.contains_thread(id) && !blocked.contains(id))
            .map(|(thread_id, pin_ms)| super::PinnedThreadRow {
                thread_id,
                record: None,
                root: None,
                activity_ms: pin_ms,
                pin_ms,
            })
            .collect();
        rows.sort_by(|a, b| {
            b.activity_ms
                .cmp(&a.activity_ms)
                .then_with(|| b.thread_id.cmp(&a.thread_id))
        });
        snapshot.finish()?;
        return Ok(page_of(rows, false));
    };
    let mut complete = true;
    // Bang-bound defaults: roots that can pin, newest first, exact within the cap.
    let mut bang_roots: HashMap<String, String> = HashMap::new();
    {
        let mut statement = snapshot.prepare(
            "SELECT message_id, created_ms, thread_id, content, extra
             FROM message
             WHERE chan = ?1 AND (is_root = 1 OR thread_id IS NULL)
               AND substr(content, 1, 2) = '!@'
             ORDER BY created_ms DESC, numeric_id DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(
            params![
                chan_id,
                i64::try_from(super::MAX_PINNED_BANG_CANDIDATES + 1).unwrap_or(i64::MAX)
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?;
        let mut examined = 0_usize;
        for row in rows {
            let (message_id, created_ms, thread_id, content, extra) = row?;
            examined += 1;
            if examined > super::MAX_PINNED_BANG_CANDIDATES {
                complete = false;
                break;
            }
            if crate::threads::bang_agent_of(&content).is_none() {
                continue;
            }
            let thread_id = thread_id
                .filter(|id| !id.is_empty())
                .or_else(|| {
                    serde_json::from_str::<serde_json::Value>(&extra)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("thread")
                                .and_then(|thread| thread.get("id"))
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        })
                })
                .unwrap_or_else(|| message_id.clone());
            if no_bang.covers(Some(&thread_id), &message_id) {
                continue;
            }
            pin_ms.entry(thread_id.clone()).or_insert(created_ms);
            bang_roots.entry(thread_id).or_insert(message_id);
        }
    }
    for id in &unpinned {
        pin_ms.remove(*id);
    }
    let mut candidates: Vec<String> = pin_ms
        .keys()
        .filter(|id| {
            if excluded.contains_thread(id) {
                return false;
            }
            if blocked.contains(*id) {
                complete = false;
                return false;
            }
            true
        })
        .cloned()
        .collect();
    candidates.sort();
    // Records, roots and held activity for the candidates, in chunks.
    let mut records: HashMap<String, ThreadRecord> = HashMap::new();
    let mut roots: HashMap<String, CachedMessage> = HashMap::new();
    let mut activity: HashMap<String, i64> = HashMap::new();
    for chunk in candidates.chunks(500) {
        let marks = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        {
            let mut statement = snapshot.prepare(&format!(
                "SELECT thread_id, root_id, reply_count, reply_count_exact, last_activity_ms, held_name
                 FROM thread WHERE chan = ? AND thread_id IN ({marks})"
            ))?;
            let mut values: Vec<rusqlite::types::Value> = vec![chan_id.into()];
            values.extend(
                chunk
                    .iter()
                    .map(|id| rusqlite::types::Value::from(id.clone())),
            );
            let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
                Ok(ThreadRecord {
                    thread_id: row.get(0)?,
                    root_id: row.get::<_, Option<String>>(1)?.map(MessageId),
                    reply_count: row
                        .get::<_, Option<i64>>(2)?
                        .and_then(|n| u64::try_from(n).ok()),
                    reply_count_exact: row.get(3)?,
                    last_activity_ms: row.get(4)?,
                    held_name: row.get(5)?,
                    held_name_observed: false,
                })
            })?;
            for row in rows {
                let record = row?;
                records.insert(record.thread_id.clone(), record);
            }
        }
        {
            let mut statement = snapshot.prepare(&format!(
                "SELECT thread_id, MAX(created_ms) FROM message
                 WHERE chan = ? AND thread_id IN ({marks}) GROUP BY thread_id"
            ))?;
            let mut values: Vec<rusqlite::types::Value> = vec![chan_id.into()];
            values.extend(
                chunk
                    .iter()
                    .map(|id| rusqlite::types::Value::from(id.clone())),
            );
            let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (id, newest) = row?;
                activity.insert(id, newest);
            }
        }
        // Roots by thread (a held root names its thread), then by record root id and
        // by bang root id, for roots whose row names no thread.
        let mut root_ids: Vec<(String, String)> = chunk
            .iter()
            .filter_map(|id| {
                records
                    .get(id)
                    .and_then(|record| record.root_id.as_ref().map(|root| root.0.clone()))
                    .or_else(|| bang_roots.get(id).cloned())
                    .map(|root_id| (id.clone(), root_id))
            })
            .collect();
        root_ids.sort();
        root_ids.dedup();
        // A held root names its thread three ways, and a read must try them
        // all: the thread_id column (replies carry it; a root's row may not),
        // its own message id (the thread id on Slack and Discord), and the
        // thread id in its `extra` (an unanswered root's). Record and bang
        // root ids join the message-id arm.
        let mut by_message: Vec<String> = chunk.to_vec();
        by_message.extend(root_ids.iter().map(|(_, root_id)| root_id.clone()));
        by_message.sort();
        by_message.dedup();
        let message_marks = by_message.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let mut statement = snapshot.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS}, m.thread_id, m.message_id, m.extra FROM message m
             WHERE m.chan = ? AND m.is_root = 1
               AND (m.thread_id IN ({marks}) OR m.message_id IN ({message_marks})
                    OR json_extract(m.extra, '$.thread.id') IN ({marks}))"
        ))?;
        let mut values: Vec<rusqlite::types::Value> = vec![chan_id.into()];
        values.extend(
            chunk
                .iter()
                .map(|id| rusqlite::types::Value::from(id.clone())),
        );
        values.extend(
            by_message
                .iter()
                .map(|id| rusqlite::types::Value::from(id.clone())),
        );
        values.extend(
            chunk
                .iter()
                .map(|id| rusqlite::types::Value::from(id.clone())),
        );
        let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
            Ok((
                cached(&chan.channel_id, row)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, String>(11)?,
                row.get::<_, String>(12)?,
            ))
        })?;
        for row in rows {
            let (root, thread_id, message_id, extra) = row?;
            let thread_id = root_ids
                .iter()
                .find(|(_, root_id)| root_id == &message_id)
                .map(|(id, _)| id.clone())
                .or_else(|| thread_id.filter(|id| !id.is_empty()))
                .or_else(|| {
                    serde_json::from_str::<serde_json::Value>(&extra)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("thread")
                                .and_then(|thread| thread.get("id"))
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        })
                })
                .unwrap_or(message_id);
            if candidates.contains(&thread_id) {
                roots.entry(thread_id).or_insert(root);
            }
        }
    }
    let mut rows: Vec<super::PinnedThreadRow> = candidates
        .into_iter()
        .filter_map(|thread_id| {
            let pin = pin_ms.get(&thread_id).copied().unwrap_or(0);
            let record = records.remove(&thread_id);
            if record
                .as_ref()
                .and_then(|record| record.root_id.as_ref())
                .is_some_and(|root| excluded.contains_root(root.as_str()))
            {
                return None;
            }
            let root = roots.remove(&thread_id).and_then(|root| {
                if root.content_partial {
                    complete = false;
                    None
                } else {
                    Some(root)
                }
            });
            let newest = [
                record.as_ref().map(|record| record.last_activity_ms),
                activity.get(&thread_id).copied(),
                root.as_ref().map(|root| root.created_ms),
            ]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(pin);
            Some(super::PinnedThreadRow {
                thread_id,
                record,
                root,
                activity_ms: newest,
                pin_ms: pin,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.activity_ms
            .cmp(&a.activity_ms)
            .then_with(|| b.thread_id.cmp(&a.thread_id))
    });
    snapshot.finish()?;
    Ok(page_of(rows, complete))
}

/// How many threads the file holds for `chan`, and the latest activity among them, in ONE
/// aggregate read: the channel-wide half of a serve-time channel summary (`#1986
/// vibe-talk-one-page-complete-rows`). `(0, None)` for a channel the file does not hold.
/// `excluded` threads are left out of both halves, by thread id or by
/// the root their record names (`#3453`; transcripts counted here until
/// then, whatever the rows beside the total said), and so is a record
/// carrying only a name clock ([`THREAD_COUNTED`]). A caller using the
/// total as a scan bound passes an empty set instead, since a filtered
/// bound would under-scan; the clock records stay out either way, since a
/// list couldn't carry one and the bound still covers everything it could.
pub(crate) fn thread_totals(
    connection: &Connection,
    chan: &ChanKey,
    excluded: &Excluded,
) -> rusqlite::Result<(u64, Option<i64>)> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok((0, None));
    };
    let (threads, roots) = excluded_json(excluded);
    connection.query_row(
        &format!(
            "SELECT COUNT(*), MAX(t.last_activity_ms) FROM thread t \
             WHERE t.chan = ?1 AND {THREAD_KEPT} AND {THREAD_COUNTED}"
        ),
        params![chan_id, threads, roots],
        |row| {
            Ok((
                row.get::<_, i64>(0)
                    .map(|n| u64::try_from(n).unwrap_or(0))?,
                row.get::<_, Option<i64>>(1)?,
            ))
        },
    )
}

/// Thread records [`thread_list`] cannot list, in ONE aggregate read: those whose root row the
/// file does not hold as a root, and rooted ones counted at no replies with none held for them
/// either, under the list's own rescue (`#3470`), so the count doesn't call a thread missing
/// in the same answer that carries it. A thread list put
/// together from the file says so when either is nonzero for a provider whose own list would
/// carry them (`#2845 discord-all-cache-answer`). `excluded` threads
/// aren't among them (`#3470`): a list whose rows leave a hidden weekly
/// thread out shouldn't say in the same breath that it's missing one,
/// and an internal caller that wants the file's whole shortfall passes
/// an empty set.
pub(crate) fn thread_unlisted(
    connection: &Connection,
    chan: &ChanKey,
    excluded: &Excluded,
) -> rusqlite::Result<(u64, u64)> {
    let Some(chan_id) = chan_id(connection, chan)? else {
        return Ok((0, 0));
    };
    let (threads, roots) = excluded_json(excluded);
    connection.query_row(
        &format!(
            "SELECT \
               COALESCE(SUM(CASE WHEN NOT EXISTS (SELECT 1 FROM message m \
                 WHERE m.chan = t.chan AND m.message_id = t.root_id AND m.is_root = 1) \
                 THEN 1 ELSE 0 END), 0), \
               COALESCE(SUM(CASE WHEN EXISTS (SELECT 1 FROM message m \
                 WHERE m.chan = t.chan AND m.message_id = t.root_id AND m.is_root = 1) \
                 AND COALESCE(t.reply_count, 1) = 0 \
                 AND NOT EXISTS (SELECT 1 FROM message rm \
                                   WHERE rm.chan = t.chan \
                                     AND rm.thread_id = t.thread_id \
                                     AND rm.is_root = 0) \
                 THEN 1 ELSE 0 END), 0) \
             FROM thread t WHERE t.chan = ?1 AND {THREAD_KEPT} AND {THREAD_COUNTED}"
        ),
        params![chan_id, threads, roots],
        |row| {
            Ok((
                row.get::<_, i64>(0)
                    .map(|n| u64::try_from(n).unwrap_or(0))?,
                row.get::<_, i64>(1)
                    .map(|n| u64::try_from(n).unwrap_or(0))?,
            ))
        },
    )
}

/// Every provider the file holds an account record for, with how many channels and messages it
/// holds for it: the providers a route snapshot that does not name them must not sweep away
/// (`#1070 cache-account-mismatch-guard`). Detached channels of an erase in progress answer to
/// no provider key, so they are not counted.
pub(crate) fn known_providers(
    connection: &Connection,
) -> rusqlite::Result<Vec<(String, u64, u64)>> {
    let mut statement = connection.prepare(
        "SELECT a.provider_key, COUNT(DISTINCT c.chan), COUNT(m.chan)
         FROM account a
         LEFT JOIN channel c ON c.provider_key = a.provider_key
         LEFT JOIN message m ON m.chan = c.chan
         GROUP BY a.provider_key",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    rows.map(|row| {
        row.map(|(key, channels, messages)| {
            (
                key,
                u64::try_from(channels).unwrap_or(0),
                u64::try_from(messages).unwrap_or(0),
            )
        })
    })
    .collect()
}

pub(crate) fn account(
    connection: &Connection,
    provider_key: &str,
) -> rusqlite::Result<Option<Account>> {
    connection
        .query_row(
            "SELECT account_id, workspace_id, verified_ms, credential_fingerprint FROM account WHERE provider_key = ?1",
            [provider_key],
            |row| {
                Ok(Account {
                    account_id: row.get(0)?,
                    workspace_id: row.get(1)?,
                    verified_ms: row.get(2)?,
                    credential_fingerprint: row.get(3)?,
                })
            },
        )
        .optional()
}

/// Where the full-history walk of one channel stands, if it has begun. `#595 cache-full-history`.
pub(crate) fn frontier(
    connection: &Connection,
    chan: &ChanKey,
) -> rusqlite::Result<Option<super::Frontier>> {
    let Some(id) = chan_id(connection, chan)? else {
        return Ok(None);
    };
    // A file from before schema 6 has no progress column: its `updated_ms` is the
    // progress such a record can vouch for.
    let has_progress: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('backfill')
                        WHERE name = 'last_progress_ms')",
        [],
        |row| row.get(0),
    )?;
    let columns = if has_progress {
        "cursor, below_ms, cycle_started_ms, cycle_pages, complete_ms,
         complete_started_ms, complete_pages, updated_ms, cycle_gaps, last_progress_ms"
    } else {
        "cursor, below_ms, cycle_started_ms, cycle_pages, complete_ms,
         complete_started_ms, complete_pages, updated_ms, cycle_gaps"
    };
    connection
        .query_row(
            &format!("SELECT {columns} FROM backfill WHERE chan = ?1"),
            [id],
            |row| {
                let updated_ms: i64 = row.get(7)?;
                Ok(super::Frontier {
                    cursor: row.get(0)?,
                    below_ms: row.get(1)?,
                    cycle_started_ms: row.get(2)?,
                    cycle_pages: row.get(3)?,
                    complete_ms: row.get(4)?,
                    complete_started_ms: row.get(5)?,
                    complete_pages: row.get(6)?,
                    updated_ms,
                    cycle_gaps: row.get(8)?,
                    last_progress_ms: if has_progress {
                        row.get(9)?
                    } else {
                        updated_ms
                    },
                })
            },
        )
        .optional()
}

/// What the file holds of one channel: its messages and their oldest and newest, through the
/// time index alone (no row is read, so `content_bytes` is 0). What Settings' history line polls.
/// `#602 history-settings-and-limits`.
pub(crate) fn channel_stats_of(
    connection: &Connection,
    chan: &ChanKey,
) -> rusqlite::Result<Option<super::ChannelStats>> {
    connection
        .query_row(
            "SELECT COUNT(m.created_ms), MIN(m.created_ms), MAX(m.created_ms)
             FROM channel ch LEFT JOIN message m INDEXED BY message_by_time ON m.chan = ch.chan
             WHERE ch.provider_key = ?1 AND ch.channel_id = ?2",
            [chan.provider_key.as_str(), chan.channel_id.as_str()],
            |row| {
                Ok(super::ChannelStats {
                    chan: chan.clone(),
                    messages: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
                    content_bytes: 0,
                    oldest_ms: row.get(1)?,
                    newest_ms: row.get(2)?,
                })
            },
        )
        .optional()
}

/// What the file holds of each channel it names, erased ones aside: the history diagnostics and
/// the storage projection. `#595 cache-full-history`.
pub(crate) fn channel_stats(connection: &Connection) -> rusqlite::Result<Vec<super::ChannelStats>> {
    let mut statement = connection.prepare(
        "SELECT ch.provider_key, ch.channel_id, COUNT(m.row_id), COALESCE(SUM(LENGTH(m.content)), 0),
                MIN(m.created_ms), MAX(m.created_ms)
         FROM channel ch LEFT JOIN message m ON m.chan = ch.chan
         WHERE ch.provider_key <> ?1
         GROUP BY ch.chan ORDER BY ch.provider_key, ch.channel_id",
    )?;
    let stats = statement
        .query_map([super::writer::ERASED_PROVIDER], |row| {
            Ok(super::ChannelStats {
                chan: ChanKey {
                    provider_key: row.get(0)?,
                    channel_id: row.get(1)?,
                },
                messages: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                content_bytes: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                oldest_ms: row.get(4)?,
                newest_ms: row.get(5)?,
            })
        })?
        .collect();
    stats
}

/// The earliest time any coverage interval of a channel still on the file's list starts at: how
/// far back the cache has proven it holds a scope's whole listing, somewhere. `None` with no
/// coverage. A channel being erased is not counted: no read can reach it any more.
pub(crate) fn oldest_covered(connection: &Connection) -> rusqlite::Result<Option<i64>> {
    connection.query_row(
        "SELECT MIN(c.t0_ms) FROM coverage c JOIN channel ch ON ch.chan = c.chan
         WHERE ch.provider_key <> ?1",
        [super::writer::ERASED_PROVIDER],
        |row| row.get(0),
    )
}

/// The milliseconds of message time the coverage of every listed channel's `main` and `flat`
/// scopes spans, summed. A channel being erased is not counted.
pub(crate) fn covered_ms(connection: &Connection) -> rusqlite::Result<i64> {
    connection.query_row(
        "SELECT COALESCE(SUM(c.t1_ms - c.t0_ms), 0) FROM coverage c
         JOIN channel ch ON ch.chan = c.chan
         WHERE ch.provider_key <> ?1 AND c.scope_key IN ('main', 'flat')",
        [super::writer::ERASED_PROVIDER],
        |row| row.get(0),
    )
}

pub(crate) fn counts(connection: &Connection) -> rusqlite::Result<Counts> {
    let number = |sql: &str| -> rusqlite::Result<u64> {
        connection
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .map(|n| u64::try_from(n).unwrap_or(0))
    };
    Ok(Counts {
        messages: number("SELECT COUNT(*) FROM message")?,
        channels: number("SELECT COUNT(*) FROM channel")?,
        tombstones: number("SELECT COUNT(*) FROM tombstone")?,
        intervals: number("SELECT COUNT(*) FROM coverage")?,
    })
}
