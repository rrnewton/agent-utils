//! The single writer: one thread that owns the cache's read-write connection, applies every
//! queued operation in sequence order, and does the cache's slow work in short steps between
//! batches.
//!
//! - **Batches are time-bounded.** Observations are applied in one transaction until the queue is
//!   empty, [`BATCH`] has passed, or a barrier raised the flush flag; then the batch commits and
//!   is published to barrier waiters at once, whatever comes after it. There are no savepoints:
//!   FTS5 writes its pending terms out as a new index segment at every savepoint, so one per
//!   observation would leave a segment per message. When an observation fails, the batch is
//!   rolled back and its observations are applied again one transaction each, so only the
//!   failing one is lost; and that one is recorded as a drop of its channel, in memory at once and
//!   in the file as soon as it takes writes (at the latest in the writer's last turn, when it is
//!   closed or its cache handle dropped), since what it carried (an edit, a deletion) is left out
//!   exactly as a dropped offer's is.
//! - **Control operations** (an erase, a sweep, maintenance) run alone, after the batch before
//!   them has committed and been published, and are published themselves as soon as their own
//!   short transaction commits. An erase detaches the channel's rows from its name (no read can
//!   reach them from then on) and leaves deleting them to background steps; once it has committed,
//!   the channel is recorded as a drop, since it forgot the deletions and edits the live feed
//!   delivered for it ([`Writer::forget_feed`]). An erase the file refuses is owed: what it covers stays blocked, and a background step tries it again after a
//!   backoff until the file takes it. A refused sweep still erases every channel it left out,
//!   even one a later route snapshot names again.
//! - **Background work runs in steps** of about [`STEP`], one transaction each, alternating with
//!   the queue so that neither starves the other: the rows of erased channels, expired
//!   tombstones, the age and revalidation pass, eviction, rebuilding `search_text`, compacting the
//!   index after deletions by marker, giving free pages back, checkpoints, merging the index's
//!   segments (fitted in among long-running work, too), and the hourly integrity check at a quiet
//!   moment. Steps that write their index entries out at the end learn how long to work first.
//! - **The full-text index never merges inside a batch.** FTS5 `automerge` is off and merging is
//!   background work, so a batch's commit writes its own rows' entries and nothing more. A
//!   deletion's cost in the index is paid where it is measured: whatever deleted index entries
//!   flushes them before the batch or step decides whether to go on.
//! - **Deleted text leaves the index at once, or a compaction is owed.** FTS5 `secure-delete` is
//!   on at every commit, so a tombstone or an edit takes the old text out of the index's pages
//!   in place. A bulk deletion (an erase or age pass large enough to pay for it, eviction, a
//!   rebuild of `search_text`) turns it off INSIDE its own transaction, deletes by marker, turns
//!   it back on before committing, and records the compaction it owes in the same transaction (a
//!   rebuild that rewrote rows also builds the index afresh as it ends: see `rebuild_step`);
//!   the compaction is tracked to its end through the index's structure record
//!   ([`super::structure`]).
//! - **The log is checkpointed off this thread.** SQLite's automatic checkpoint is off; the
//!   checkpointer copies the log back concurrently, and this thread only checkpoints it itself
//!   when it has grown large and the checkpointer has nearly caught up, or to truncate it after
//!   a deletion.
//! - **What the store's summaries must follow is sent after the commit.** A message tombstoned
//!   because it was deleted upstream, a message whose text was replaced by newer text, and an
//!   erased channel each leave a [`WriterEvent`], held until the transaction that did it commits
//!   and then sent without waiting; a transaction rolled back sends nothing.
//! - **Hot statements are prepared once per connection**, in this thread's frame.
//! - **Every merge rule is in [`crate::cache::merge`]**; this file applies them. It never uses a
//!   replacing insert: a conflicting row would be deleted without its delete trigger, leaving its
//!   old text in the full-text index for good. Every upsert is a read, a decision, and an
//!   `INSERT` or an `UPDATE`, and `search_text` is set only when it changed.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension as _, Statement};

use super::checkpoint::Checkpointer;
use super::coverage::{self, Head, Interval, Params};
use super::merge::{self, Arrival, Held, Offered, Verdict};
use super::reader::HeadRecord;
use super::rows::{self, Extra};
use super::schema::sqlite_code;
use super::structure;
use super::{
    file, lock, CacheError, ChanKey, Currency, DropRecord, Envelope, Erasing, Incoming, ListEnd,
    ListStart, Listing, Maintenance, Observation, Op, Push, Refused, RouteSnapshot, Scope, Shared,
    Stamp, Stats, ThreadRecord, WriterEvent, BATCH, DELETE_CHUNK, REVALIDATE_WITHIN_MS, STEP,
    TOMBSTONE_KEEP_MS,
};
use crate::model::{ChannelId, MessageId};

/// How often the hourly pass runs.
const HOURLY: Duration = Duration::from_secs(60 * 60);
/// How often the weekly merge runs, in local milliseconds.
const WEEKLY_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// How long the queue must have been quiet before the hourly integrity check runs: it reads the
/// whole index in one statement.
const IDLE_FOR: Duration = Duration::from_secs(1);
/// How long a `TRUNCATE` checkpoint that found a reader waits before it tries again.
const CHECKPOINT_RETRY: Duration = Duration::from_millis(250);
/// How long a truncation waits, past its retry time, for the checkpointer to catch up before
/// it goes ahead anyway.
const TRUNCATE_PATIENCE: Duration = Duration::from_secs(2);
/// How long background work rests after a step failed; doubled after each failure in a row, up
/// to a minute.
const BACKOFF: Duration = Duration::from_secs(1);
/// The most doublings of [`BACKOFF`].
const BACKOFF_DOUBLINGS: u32 = 6;
/// Rows one deletion step picks; the step stops earlier when its time is up.
const PICK: i64 = 256;
/// A bulk deletion of at least one row in this many (and at least [`MARKER_MIN`] rows) deletes by
/// marker and compacts afterwards. Below it, rows leave the index in place: measured on 60k rows,
/// in place costs about 5 ms and some hundreds of kilobytes of log per row, by marker about a
/// tenth of a millisecond, and the compaction rewrites the index once, about a kilobyte a row.
const MARKER_RATIO: i64 = 400;
/// The fewest rows a bulk deletion deletes by marker.
const MARKER_MIN: i64 = 32;
/// Once the write-ahead log is past this, the writer checkpoints it itself between steps, as soon
/// as the checkpointer has nearly caught up: the checkpointer cannot finish while the writer
/// never pauses, and a log is restarted only by a write that finds every frame copied back. The
/// writer then copies only the last few frames, and its sync has little left to write.
const WAL_HIGH_BYTES: u64 = 32 * 1024 * 1024;
/// Past this the writer checkpoints the log whether the checkpointer has caught up or not.
const WAL_CEILING_BYTES: u64 = 128 * 1024 * 1024;
/// "Nearly caught up": at most this many frames (four kilobytes each) left to copy.
const SMALL_BACKLOG: i64 = 512;
/// While one kind of background work runs on, a merge step is fitted in after this many of its
/// steps, so that the index's segments never pile up into a merge FTS5 would force on a commit.
const MERGE_EVERY: u32 = 2;
/// Row ids one step of the revalidation pass examines.
const WINDOW: i64 = 1_024;
/// Rows one `search_text` rebuild step picks.
const REBUILD_PICK: i64 = 128;
/// Pages of the full-text index one merge step writes.
const MERGE_PAGES: i64 = 64;
/// Pages of the full-text index one compaction step writes.
const COMPACT_PAGES: i64 = 100;
/// Free pages one vacuum step gives back.
const VACUUM_PAGES: i64 = 256;
/// Free pages the hourly pass gives back at most.
const HOURLY_VACUUM_PAGES: i64 = 256;
/// Pages the weekly merge writes.
const WEEKLY_MERGE_PAGES: i64 = 500;
/// [`DELETE_CHUNK`] as SQLite binds it.
#[allow(clippy::cast_possible_wrap)]
const CHUNK_LIMIT: i64 = DELETE_CHUNK as i64;
/// The writer's page cache, as SQLite spells a size in KiB: negative.
const WRITER_CACHE_KIB: i64 = -32_768;
/// The most eviction rounds (delete, compact, measure) between two hourly passes.
const EVICTION_ROUNDS: usize = 6;
/// FTS5 `usermerge`: a background merge combines a level's segments once it has this many.
const USERMERGE: i64 = 4;
/// `usermerge` while a compaction runs: the compaction's own merge, and any level of new
/// segments, may then always go on.
const COMPACT_USERMERGE: i64 = 2;
/// The provider key an erased channel's row is renamed to until its rows are gone. Configured
/// provider keys are lowercase letters, digits and hyphens, so it can never be one.
pub(crate) const ERASED_PROVIDER: &str = "(erased)";

/// Open the read-write connection. The file already exists: it was created `0600` first.
pub(crate) fn open_connection(path: &Path) -> Result<Connection, CacheError> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| CacheError::Sqlite(sqlite_code(&e)))
}

/// Open the read-write connection onto a shared-cache in-memory database
/// (`#2846 serve-off-upstream-first`): the anchor connection keeps it alive.
pub(crate) fn open_connection_uri(uri: &str) -> Result<Connection, CacheError> {
    Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| CacheError::Sqlite(sqlite_code(&e)))
}

/// Occupied bytes of the database the writer holds: page_count × page_size.
/// The memory backing's trim gate measure (`#2846` D1).
fn occupied_bytes(connection: &Connection) -> rusqlite::Result<u64> {
    let pages: i64 = connection.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let size: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    Ok(pages.max(0) as u64 * size.max(0) as u64)
}

/// The `search_text` rules a file was built with.
pub(crate) fn search_text_version(connection: &Connection) -> Option<String> {
    connection
        .query_row(
            "SELECT value FROM meta WHERE key = 'search_text_version'",
            [],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten()
}

/// The writer thread's body. `generation` is the file generation it serves; `started` is told
/// once its first steps are done.
pub(crate) fn run(
    connection: Connection,
    rx: &Receiver<Envelope>,
    shared: &Arc<Shared>,
    path: &Path,
    generation: u64,
    started: &mpsc::Sender<()>,
) {
    let ack = match Hot::prepare(&connection) {
        Ok(hot) => {
            // A memory database has no log to checkpoint (`#2846` D1).
            let checkpointer = match if shared.memory {
                Err(CacheError::Unavailable("memory backing".to_owned()))
            } else {
                Checkpointer::start(path, Arc::clone(shared))
            } {
                Ok(checkpointer) => Some(checkpointer),
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "the message cache checkpointer did not start; the writer checkpoints itself"
                    );
                    None
                }
            };
            let mut writer = Writer {
                conn: &connection,
                shared,
                hot,
                path,
                checkpointer,
                generation,
                work: Work::default(),
                last_hourly: Instant::now(),
                last_batch: Instant::now(),
                backoff_until: None,
                failures: 0,
                unflushed: 0,
                backfill_armed: false,
                pace_markers: Pace::new(),
                pace_rebuild: Pace::new(),
                since_merge: 0,
                events: Vec::new(),
                detached: Vec::new(),
            };
            writer.start();
            let _ = started.send(());
            writer.run(rx)
        }
        Err(error) => {
            tracing::warn!(
                code = %sqlite_code(&error),
                "the message cache writer could not prepare its statements; nothing will be cached"
            );
            let _ = started.send(());
            None
        }
    };
    if shared.epochs.generation() == generation {
        shared.seq.set_busy(false);
    }
    let _ = connection.close();
    // Whatever is still queued will never be applied: give its bytes back.
    while let Ok(envelope) = rx.try_recv() {
        shared.budget.release(envelope.bytes);
        if let Op::Close { ack } = envelope.op {
            let _ = ack.send(());
        }
    }
    if let Some(ack) = ack {
        let _ = ack.send(());
    }
}

/// The statements every observation uses, prepared once per connection.
struct Hot<'c> {
    chan_select: Statement<'c>,
    chan_insert: Statement<'c>,
    chan_dropped: Statement<'c>,
    row_select: Statement<'c>,
    row_insert: Statement<'c>,
    row_update: Statement<'c>,
    row_update_search: Statement<'c>,
    row_vouch: Statement<'c>,
    scope_vouch: Statement<'c>,
    row_delete: Statement<'c>,
    scope_insert: Statement<'c>,
    tomb_select: Statement<'c>,
    tomb_upsert: Statement<'c>,
    tomb_delete: Statement<'c>,
    claim_select: Statement<'c>,
    thread_upsert: Statement<'c>,
    thread_name_update: Statement<'c>,
    thread_exists: Statement<'c>,
    fts_flush: Statement<'c>,
    fts_config: Statement<'c>,
}

impl<'c> Hot<'c> {
    fn prepare(conn: &'c Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            chan_select: conn
                .prepare("SELECT chan FROM channel WHERE provider_key = ?1 AND channel_id = ?2")?,
            chan_insert: conn.prepare(
                "INSERT INTO channel (provider_key, channel_id, dropped_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT (provider_key, channel_id) DO NOTHING",
            )?,
            chan_dropped: conn.prepare("SELECT dropped_ms FROM channel WHERE chan = ?1")?,
            row_select: conn.prepare(
                "SELECT row_id, numeric_id, created_ms, edited_ms, observed_ms, home_scope,
                        thread_id, is_root, reply_to, author_id, author, author_is_bot, content,
                        content_hash, content_partial, search_text, extra
                 FROM message WHERE chan = ?1 AND message_id = ?2",
            )?,
            row_insert: conn.prepare(
                "INSERT INTO message (chan, message_id, numeric_id, created_ms, edited_ms,
                        observed_ms, home_scope, thread_id, is_root, reply_to, author_id, author,
                        author_is_bot, content, content_hash, content_partial, search_text, extra)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18)",
            )?,
            row_update: conn.prepare(
                "UPDATE message SET numeric_id = ?2, edited_ms = ?3, observed_ms = ?4,
                        thread_id = ?5, is_root = ?6, reply_to = ?7, author_id = ?8, author = ?9,
                        author_is_bot = ?10, content = ?11, content_hash = ?12,
                        content_partial = ?13, extra = ?14
                 WHERE row_id = ?1",
            )?,
            row_update_search: conn
                .prepare("UPDATE message SET search_text = ?2 WHERE row_id = ?1")?,
            row_vouch: conn.prepare(
                "UPDATE message SET observed_ms = ?3
                 WHERE chan = ?1 AND message_id = ?2 AND observed_ms < ?3",
            )?,
            scope_vouch: conn.prepare(
                "UPDATE message_scope SET vouched_ms = ?4
                 WHERE chan = ?1 AND scope_key = ?2
                   AND row_id = (SELECT row_id FROM message WHERE chan = ?1 AND message_id = ?3)
                   AND (vouched_ms IS NULL OR vouched_ms < ?4)",
            )?,
            row_delete: conn.prepare("DELETE FROM message WHERE row_id = ?1")?,
            scope_insert: conn.prepare(
                "INSERT INTO message_scope (chan, scope_key, created_ms, row_id)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            )?,
            tomb_select: conn
                .prepare("SELECT deleted_ms FROM tombstone WHERE chan = ?1 AND message_id = ?2")?,
            tomb_upsert: conn.prepare(
                "INSERT INTO tombstone (chan, message_id, created_ms, deleted_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (chan, message_id)
                 DO UPDATE SET deleted_ms = MAX(tombstone.deleted_ms, excluded.deleted_ms)",
            )?,
            tomb_delete: conn
                .prepare("DELETE FROM tombstone WHERE chan = ?1 AND message_id = ?2")?,
            // The claim of one scope that starts at or before an instant: the one that holds it,
            // if any does.
            claim_select: conn.prepare(
                "SELECT t1_ms, listed_ms FROM coverage
                 WHERE chan = ?1 AND scope_key = ?2 AND t0_ms <= ?3
                 ORDER BY t0_ms DESC LIMIT 1",
            )?,
            // A record derived from a reply carries no count and answers nothing about the held
            // name, and it changes the stored record only when it moves the activity forward or
            // names the root: re-listing a thread's replies writes nothing. The name itself
            // isn't in the update at all any more (`#3470`). Coalescing it here is what made a
            // held name impossible to clear, since an absence was the only thing a summary whose
            // root explained its title could say, and the `WHERE` beside it let any different
            // name write whatever `verified_ms` said. A new record still starts with the name
            // its observation carried, and `thread_name_update` below owns every change after
            // that, under the name's own clock.
            thread_upsert: conn.prepare(
                "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact,
                        last_activity_ms, verified_ms, held_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (chan, thread_id) DO UPDATE SET
                    root_id = COALESCE(excluded.root_id, thread.root_id),
                    reply_count = CASE
                        WHEN excluded.reply_count IS NOT NULL
                         AND excluded.verified_ms >= thread.verified_ms
                        THEN excluded.reply_count ELSE thread.reply_count END,
                    reply_count_exact = CASE
                        WHEN excluded.reply_count IS NOT NULL
                         AND excluded.verified_ms >= thread.verified_ms
                        THEN excluded.reply_count_exact ELSE thread.reply_count_exact END,
                    last_activity_ms = MAX(thread.last_activity_ms, excluded.last_activity_ms),
                    verified_ms = CASE
                        WHEN excluded.reply_count IS NOT NULL
                        THEN MAX(thread.verified_ms, excluded.verified_ms)
                        ELSE thread.verified_ms END
                 WHERE (excluded.root_id IS NOT NULL AND thread.root_id IS NOT excluded.root_id)
                    OR excluded.last_activity_ms > thread.last_activity_ms
                    OR (excluded.reply_count IS NOT NULL
                        AND (excluded.verified_ms > thread.verified_ms
                             OR (excluded.verified_ms = thread.verified_ms
                                 AND (thread.reply_count IS NOT excluded.reply_count
                                      OR thread.reply_count_exact <> excluded.reply_count_exact))))",
            )?,
            // What a summary proved about a thread's held name, applied on its own and under a
            // clock of the name's own (`#3470`, schema 9). The count's guard couldn't do this
            // work. `verified_ms` moves whenever a count arrives, so a root row advances it
            // without saying anything about the name, and a name-bearing summary counting
            // nothing doesn't move it at all; a page observed in between could still land
            // afterwards and put a weekly name back onto a thread somebody had renamed. The
            // update writes the clock even where the name hasn't changed, because skipping a
            // same-name write would leave the clock behind for exactly that intermediate page
            // to win with. `<=` matches the count's tie rule, so the later call at one instant
            // is the one that stands, and a `NULL` clock takes the first answer there is.
            thread_name_update: conn.prepare(
                "UPDATE thread SET held_name = ?3, held_name_ms = ?4
                 WHERE chan = ?1 AND thread_id = ?2
                   AND (held_name_ms IS NULL OR held_name_ms <= ?4)",
            )?,
            thread_exists: conn.prepare(
                "SELECT 1 FROM thread WHERE chan = ?1 AND thread_id = ?2",
            )?,
            fts_flush: conn.prepare("INSERT INTO message_fts (message_fts) VALUES ('flush')")?,
            fts_config: conn
                .prepare("INSERT INTO message_fts (message_fts, rank) VALUES (?1, ?2)")?,
        })
    }
}

/// A stored message row, as the writer reads it to decide.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    row_id: i64,
    numeric_id: Option<i64>,
    created_ms: i64,
    edited_ms: Option<i64>,
    observed_ms: i64,
    home_scope: String,
    thread_id: Option<String>,
    is_root: bool,
    reply_to: Option<String>,
    author_id: String,
    author: String,
    author_is_bot: bool,
    content: String,
    content_hash: String,
    content_partial: bool,
    search_text: String,
    extra: String,
}

impl Row {
    fn from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            row_id: row.get(0)?,
            numeric_id: row.get(1)?,
            created_ms: row.get(2)?,
            edited_ms: row.get(3)?,
            observed_ms: row.get(4)?,
            home_scope: row.get(5)?,
            thread_id: row.get(6)?,
            is_root: row.get(7)?,
            reply_to: row.get(8)?,
            author_id: row.get(9)?,
            author: row.get(10)?,
            author_is_bot: row.get(11)?,
            content: row.get(12)?,
            content_hash: row.get(13)?,
            content_partial: row.get(14)?,
            search_text: row.get(15)?,
            extra: row.get(16)?,
        })
    }
}

/// The scope key a row's home scope stands for.
fn home_key(home_scope: &str, thread_id: Option<&str>) -> String {
    match home_scope {
        "thread" => format!("thread:{}", thread_id.unwrap_or_default()),
        other => other.to_owned(),
    }
}

fn later(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, None) => a,
        (None, b) => b,
    }
}

fn micros(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn count_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// What became of one observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Applied,
    /// An erase came after its read started.
    Stale,
    /// Its channel is not in the route snapshot.
    Unrouted,
    /// SQLite refused it, alone in its own transaction.
    Failed,
}

/// What became of one row offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upserted {
    /// Written or found unchanged, or not a row the file keeps; or a copy seen before a later
    /// listing of its home scope proved its stretch without it, which leaves a tombstone.
    Written,
    /// Refused: a tombstone the file holds came after the copy was seen. When the tombstone is
    /// the cache's own (an erase of another scope the message belongs to), the message may still
    /// be listed where the copy was.
    HeldByTombstone,
}

/// The age and revalidation pass, in progress.
#[derive(Debug)]
struct Expire {
    /// Each channel's age cutoff, by interned id.
    cutoffs: HashMap<i64, i64>,
    /// The latest of them: no row at or after it is too old for any channel.
    max_cutoff: i64,
    /// Rows observed before this, and covered by no edit-aware read since, go.
    week_ago: i64,
    /// The newest row id when the pass began: the revalidation phase stops there.
    until: i64,
    /// Rows the file held when the pass began, and rows the pass has deleted so far: once it
    /// has deleted enough to pay for a compaction, it goes on by marker.
    total: i64,
    deleted: i64,
    phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Coverage raised to each channel's cutoff, in one step, before any row below it goes: a
    /// claim is weakened before its rows are deleted, never after, so no read between two steps
    /// finds a claim over rows already gone. No claim reaches below the cutoff again: a write
    /// stamps none below its own cutoff, which is never older than the plan's.
    Floors,
    /// Rows older than their channel's cutoff, oldest first, after this (created, row id).
    Age { after: (i64, i64) },
    /// Rows nothing revalidated within a week, by row id after this; and, in each step's own
    /// transaction, every claim and head not revalidated within it either.
    Revalidate { after: i64 },
}

/// A compaction in progress.
#[derive(Debug)]
struct Compact {
    started: Instant,
    /// The segment its merge writes, once its first step has begun that merge.
    output: Option<u64>,
    steps: u32,
    /// Past this many steps (four times what the index's size suggests) it finishes in one go.
    cap: u32,
}

/// What a compaction step found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    /// Its merge, writing this segment, goes on.
    Going(u64),
    /// Its merge is over.
    Done,
    /// It cannot tell, for this reason.
    Unsure(&'static str),
}

/// The background work waiting.
#[derive(Debug, Default)]
struct Work {
    /// Detached (erased) channels still hold rows.
    erase: bool,
    /// Tombstones deleted before this local time are to go.
    tombstones: Option<i64>,
    expire: Option<Expire>,
    /// Rows the current eviction round has still to delete.
    evict: Option<usize>,
    /// Eviction rounds since the last hourly pass, or since the file was last under its target.
    rounds: usize,
    /// A compaction should run: marker deletions have left the index larger than it need be.
    compact_due: bool,
    compact: Option<Compact>,
    /// Free pages to give back: `Some(None)` until none are left, `Some(Some(n))` at most `n`.
    vacuum: Option<Option<i64>>,
    /// A merge step may find segments to merge.
    merge: bool,
    /// Pages the weekly merge has still to write.
    weekly_pages: i64,
    /// The hourly integrity check is waiting for a quiet moment, since this instant.
    integrity_since: Option<Instant>,
    /// A drop the process remembers may be missing from the file: its own write, or the write of
    /// an observation it stands for, failed ([`Writer::drops_step`]).
    drops: bool,
    /// Erases whose transaction failed, tried again after a backoff until they succeed
    /// ([`Writer::owed_step`]). What each covers is blocked meanwhile ([`Shared::erase_failed`]).
    owed: Vec<Owed>,
    /// Deleted text may still be in the write-ahead log.
    checkpoint: bool,
    /// Not before this: the last `TRUNCATE` found a reader.
    checkpoint_after: Option<Instant>,
    /// Since when deleted text has been waiting to leave the log.
    truncate_since: Option<Instant>,
    /// Whether the erase in progress deletes by marker; decided at its first step.
    erase_markers: Option<bool>,
    /// Markers were written while a compaction ran: its merge did not take them in, so another
    /// compaction must follow it.
    compact_again: bool,
}

/// An erase the file refused (a full disk, a lock held too long), owed until it succeeds: a cache
/// that cannot forget something must not serve it either, and must go on trying to forget it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Owed {
    Channels(Vec<ChanKey>),
    Provider(String),
    Scope {
        chan: ChanKey,
        scope_key: String,
    },
    /// The sweeps to these route snapshots. Each moved the epochs of the channels it left out
    /// before the file refused it, so what was on its way to the file for them from before was
    /// dropped unwritten; and so each such channel is erased when the sweep is carried out,
    /// whatever the latest snapshot says of it. Carried out with a sweep to the latest snapshot.
    Sweep(Vec<Arc<RouteSnapshot>>),
}

/// One kind of background step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Task {
    Drops,
    Owed,
    Erase,
    Tombstones,
    Expire,
    Evict,
    Rebuild,
    Compact,
    Vacuum,
    Checkpoint,
    Merge,
    Integrity,
}

impl Task {
    fn name(self) -> &'static str {
        match self {
            Self::Drops => "drop record",
            Self::Owed => "owed erase",
            Self::Erase => "erase",
            Self::Tombstones => "tombstones",
            Self::Expire => "age limit",
            Self::Evict => "eviction",
            Self::Rebuild => "search text rebuild",
            Self::Compact => "compaction",
            Self::Vacuum => "incremental vacuum",
            Self::Checkpoint => "checkpoint",
            Self::Merge => "merge",
            Self::Integrity => "integrity check",
        }
    }
}

struct Writer<'c> {
    conn: &'c Connection,
    shared: &'c Shared,
    hot: Hot<'c>,
    path: &'c Path,
    /// Copies the log back into the database off this thread. `None` if it could not start:
    /// then SQLite's automatic checkpoint stays on and this thread truncates the log itself.
    checkpointer: Option<Checkpointer>,
    generation: u64,
    work: Work,
    last_hourly: Instant,
    last_batch: Instant,
    backoff_until: Option<Instant>,
    /// Steps that have failed in a row.
    failures: u32,
    /// Index entries deleted since the index last flushed: their cost is paid at the flush.
    unflushed: usize,
    /// Something has written since this thread last checkpointed the log itself. A checkpoint
    /// does not shrink the log file (the next write transaction restarts it), so without this
    /// it would see the same large file and checkpoint again for ever.
    backfill_armed: bool,
    /// How long marker deletions, and rebuilds of `search_text`, work before writing their
    /// index entries out, learnt from how long their steps took.
    pace_markers: Pace,
    pace_rebuild: Pace,
    /// Background steps since the last merge step.
    since_merge: u32,
    /// What the transaction under way has done that the store must follow: sent when it commits
    /// ([`Writer::announce`]), dropped when it rolls back.
    events: Vec<WriterEvent>,
    /// The channels the transaction under way has erased whole ([`Writer::detach`]): each recorded
    /// as a drop when it commits ([`Writer::forget_feed`]), and forgotten when it rolls back.
    detached: Vec<ChanKey>,
}

/// How long one kind of step works before it writes its index entries out, which takes a time
/// that grows with the work and that the step cannot see coming: halved when a step overran
/// [`STEP`], grown by a quarter when one took less than half of it.
#[derive(Clone, Copy, Debug)]
struct Pace {
    budget: Duration,
}

impl Pace {
    fn new() -> Self {
        Self { budget: STEP / 2 }
    }

    fn deadline(self, started: Instant) -> Instant {
        started + self.budget
    }

    fn learn(&mut self, took: Duration) {
        if took > STEP {
            self.budget = (self.budget / 2).max(Duration::from_millis(1));
        } else if took < STEP / 2 {
            self.budget = (self.budget * 5 / 4).min(STEP);
        }
    }
}

impl Writer<'_> {
    fn now(&self) -> i64 {
        self.shared.clock.now_ms()
    }

    /// Whether the file this writer serves is being erased: then nothing it does matters, and
    /// everything still queued is discarded.
    fn stale(&self) -> bool {
        self.shared.epochs.generation() != self.generation
    }

    fn rebuilding(&self) -> bool {
        !self.shared.search_text_current.load(Ordering::SeqCst)
    }

    fn pending(&self) -> bool {
        let w = &self.work;
        // An erase the file refused (`owed`) is not counted: it waits out a backoff between tries,
        // and a file that goes on refusing would keep anything that waits for the writer to be
        // idle waiting for ever. What it covers stays blocked meanwhile.
        w.erase
            || w.drops
            || w.tombstones.is_some()
            || w.expire.is_some()
            || w.evict.is_some()
            || w.compact_due
            || w.compact.is_some()
            || w.vacuum.is_some()
            || w.merge
            || w.weekly_pages > 0
            || w.integrity_since.is_some()
            || w.checkpoint
            || self.rebuilding()
    }

    /// Deleted text may be in the write-ahead log: have it emptied.
    fn request_truncate(&mut self) {
        self.work.checkpoint = true;
        self.work.truncate_since.get_or_insert_with(Instant::now);
    }

    /// Markers have been written: a compaction is owed, and if one is running it does not cover
    /// them, so another must follow.
    fn owe_compaction(&mut self) {
        if self.work.compact.is_some() {
            self.work.compact_again = true;
        } else {
            self.work.compact_due = true;
        }
    }

    /// Whether a bulk deletion of `rows` of a file of `total` pays for a compaction.
    fn by_marker(rows: i64, total: i64) -> bool {
        rows >= MARKER_MIN && rows.saturating_mul(MARKER_RATIO) >= total
    }

    /// Tell waiters whether background work is left. Called before every applied mark moves.
    fn publish(&self) {
        self.shared.seq.set_busy(!self.stale() && self.pending());
    }

    fn run(&mut self, rx: &Receiver<Envelope>) -> Option<mpsc::Sender<()>> {
        loop {
            // Checked on every turn, not only when the queue goes quiet: a writer that is never
            // idle for an hour must still expire what has aged out.
            if self.last_hourly.elapsed() >= HOURLY {
                self.schedule_hourly();
            }
            // The queue first, then one step of background work, so that neither starves the
            // other: a barrier waits behind at most one step.
            match rx.try_recv() {
                Ok(envelope) => {
                    if let Some(ack) = self.apply(envelope, rx) {
                        return Some(ack);
                    }
                    self.step();
                    continue;
                }
                Err(TryRecvError::Disconnected) => {
                    self.last_drops();
                    return None;
                }
                Err(TryRecvError::Empty) => {}
            }
            if self.step() {
                continue;
            }
            self.publish();
            match rx.recv_timeout(self.wait()) {
                Ok(envelope) => {
                    if let Some(ack) = self.apply(envelope, rx) {
                        return Some(ack);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.last_drops();
                    return None;
                }
            }
        }
    }

    /// How long to wait for the queue when no step can run now.
    fn wait(&self) -> Duration {
        let now = Instant::now();
        let mut wait = HOURLY.saturating_sub(self.last_hourly.elapsed());
        if let Some(until) = self.backoff_until {
            wait = wait.min(until.saturating_duration_since(now));
        }
        if self.work.checkpoint {
            // Until it may be tried again, and at most a little longer than the checkpointer
            // takes to look at the log again.
            let after = self.work.checkpoint_after.unwrap_or(now);
            wait = wait
                .min(after.saturating_duration_since(now))
                .min(Duration::from_millis(100));
        }
        if self.work.integrity_since.is_some() {
            wait = wait.min(IDLE_FOR.saturating_sub(self.last_batch.elapsed()));
        }
        wait.max(Duration::from_millis(1))
    }

    fn apply(&mut self, first: Envelope, rx: &Receiver<Envelope>) -> Option<mpsc::Sender<()>> {
        if matches!(first.op, Op::Observe { .. }) {
            self.batch(first, rx)
        } else {
            self.control(first)
        }
    }

    /// Apply one batch of observations, starting with `first`, in one transaction. A control
    /// operation ends the batch and runs on its own once the batch is committed and published.
    /// Returns the close acknowledgement when that operation was a close.
    fn batch(&mut self, first: Envelope, rx: &Receiver<Envelope>) -> Option<mpsc::Sender<()>> {
        let started = Instant::now();
        let mut done: Vec<(ChanKey, Stamp, Box<Observation>, Outcome)> = Vec::new();
        let mut last_seq = first.seq;
        let mut control = None;
        self.events.clear();
        let began = self.conn.execute_batch("BEGIN IMMEDIATE");
        let mut failed = began.is_err();
        let mut next = Some(first);
        self.unflushed = 0;
        while let Some(envelope) = next.take() {
            self.shared.budget.release(envelope.bytes);
            match envelope.op {
                Op::Observe {
                    chan,
                    stamp,
                    observation,
                } => {
                    last_seq = envelope.seq;
                    let mut outcome = Outcome::Applied;
                    if !failed {
                        match self
                            .observe_op(&chan, stamp, &observation)
                            .and_then(|o| self.flush_deletes().map(|()| o))
                        {
                            Ok(o) => outcome = o,
                            Err(error) => {
                                tracing::warn!(
                                    code = %sqlite_code(&error),
                                    "a message cache write failed; its batch is applied again one by one"
                                );
                                failed = true;
                            }
                        }
                    }
                    done.push((chan, stamp, observation, outcome));
                }
                other => {
                    control = Some(Envelope {
                        seq: envelope.seq,
                        bytes: 0,
                        op: other,
                    });
                    break;
                }
            }
            let flush = self.shared.seq.flush.swap(false, Ordering::SeqCst);
            if failed || flush || started.elapsed() >= BATCH {
                break;
            }
            next = rx.try_recv().ok();
        }
        if !failed {
            if let Err(error) = self.conn.execute_batch("COMMIT") {
                tracing::warn!(code = %sqlite_code(&error), "a message cache batch did not commit");
                failed = true;
            }
        }
        if failed {
            if began.is_ok() {
                let _ = self.conn.execute_batch("ROLLBACK");
            }
            // Nothing the batch did stands; each observation applied again says it again.
            self.events.clear();
            self.unflushed = 0;
            for entry in &mut done {
                let (chan, stamp, observation) = (&entry.0, entry.1, &entry.2);
                let result = self.transaction(|w| w.observe_op(chan, stamp, observation));
                match result {
                    Ok(outcome) => entry.3 = outcome,
                    Err(error) => {
                        // Left out of the file as surely as a full queue's drop: the channel is
                        // in doubt from now on, before anyone can count the failure.
                        self.lost(chan);
                        Stats::add(&self.shared.stats.ops_failed, 1);
                        tracing::warn!(code = %sqlite_code(&error), "a message cache write was rolled back");
                        entry.3 = Outcome::Failed;
                    }
                }
            }
        }
        for (_, _, _, outcome) in &done {
            let counter = match outcome {
                Outcome::Applied => &self.shared.stats.ops_applied,
                Outcome::Stale => &self.shared.stats.ops_stale,
                Outcome::Unrouted => &self.shared.stats.ops_unrouted,
                Outcome::Failed => continue,
            };
            Stats::add(counter, 1);
        }
        // Sent before the applied mark moves, so a barrier that saw this batch applied sees its
        // events sent too.
        self.announce();
        self.shared.stats.batch(micros(started.elapsed()));
        self.work.merge = true;
        self.backfill_armed = true;
        self.last_batch = Instant::now();
        // Published now, before any control operation behind it runs: what this batch wrote is
        // visible, and a barrier waiting for it must not wait for an erase or an eviction.
        self.publish();
        self.shared.seq.mark_applied(last_seq);
        self.check_bytes();
        match control {
            Some(envelope) => self.control(envelope),
            None => None,
        }
    }

    /// Apply one control operation and publish it. A close is acknowledged by the caller.
    fn control(&mut self, envelope: Envelope) -> Option<mpsc::Sender<()>> {
        let Envelope { seq, op, .. } = envelope;
        if let Op::Close { ack } = op {
            self.last_drops();
            return Some(ack);
        }
        // Queued before a file erase: discarded, as the erase protocol says.
        if !self.stale() {
            self.standalone(op);
        }
        self.publish();
        self.shared.seq.mark_applied(seq);
        self.check_bytes();
        None
    }

    /// Before the writer stops, whether it is closed or the cache handle that fed it is dropped (as
    /// at a normal shutdown): a drop the file still owes is written one last time, if the file
    /// takes it, whatever backoff the last failure set. The next start knows only what the file
    /// says. A drop whose write fails even now is lost with the process, as a queue that never
    /// reached the file is.
    fn last_drops(&mut self) {
        if self.work.drops && !self.stale() {
            let result = self.drops_step();
            self.report("drop record", result);
        }
    }

    fn standalone(&mut self, op: Op) {
        match op {
            Op::Erase { chans } => {
                let result = self.transaction(|w| w.detach(&chans));
                self.owe_if_failed(&result, Owed::Channels(chans));
                self.report("erase", result);
            }
            Op::EraseProvider { provider_key } => {
                let result = self.transaction(|w| w.erase_provider(&provider_key));
                self.owe_if_failed(&result, Owed::Provider(provider_key));
                self.report("provider erase", result);
            }
            Op::EraseScope { chan, scope_key } => {
                let result = self.transaction(|w| w.erase_scope(&chan, &scope_key));
                self.owe_if_failed(&result, Owed::Scope { chan, scope_key });
                self.report("scope erase", result);
            }
            Op::RetainOnly { routes } => {
                // Every sweep the file refused before is carried out with this one.
                let refused = self.refused_sweeps();
                let result = self.transaction(|w| w.retain_only(Some(&*routes), &refused));
                match &result {
                    Ok(()) => self
                        .work
                        .owed
                        .retain(|owed| !matches!(owed, Owed::Sweep(_))),
                    Err(_) => self.owe_sweep(routes),
                }
                self.owed_blocks();
                self.report("sweep", result);
            }
            Op::SetAccount {
                provider_key,
                account_id,
                workspace_id,
                credential_fingerprint,
            } => {
                // As rows are: no account is written for a provider the snapshot does not
                // configure. An account row already held for such a provider is kept, with
                // its rows (`#1070 cache-account-mismatch-guard`).
                if !self.routed_provider(&provider_key) {
                    Stats::add(&self.shared.stats.ops_unrouted, 1);
                    return;
                }
                let now = self.now();
                let result = self.transaction(|w| {
                    w.conn
                        .execute(
                            "INSERT INTO account (provider_key, account_id, workspace_id, verified_ms, credential_fingerprint)
                             VALUES (?1, ?2, ?3, ?4, ?5)
                             ON CONFLICT (provider_key) DO UPDATE SET
                                account_id = excluded.account_id,
                                workspace_id = excluded.workspace_id,
                                verified_ms = excluded.verified_ms,
                                credential_fingerprint = COALESCE(excluded.credential_fingerprint, credential_fingerprint)",
                            params![provider_key, account_id, workspace_id, now, credential_fingerprint],
                        )
                        .map(drop)
                });
                self.report("account", result);
            }
            Op::ClearFingerprint { provider_key } => {
                let result = self.transaction(|w| {
                    w.conn
                        .execute(
                            "UPDATE account SET credential_fingerprint = NULL WHERE provider_key = ?1",
                            params![provider_key],
                        )
                        .map(drop)
                });
                self.report("clear fingerprint", result);
            }
            Op::Dropped { chan } => {
                let result = self.transaction(|w| w.record_drop(&chan));
                if result.is_err() {
                    // The time stays in memory; a step of its own writes it once the file takes
                    // writes again.
                    self.work.drops = true;
                }
                self.report("drop record", result);
            }
            Op::Maintain { kind } => self.maintain(kind),
            #[cfg(test)]
            Op::Probe { reply } => {
                let mut all = vec![super::probe(self.conn)];
                all.extend(self.checkpointer.as_ref().map(Checkpointer::probe));
                let _ = reply.send(all);
            }
            #[cfg(test)]
            Op::Pause { paused, resume } => {
                let _ = paused.send(());
                let _ = resume.recv();
            }
            Op::Observe { .. } | Op::Close { .. } => {}
        }
        Stats::add(&self.shared.stats.ops_applied, 1);
    }

    /// An erase whose transaction failed is owed, and what it covers blocked, until a later step
    /// carries it out ([`Writer::owed_step`]).
    fn owe_if_failed(&mut self, result: &rusqlite::Result<()>, owed: Owed) {
        if result.is_err() {
            if !self.work.owed.contains(&owed) {
                self.work.owed.push(owed);
            }
            self.owed_blocks();
        }
    }

    /// A sweep to `routes` the file refused: owed, with every sweep refused before it.
    fn owe_sweep(&mut self, routes: Arc<RouteSnapshot>) {
        let owed = self.work.owed.iter_mut().find_map(|owed| match owed {
            Owed::Sweep(snapshots) => Some(snapshots),
            _ => None,
        });
        match owed {
            Some(snapshots) if snapshots.contains(&routes) => {}
            Some(snapshots) => snapshots.push(routes),
            None => self.work.owed.push(Owed::Sweep(vec![routes])),
        }
    }

    /// The route snapshots of the sweeps the file refused, still owed.
    fn refused_sweeps(&self) -> Vec<Arc<RouteSnapshot>> {
        self.work
            .owed
            .iter()
            .filter_map(|owed| match owed {
                Owed::Sweep(snapshots) => Some(snapshots.iter().cloned()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// Block exactly what the erases still owed cover: every failure is one of them, and nothing
    /// else writes [`Shared::erase_failed`] but a file erase, which clears it.
    fn owed_blocks(&self) {
        let mut refused = Refused::default();
        for owed in &self.work.owed {
            match owed {
                Owed::Channels(chans) => refused
                    .erasing
                    .extend(chans.iter().cloned().map(Erasing::Channel)),
                Owed::Provider(key) => {
                    refused.erasing.insert(Erasing::Provider(key.clone()));
                }
                Owed::Scope { chan, .. } => {
                    refused.erasing.insert(Erasing::Channel(chan.clone()));
                }
                Owed::Sweep(snapshots) => refused.sweeps.extend(snapshots.iter().cloned()),
            }
        }
        *lock(&self.shared.erase_failed) = refused;
    }

    /// Carry out the erases the file refused, in the order they were asked for, as far as the file
    /// takes them. What one that succeeds covers is served again; one that fails, and every one
    /// after it, stays owed, and the step is tried again after the backoff. A refused sweep erases
    /// what it left out and what the latest route snapshot leaves out.
    ///
    /// The erase of a channel or a provider moves its epoch again as it is carried out: what it
    /// detaches includes the tombstones of deletions written since it was asked for, so a read
    /// begun before then must not land after it, in a channel that no longer remembers them. (A
    /// sweep moves the epochs of what it erases anyway, and a scope erase leaves tombstones.)
    fn owed_step(&mut self) -> rusqlite::Result<()> {
        let owed = std::mem::take(&mut self.work.owed);
        let mut left = Vec::new();
        let mut failure = None;
        for erase in owed {
            if failure.is_some() {
                left.push(erase);
                continue;
            }
            let result = match &erase {
                Owed::Channels(chans) => self.transaction(|w| {
                    for chan in chans {
                        w.shared.epochs.bump_channel(chan);
                    }
                    w.detach(chans)
                }),
                Owed::Provider(key) => self.transaction(|w| {
                    w.shared.epochs.bump_provider(key);
                    w.erase_provider(key)
                }),
                Owed::Scope { chan, scope_key } => {
                    self.transaction(|w| w.erase_scope(chan, scope_key))
                }
                Owed::Sweep(snapshots) => {
                    let latest = self
                        .shared
                        .routes
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    self.transaction(|w| w.retain_only(latest.as_deref(), snapshots))
                }
            };
            if let Err(error) = result {
                failure = Some(error);
                left.push(erase);
            }
        }
        self.work.owed = left;
        self.owed_blocks();
        failure.map_or(Ok(()), Err)
    }

    fn routed(&self, chan: &ChanKey) -> bool {
        self.shared
            .routes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|routes| routes.allows(chan))
    }

    fn routed_provider(&self, provider_key: &str) -> bool {
        self.shared
            .routes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|routes| routes.has_provider(provider_key))
    }

    /// Run `work` in its own transaction, outside any batch, and send what it did that the store
    /// must follow once it has committed.
    fn transaction<T>(
        &mut self,
        work: impl FnOnce(&mut Self) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.events.clear();
        self.detached.clear();
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match work(self) {
            Ok(value) => {
                // A shared-cache table lock can refuse the commit's upgrade
                // while a reader holds its statement (`#2846` D1): the
                // transaction stands, so the commit is retried briefly
                // rather than dropping the batch for a lock.
                let mut committed = false;
                for attempt in 0..100 {
                    match self.conn.execute_batch("COMMIT") {
                        Ok(()) => {
                            committed = true;
                            break;
                        }
                        Err(error) if attempt < 99 && super::reader::locked_or_busy(&error) => {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        Err(error) => {
                            let _ = self.conn.execute_batch("ROLLBACK");
                            self.events.clear();
                            self.detached.clear();
                            return Err(error);
                        }
                    }
                }
                if !committed {
                    let _ = self.conn.execute_batch("ROLLBACK");
                    self.events.clear();
                    self.detached.clear();
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error {
                            code: rusqlite::ErrorCode::DatabaseLocked,
                            extended_code: rusqlite::ffi::SQLITE_LOCKED,
                        },
                        None,
                    ));
                }
                self.announce();
                self.forget_feed();
                Ok(value)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                self.events.clear();
                self.detached.clear();
                Err(error)
            }
        }
    }

    /// The channels the transaction that has just committed erased whole. Each forgot, with its
    /// rows, the tombstones of the deletions the live feed delivered for it and the edits it
    /// delivered; and a read begun after the erase, its stamp current, may still bring a copy its
    /// provider dated before them (a bridge's copy it could not bring up to date, which the fill
    /// dates then). Landing in a channel that no longer remembers the change, that copy would bring
    /// back a deleted message, or text edited away, and the feed would vouch for it for as long as
    /// the process runs: the feed vouches for what was seen since its window began
    /// ([`super::MessageCache::fed_since_ms`]) only because every change since then reached the
    /// file, or was recorded as left out.
    ///
    /// So each is recorded as a drop, now, after every observation the erase forgot ([`Writer::lost`]),
    /// and the channel's next row takes it when it is made ([`Writer::intern`]): no row observed by
    /// then, nor any head listed by then, is vouched for until a read begun after the erase has seen
    /// it again. Recorded once the erase has committed, never inside it: in its transaction the drop
    /// would be written to the row about to be renamed, which a file that refuses the erase refuses
    /// too, and the drop would then be owed for ever.
    fn forget_feed(&mut self) {
        for chan in std::mem::take(&mut self.detached) {
            self.lost(&chan);
        }
    }

    /// Send the events of the transaction that has just committed, without waiting: an event
    /// that finds the subscriber's queue full or gone is dropped and counted. With no
    /// subscriber, nothing is sent and nothing counted.
    fn announce(&mut self) {
        if self.events.is_empty() {
            return;
        }
        let sender = lock(&self.shared.events).clone();
        let Some(sender) = sender else {
            self.events.clear();
            return;
        };
        for event in self.events.drain(..) {
            let counter = if sender.try_send(event).is_ok() {
                &self.shared.stats.orphans_sent
            } else {
                &self.shared.stats.orphans_dropped
            };
            Stats::add(counter, 1);
        }
    }

    /// The store's summaries of a message in `chan` are of text it no longer says: all of them
    /// when `live_hash` is `None`, any of other text otherwise.
    fn orphan(&mut self, chan: &ChanKey, message_id: &str, live_hash: Option<u64>) {
        self.events.push(WriterEvent::SummaryOrphan {
            channel_id: ChannelId(chan.channel_id.clone()),
            message_id: MessageId(message_id.to_owned()),
            live_hash,
        });
    }

    /// Write out the index entries deleted since the last flush, so their cost is paid before
    /// the batch or step looks at its clock.
    fn flush_deletes(&mut self) -> rusqlite::Result<()> {
        if self.unflushed > 0 {
            self.hot.fts_flush.execute([])?;
            self.unflushed = 0;
        }
        Ok(())
    }

    /// Set an FTS5 option. Each option flushes the index's pending entries first, with the
    /// option's old value.
    fn fts_option(&mut self, name: &str, value: i64) -> rusqlite::Result<()> {
        self.hot.fts_config.execute(params![name, value])?;
        Ok(())
    }

    fn find_chan(&mut self, chan: &ChanKey) -> rusqlite::Result<Option<i64>> {
        self.hot
            .chan_select
            .query_row(params![chan.provider_key, chan.channel_id], |row| {
                row.get(0)
            })
            .optional()
    }

    /// The channel's interned id, making one if the file holds nothing of it yet. A new one takes
    /// the latest drop of the channel in this process: rows from reads that began before it may
    /// still land.
    fn intern(&mut self, chan: &ChanKey) -> rusqlite::Result<i64> {
        if let Some(id) = self.find_chan(chan)? {
            return Ok(id);
        }
        let dropped = self.dropped_in_memory(chan);
        self.hot
            .chan_insert
            .execute(params![chan.provider_key, chan.channel_id, dropped])?;
        self.find_chan(chan)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    fn dropped_in_memory(&self, chan: &ChanKey) -> Option<i64> {
        lock(&self.shared.drops)
            .get(chan)
            .map(|record| record.at_ms)
    }

    /// The latest drop of an offer for the channel, by the file (an earlier process's, too) or by
    /// memory (one whose [`Op::Dropped`] is not applied yet).
    fn dropped(&mut self, chan: &ChanKey, chan_id: i64) -> rusqlite::Result<Option<i64>> {
        let file: Option<i64> = self
            .hot
            .chan_dropped
            .query_row([chan_id], |row| row.get(0))
            .optional()?
            .flatten();
        Ok(later(file, self.dropped_in_memory(chan)))
    }

    /// [`Op::Dropped`]: write the channel's latest drop into its row, if the file holds one. The
    /// op is marked applied before the time is read, so a drop after this point queues another.
    fn record_drop(&mut self, chan: &ChanKey) -> rusqlite::Result<()> {
        let at_ms = {
            let mut drops = lock(&self.shared.drops);
            let Some(record) = drops.get_mut(chan) else {
                return Ok(());
            };
            record.queued = false;
            record.at_ms
        };
        self.write_drop(chan, at_ms)
    }

    /// Write a drop at `at_ms` into the channel's row, if the file holds one whose record is older.
    fn write_drop(&mut self, chan: &ChanKey, at_ms: i64) -> rusqlite::Result<()> {
        if let Some(chan_id) = self.find_chan(chan)? {
            self.conn.execute(
                "UPDATE channel SET dropped_ms = ?2
                 WHERE chan = ?1 AND (dropped_ms IS NULL OR dropped_ms < ?2)",
                params![chan_id, at_ms],
            )?;
        }
        Ok(())
    }

    /// An observation of `chan` was queued and its write failed (a full disk, an I/O error, a lock
    /// another process held too long, a constraint one row broke): whatever it said, an edit, a
    /// deletion or a creation, the file lacks it, exactly as if a full queue had dropped it. So it
    /// is recorded as a drop: in memory at once, where every read judges by it, and in the file by
    /// a step of its own as soon as the file takes writes again ([`Writer::drops_step`]). So is any
    /// other change the file does not take though it may lack it: an offer for a channel off the
    /// list, one an erase made stale, a pushed edit whose text it keeps out or whose message is
    /// past its cutoff.
    fn lost(&mut self, chan: &ChanKey) {
        let now = self.now();
        lock(&self.shared.drops)
            .entry(chan.clone())
            .and_modify(|record| {
                record.at_ms = record.at_ms.max(now);
                record.reason = "writer_lost";
            })
            .or_insert(DropRecord {
                at_ms: now,
                reason: "writer_lost",
                queued: false,
            });
        self.work.drops = true;
    }

    /// Write every drop the process remembers into the file, where the file's record is older:
    /// one a failed write left ([`Writer::lost`]), or one whose own [`Op::Dropped`] failed. A
    /// failure leaves the work owed, and it is tried again after the backoff, never given up: a
    /// drop the file forgets is one the next start would not know of.
    fn drops_step(&mut self) -> rusqlite::Result<()> {
        let records: Vec<(ChanKey, i64)> = lock(&self.shared.drops)
            .iter()
            .map(|(chan, record)| (chan.clone(), record.at_ms))
            .collect();
        self.transaction(|w| {
            for (chan, at_ms) in &records {
                w.write_drop(chan, *at_ms)?;
            }
            Ok(())
        })?;
        self.work.drops = false;
        Ok(())
    }

    // ---- observations ---------------------------------------------------------------------

    fn observe_op(
        &mut self,
        chan: &ChanKey,
        stamp: Stamp,
        observation: &Observation,
    ) -> rusqlite::Result<Outcome> {
        match self.shared.epochs.currency(chan, stamp) {
            Currency::Current => {}
            // Begun before an erase of its whole channel or its provider (access confirmed lost, a
            // provider erase, a sweep): dropped unwritten, and recorded as left out. Such an erase
            // records what it forgot as a drop once it commits ([`Writer::forget_feed`]), but only
            // for a channel the file held a row of; for one it held nothing of (nothing written
            // yet, or an earlier whole erase took its row) the change dropped here, a deletion or
            // an edit, would leave no trace, and a copy read after the erase, dated before the
            // change, would undo it unchallenged. One begun before an erase of the whole file is
            // moot: the file it was meant for is gone, and the feed vouches for nothing seen
            // before the fresh one was installed.
            Currency::Stale => {
                if stamp.generation == self.shared.epochs.generation() {
                    self.lost(chan);
                }
                return Ok(Outcome::Stale);
            }
            // Begun before an erase of one scope of the channel, whose other scopes keep their
            // rows: a deletion it carries still takes out what is left, and anything else is left
            // out as a full queue's drop is, the channel in doubt from now on. Dropped silently, a
            // pushed edit or deletion of a message the erase kept would leave the old row for the
            // feed to vouch for.
            Currency::ScopeErased if observation.removes_only() => {}
            Currency::ScopeErased => {
                self.lost(chan);
                return Ok(Outcome::Stale);
            }
        }
        if !self.routed(chan) {
            // Nothing is written of a channel the snapshot does not name, or of any channel before
            // a snapshot came (a server whose channel list could not be put together, or one not
            // yet armed): what was offered for it is left out, and so recorded ([`Writer::lost`]).
            // Dropped silently, a change the feed delivered would leave no trace, and a copy read
            // once the channel is listed, dated before the change, would undo it unchallenged. A
            // deletion still takes out what the file holds of it, and nothing more; one that took
            // out every message it names left nothing out.
            if observation.removes_only() {
                if !self.remove_held(chan, observation)? {
                    self.lost(chan);
                }
                return Ok(Outcome::Applied);
            }
            self.lost(chan);
            return Ok(Outcome::Unrouted);
        }
        self.observe(chan, observation)?;
        Ok(Outcome::Applied)
    }

    /// A deletion of a channel off the route snapshot: each message it names that the file holds
    /// is tombstoned, under the rule every deletion follows. Nothing is written for a channel or a
    /// message the file does not hold. Whether every message it names was held: tombstoned, or
    /// kept because a read that began after the deletion saw it. One that was not is a deletion
    /// the file lacks.
    fn remove_held(&mut self, chan: &ChanKey, observation: &Observation) -> rusqlite::Result<bool> {
        let (ids, observed_ms): (Vec<&MessageId>, i64) = match observation {
            Observation::Deleted { ids, observed_ms } => (ids.iter().collect(), *observed_ms),
            Observation::Push {
                push: Push::Delete { id, .. },
                observed_ms,
            } => (vec![id], *observed_ms),
            _ => return Ok(true),
        };
        let Some(chan_id) = self.find_chan(chan)? else {
            return Ok(ids.is_empty());
        };
        let mut every = true;
        for id in ids {
            let held = self
                .hot
                .row_select
                .query_row(params![chan_id, id.as_str()], Row::from_sql)
                .optional()?;
            match held {
                Some(row) if row.observed_ms <= observed_ms => self.tombstone(
                    chan,
                    chan_id,
                    row.row_id,
                    id.as_str(),
                    row.created_ms,
                    observed_ms,
                )?,
                Some(_) => {}
                None => every = false,
            }
        }
        Ok(every)
    }

    fn observe(&mut self, chan: &ChanKey, observation: &Observation) -> rusqlite::Result<()> {
        let chan_id = self.intern(chan)?;
        let cutoff = self.shared.limits.cutoff_ms(&chan.channel_id, self.now());
        let dropped = self.dropped(chan, chan_id)?;
        match observation {
            Observation::Listing(listing) => self.listing(chan, chan_id, cutoff, dropped, listing),
            Observation::Rows {
                rows,
                scope,
                observed_ms,
            } => {
                for row in rows {
                    self.upsert(
                        chan,
                        chan_id,
                        cutoff,
                        dropped,
                        row,
                        *observed_ms,
                        Arrival::Rows,
                        false,
                        scope.as_ref(),
                    )?;
                }
                Ok(())
            }
            Observation::Deleted { ids, observed_ms } => {
                for id in ids {
                    self.delete_id(chan, chan_id, id, None, *observed_ms)?;
                }
                Ok(())
            }
            Observation::Push { push, observed_ms } => match push {
                Push::Upsert {
                    message,
                    update,
                    partial,
                } => {
                    let arrival = if *update {
                        Arrival::PushUpdate
                    } else {
                        Arrival::PushCreate
                    };
                    self.upsert(
                        chan,
                        chan_id,
                        cutoff,
                        dropped,
                        message,
                        *observed_ms,
                        arrival,
                        *partial,
                        None,
                    )
                    .map(drop)
                }
                Push::Delete { id, created_ms } => {
                    self.delete_id(chan, chan_id, id, *created_ms, *observed_ms)
                }
            },
            Observation::Threads {
                threads,
                observed_ms,
            } => {
                // Every record reaches the writer now, and `upsert_thread`
                // decides what each one may do (`#3470`). Filtering the
                // unanswered nameless ones out here also filtered out the
                // observation that clears a name, since a forum thread
                // nobody has answered, renamed to its root's own text, is
                // exactly that shape.
                for thread in threads {
                    self.upsert_thread(chan_id, thread, *observed_ms)?;
                }
                Ok(())
            }
            Observation::Frontier(frontier) => self.store_frontier(chan_id, frontier),
            Observation::Progress { ms } => self.note_progress(chan_id, *ms),
        }
    }

    /// Note when the full-history walk last proved a page, on the frontier record it
    /// already has: a channel with none gets none from a progress note alone. `#2855`.
    fn note_progress(&self, chan_id: i64, ms: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE backfill SET last_progress_ms = MAX(last_progress_ms, ?1) WHERE chan = ?2",
            params![ms, chan_id],
        )?;
        Ok(())
    }

    /// Record where the full-history walk of a channel stands. `#595 cache-full-history`.
    fn store_frontier(&self, chan_id: i64, frontier: &super::Frontier) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO backfill (chan, cursor, below_ms, cycle_started_ms, cycle_pages,
                                   cycle_gaps, complete_ms, complete_started_ms, complete_pages,
                                   updated_ms, last_progress_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?10, ?6, ?7, ?8, ?9, ?11)
             ON CONFLICT (chan) DO UPDATE SET
                cursor = excluded.cursor, below_ms = excluded.below_ms,
                cycle_started_ms = excluded.cycle_started_ms, cycle_pages = excluded.cycle_pages,
                cycle_gaps = excluded.cycle_gaps,
                complete_ms = excluded.complete_ms,
                complete_started_ms = excluded.complete_started_ms,
                complete_pages = excluded.complete_pages, updated_ms = excluded.updated_ms,
                last_progress_ms = MAX(backfill.last_progress_ms, excluded.last_progress_ms)",
            params![
                chan_id,
                frontier.cursor,
                frontier.below_ms,
                frontier.cycle_started_ms,
                frontier.cycle_pages,
                frontier.complete_ms,
                frontier.complete_started_ms,
                frontier.complete_pages,
                frontier.updated_ms,
                frontier.cycle_gaps,
                frontier.last_progress_ms
            ],
        )?;
        Ok(())
    }

    fn listing(
        &mut self,
        chan: &ChanKey,
        chan_id: i64,
        cutoff: i64,
        dropped: Option<i64>,
        listing: &Listing,
    ) -> rusqlite::Result<()> {
        let mut seen: HashSet<&str> = HashSet::with_capacity(listing.rows.len());
        let mut newest: Option<i64> = None;
        // The instants of the rows this listing carried that the file will not hold, because a
        // tombstone that came after the read began held them back.
        let mut held_back: Vec<i64> = Vec::new();
        for row in &listing.rows {
            let Some(created) = rows::created_ms(&row.message) else {
                continue;
            };
            seen.insert(row.message.id.as_str());
            newest = Some(newest.map_or(created, |n| n.max(created)));
            let upserted = self.upsert(
                chan,
                chan_id,
                cutoff,
                dropped,
                row,
                listing.observed_ms,
                Arrival::Listing,
                false,
                Some(&listing.scope),
            )?;
            if upserted == Upserted::HeldByTombstone {
                held_back.push(created);
            }
        }
        // No proof, no claim; and an empty listing proves nothing even with one, because a
        // provider can answer a proven stretch with an empty page that is not its last.
        let (Some(proof), Some(newest)) = (listing.proof, newest) else {
            return Ok(());
        };
        let scope_key = listing.scope.key();
        let stored = self.load_head(chan_id, &scope_key)?;
        // Whether this read began no earlier than the latest read of the scope's newest end the
        // file records. One that began earlier and lands late knows nothing that read did not:
        // what a provider lists only ever grows, so a row it saw above that read's head has been
        // deleted since, and what that read settled may not have been visible to it yet.
        let latest = stored.is_none_or(|stored| listing.observed_ms >= stored.checked_ms);
        let from = match proof.from {
            ListStart::ScopeStart => 0,
            ListStart::At(ms) => ms,
        };
        // Where the stretch the file now holds whole, of what the listing carried, begins: above
        // the newest row it carried that the file will not hold. A tombstone that came after the
        // read began may be the cache's own, an erase of another scope the message belongs to (a
        // Slack reply also sent to the channel, whose thread was erased), and then the message is
        // still listed here upstream: no claim of this read may go on saying the file holds every
        // message there ([`Writer::give_up_instants`]).
        let listed_whole_from = held_back
            .iter()
            .filter(|&&instant| instant >= from)
            .map(|instant| instant.saturating_add(1))
            .fold(from, i64::max);
        let head = match proof.until {
            ListEnd::Newest => {
                let old = stored.map(|stored| stored.head);
                let head = match old {
                    Some(old) if !latest => old,
                    _ => coverage::advance_head(old, newest, listing.observed_ms),
                };
                if latest {
                    // Every latest read of the newest end is written, whether or not the head
                    // moved: its time and where its listing began, because the rows of the
                    // unsettled band are vouched for by that read alone
                    // ([`Writer::vouch_for_band`]), and a read that began after a drop would have
                    // listed a creation the drop left out, so the head is trusted again.
                    let record = HeadRecord {
                        head,
                        checked_ms: listing.observed_ms,
                        checked_from_ms: Some(listed_whole_from),
                    };
                    if stored != Some(record) {
                        self.store_head(chan_id, &scope_key, &record)?;
                    }
                    self.vouch_for_band(chan_id, &head, listing)?;
                }
                Some(head)
            }
            ListEnd::Before(_) => stored.map(|stored| stored.head),
        };
        let until = match proof.until {
            ListEnd::Newest => head
                .map_or(newest, |h| h.head_ms.max(newest))
                .saturating_add(1),
            ListEnd::Before(ms) => ms,
        };
        let settled = coverage::absence_bound(head.as_ref(), newest, listing.observed_ms);
        let end = until.min(settled);
        if from < end {
            self.absent(
                chan,
                chan_id,
                &scope_key,
                from,
                end,
                listing.observed_ms,
                &seen,
            )?;
        }
        let t0 = from.max(cutoff);
        if t0 < end {
            let claim = Interval {
                t0_ms: t0,
                t1_ms: end,
                listed_ms: listing.observed_ms,
                full_ms: proof.full.then_some(listing.observed_ms),
                complete: proof.complete,
                source: proof.source,
            };
            // The claim, less each instant whose row it carried and the file will not hold: what
            // other claims say of such an instant is left as it is.
            let pieces = held_back.iter().fold(vec![claim], |pieces, &instant| {
                coverage::puncture(&pieces, instant)
            });
            let existing = self.load_coverage(chan_id, &scope_key)?;
            let stamped = pieces.into_iter().fold(existing.clone(), |stored, piece| {
                coverage::stamp(&stored, piece, head.map(|h| h.head_ms), &Params::default())
            });
            if stamped != existing {
                self.store_coverage(chan_id, &scope_key, &stamped)?;
            }
        }
        Ok(())
    }

    /// A read of a scope's newest end, the latest yet, vouches for the rows at or above the head's
    /// settled top that it listed: no claim holds them, only the read that listed them. Each such
    /// row's membership of the scope records the read's start as its `vouched_ms`, and the row's
    /// time moves up to it. A row there that it did not list keeps an older vouch, and is not
    /// vouched for ([`super::shadow`]), whatever saw it since: it was deleted since an earlier read
    /// saw it, or it was pushed, posted or read by id before the provider listed it, and a sighting
    /// says only that the row exists, never that nothing beside it is missing. Its absence is not
    /// taken as a deletion while the band is open (a pushed copy may simply not be listed yet); the
    /// listing that settles the band does that. A handful of rows at most: the band is two minutes
    /// wide.
    fn vouch_for_band(
        &mut self,
        chan_id: i64,
        head: &Head,
        listing: &Listing,
    ) -> rusqlite::Result<()> {
        let top = head.settled_top();
        let scope_key = listing.scope.key();
        for row in &listing.rows {
            if rows::created_ms(&row.message).is_some_and(|created| created >= top) {
                let id = row.message.id.as_str();
                self.hot
                    .row_vouch
                    .execute(params![chan_id, id, listing.observed_ms])?;
                self.hot.scope_vouch.execute(params![
                    chan_id,
                    scope_key,
                    id,
                    listing.observed_ms
                ])?;
            }
        }
        Ok(())
    }

    /// Rule 4: rows of this scope in `[from, to)` that the listing did not carry.
    #[allow(clippy::too_many_arguments)]
    fn absent(
        &mut self,
        chan: &ChanKey,
        chan_id: i64,
        scope_key: &str,
        from: i64,
        to: i64,
        observed_ms: i64,
        seen: &HashSet<&str>,
    ) -> rusqlite::Result<()> {
        let mut statement = self.conn.prepare(
            "SELECT m.row_id, m.message_id, m.created_ms, m.observed_ms, m.home_scope, m.thread_id
             FROM message_scope s JOIN message m ON m.row_id = s.row_id
             WHERE s.chan = ?1 AND s.scope_key = ?2 AND s.created_ms >= ?3 AND s.created_ms < ?4",
        )?;
        let candidates = statement
            .query_map(params![chan_id, scope_key, from, to], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for (row_id, message_id, created_ms, row_observed, home_scope, thread_id) in candidates {
            if seen.contains(message_id.as_str())
                || !merge::absent_is_deleted(row_observed, observed_ms, created_ms, to)
            {
                continue;
            }
            if home_key(&home_scope, thread_id.as_deref()) == scope_key {
                self.tombstone(chan, chan_id, row_id, &message_id, created_ms, observed_ms)?;
            } else {
                self.conn.execute(
                    "DELETE FROM message_scope WHERE chan = ?1 AND scope_key = ?2 AND row_id = ?3",
                    params![chan_id, scope_key, row_id],
                )?;
            }
        }
        Ok(())
    }

    /// Rule 4 for a message the file does not hold, created at `created`: when a claim of its home
    /// scope `home_key` holds that instant and was listed by a read that began after `observed_ms`,
    /// that read listed the stretch without it, and the message was gone by then. The time that
    /// read began, if one did. Claims never enter a scope's unsettled band.
    fn listed_without(
        &mut self,
        chan_id: i64,
        home_key: &str,
        created: i64,
        observed_ms: i64,
    ) -> rusqlite::Result<Option<i64>> {
        let claim = self
            .hot
            .claim_select
            .query_row(params![chan_id, home_key, created], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })
            .optional()?;
        Ok(claim
            .filter(|&(t1_ms, listed_ms)| {
                merge::absent_is_deleted(observed_ms, listed_ms, created, t1_ms)
            })
            .map(|(_, listed_ms)| listed_ms))
    }

    /// Delete a row, because the message was deleted upstream, and leave a tombstone of ids and
    /// times only.
    fn tombstone(
        &mut self,
        chan: &ChanKey,
        chan_id: i64,
        row_id: i64,
        message_id: &str,
        created_ms: i64,
        deleted_ms: i64,
    ) -> rusqlite::Result<()> {
        self.hot.row_delete.execute([row_id])?;
        self.unflushed += 1;
        self.hot
            .tomb_upsert
            .execute(params![chan_id, message_id, created_ms, deleted_ms])?;
        Stats::add(&self.shared.stats.tombstoned, 1);
        self.request_truncate();
        self.orphan(chan, message_id, None);
        Ok(())
    }

    /// A deletion by id, from a push or a complete delta.
    fn delete_id(
        &mut self,
        chan: &ChanKey,
        chan_id: i64,
        id: &MessageId,
        created_hint: Option<i64>,
        observed_ms: i64,
    ) -> rusqlite::Result<()> {
        let held = self
            .hot
            .row_select
            .query_row(params![chan_id, id.as_str()], Row::from_sql)
            .optional()?;
        match held {
            // Content set by an observation that started after this deletion was seen stands.
            Some(row) if row.observed_ms > observed_ms => Ok(()),
            Some(row) => self.tombstone(
                chan,
                chan_id,
                row.row_id,
                id.as_str(),
                row.created_ms,
                observed_ms,
            ),
            None => {
                let created = created_hint
                    .or_else(|| id.created_at_ms())
                    .unwrap_or(observed_ms);
                self.hot.tomb_upsert.execute(params![
                    chan_id,
                    id.as_str(),
                    created,
                    observed_ms
                ])?;
                // The cache never held it, but the store may hold a summary of it.
                self.orphan(chan, id.as_str(), None);
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert(
        &mut self,
        chan: &ChanKey,
        chan_id: i64,
        cutoff: i64,
        dropped: Option<i64>,
        incoming: &Incoming,
        observed_ms: i64,
        arrival: Arrival,
        offered_partial: bool,
        listed_in: Option<&Scope>,
    ) -> rusqlite::Result<Upserted> {
        let message = &incoming.message;
        let Some(created) = rows::created_ms(message) else {
            return Ok(Upserted::Written);
        };
        let id = message.id.as_str();
        if created < cutoff {
            Stats::add(&self.shared.stats.rows_too_old, 1);
            // A pushed edit of a message past the channel's cutoff that the file still holds, the
            // hourly expiry not having taken it out yet: the row keeps the text the edit replaced
            // until then, so the file lacks a change the feed delivered.
            if arrival == Arrival::PushUpdate {
                let held = self
                    .hot
                    .row_select
                    .query_row(params![chan_id, id], Row::from_sql)
                    .optional()?;
                if held
                    .is_some_and(|held| held.content_hash != rows::content_hash(&message.content))
                {
                    self.lost(chan);
                }
            }
            return Ok(Upserted::Written);
        }
        if let Some(deleted_ms) = self
            .hot
            .tomb_select
            .query_row(params![chan_id, id], |row| row.get::<_, i64>(0))
            .optional()?
        {
            if !merge::revives(arrival, deleted_ms, observed_ms) {
                Stats::add(&self.shared.stats.rows_held_by_tombstone, 1);
                return Ok(Upserted::HeldByTombstone);
            }
            self.hot.tomb_delete.execute(params![chan_id, id])?;
        }
        let hash = rows::content_hash(&message.content);
        let offered_thread = match &incoming.home {
            Scope::Thread(thread) => Some(thread.clone()),
            _ => rows::thread_id(message),
        };
        let held = self
            .hot
            .row_select
            .query_row(params![chan_id, id], Row::from_sql)
            .optional()?;
        if held.is_none() {
            if let Some(listed_ms) =
                self.listed_without(chan_id, &incoming.home.key(), created, observed_ms)?
            {
                // Rule 4, applied on arrival: a listing of its home scope that began after this
                // copy was seen proved the stretch it was written in without it. Had the file
                // held it then, that listing would have tombstoned it; it does so now.
                self.hot
                    .tomb_upsert
                    .execute(params![chan_id, id, created, listed_ms])?;
                self.orphan(chan, id, None);
                Stats::add(&self.shared.stats.rows_held_by_tombstone, 1);
                return Ok(Upserted::Written);
            }
        }
        let (row_id, created) = match held {
            None => {
                let partial = merge::new_row_partial(arrival, offered_partial);
                let extra = serde_json::to_string(&Extra {
                    timestamp: message.timestamp.clone(),
                    thread: message.thread.clone(),
                    reactions: message.reactions.clone(),
                    mentions: message.mentions.clone(),
                    edited_timestamp: message.edited_timestamp.clone(),
                    op_key: message.op_key.clone(),
                    sent_refs: message.sent_refs.clone(),
                })
                .unwrap_or_else(|_| "{}".to_owned());
                let search_text = self.search_text(&chan.provider_key, message);
                self.hot.row_insert.execute(params![
                    chan_id,
                    id,
                    rows::numeric_id(message),
                    created,
                    incoming.edited_ms,
                    observed_ms,
                    incoming.home.kind(),
                    offered_thread,
                    message.thread.as_ref().is_some_and(|t| t.is_root),
                    message.reply_to.as_ref().map(|r| r.0.clone()),
                    message.author_id.as_str(),
                    message.author,
                    message.author_is_bot,
                    message.content,
                    hash,
                    partial,
                    search_text,
                    extra,
                ])?;
                Stats::add(&self.shared.stats.rows_written, 1);
                let row_id = self.conn.last_insert_rowid();
                self.count_reply_on_root(chan_id, message)?;
                (row_id, created)
            }
            Some(row) => {
                let (row_id, created) = (row.row_id, row.created_ms);
                self.update(
                    chan,
                    row,
                    incoming,
                    &hash,
                    offered_thread,
                    (observed_ms, dropped),
                    arrival,
                    offered_partial,
                )?;
                (row_id, created)
            }
        };
        let mut memberships: Vec<String> = vec![incoming.home.key()];
        if let Some(scope) = listed_in {
            memberships.push(scope.key());
        }
        if message.content == "thread reply" {
            eprintln!(
                "DEBUG upsert reply home={:?} listed_in={listed_in:?} arrival={arrival:?}",
                incoming.home
            );
        }
        memberships.sort();
        memberships.dedup();
        for scope_key in memberships {
            self.hot
                .scope_insert
                .execute(params![chan_id, scope_key, created, row_id])?;
        }
        self.thread_from_row(chan_id, incoming, created, observed_ms)?;
        Ok(Upserted::Written)
    }

    /// Rules 2 and 5 for a message the file holds, and what a read after a drop vouches for. The
    /// pair is when the incoming copy was seen, and when an offer for the channel was last dropped.
    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        chan: &ChanKey,
        held: Row,
        incoming: &Incoming,
        hash: &str,
        offered_thread: Option<String>,
        (observed_ms, dropped): (i64, Option<i64>),
        arrival: Arrival,
        offered_partial: bool,
    ) -> rusqlite::Result<()> {
        let message = &incoming.message;
        let held_copy = Held {
            content: &held.content,
            content_hash: &held.content_hash,
            observed_ms: held.observed_ms,
            edited_ms: held.edited_ms,
            partial: held.content_partial,
        };
        let offered_copy = Offered {
            content: &message.content,
            content_hash: hash,
            observed_ms,
            edited_ms: incoming.edited_ms,
            reports_edits: incoming.reports_edits,
            polled: incoming.polled,
            arrival,
            partial: offered_partial,
        };
        let verdict = merge::content_verdict(&held_copy, &offered_copy);
        // A pushed edit whose text the file does not take: rule 5's snippet of the held text,
        // which may as well be the whole of an edit that cut the end off; a copy of an earlier
        // version by its edit time; or one seen no later than the read that brought the held text
        // (the same millisecond, say). Whichever it was, the feed delivered a change the file may
        // lack, so it is recorded as left out: nothing of the channel seen before now is vouched
        // for, by the feed or by a claim, until a read begun after it has seen it again.
        if arrival == Arrival::PushUpdate && hash != held.content_hash && verdict == Verdict::Keep {
            self.lost(chan);
        }
        // A copy of an earlier version than the one held (rule 2's edit times), however late it
        // was seen: it changes nothing of the message but what only ever accumulates.
        let earlier_version =
            merge::edit_order(&held_copy, &offered_copy) == Some(std::cmp::Ordering::Less);
        // No push lifts the doubt a drop left on a row: it says nothing of whether the dropped
        // change (its deletion, say) came before it, since an event retried, or delivered out of
        // order, may come after the deletion that took the message out. Only a read begun after
        // the drop vouches for the row again.
        let in_doubt = dropped.is_some_and(|dropped| held.observed_ms <= dropped);
        let mut next = held.clone();
        match verdict {
            Verdict::Keep => {
                // A later push of the same text says the message was there, as it is, then: a
                // listing that started before it must not take its absence as a deletion, nor
                // bring back text from before it. A re-listing changes nothing, so that listing
                // an unchanged row again still writes nothing. But a row in doubt is not moved
                // past the drop.
                if arrival.is_push() && hash == held.content_hash && observed_ms > held.observed_ms
                {
                    next.observed_ms = match dropped {
                        Some(dropped) if in_doubt => observed_ms.min(dropped),
                        _ => observed_ms,
                    };
                }
            }
            Verdict::Confirm => {
                next.content_partial = false;
                // A text a push brought, its time the push's, proven whole by a read begun no
                // later than a drop the push came after: the row takes the read's time, so that it
                // stays in doubt. The text was there when that read began, so no read or listing
                // begun since is of a version before it.
                if dropped
                    .is_some_and(|dropped| observed_ms <= dropped && dropped < held.observed_ms)
                {
                    next.observed_ms = observed_ms;
                }
            }
            Verdict::Replace { partial } => {
                next.content.clone_from(&message.content);
                hash.clone_into(&mut next.content_hash);
                next.content_partial = partial;
                next.observed_ms = observed_ms;
                next.edited_ms = later(held.edited_ms, incoming.edited_ms);
            }
        }
        // The same words with a later edit time (edited, and edited back): the time moves on, so
        // that a copy of the words in between is known to be older.
        if hash == held.content_hash {
            next.edited_ms = later(held.edited_ms, incoming.edited_ms);
        }
        // A read that cannot say when its text was edited (a bridge's copy with no edit time) and
        // that replaces the held text, or proves a pushed text whole, leaves the row with no edit
        // time. The one held may be of a version before that text (a push with no edit time keeps
        // the one before it), so a read begun earlier that carries a later one is not therefore of
        // a later version (merge rule 2).
        if !arrival.is_push()
            && incoming.edited_ms.is_none()
            && !incoming.reports_edits
            && matches!(verdict, Verdict::Replace { .. } | Verdict::Confirm)
        {
            next.edited_ms = None;
        }
        // A read that began after the channel's latest drop, and found the text the file holds,
        // vouches for the row again: whatever the dropped offer said of it (an edit, a deletion)
        // came before this read. Only then does a read of unchanged text move the time, so that
        // listing an unchanged row again still writes nothing.
        if !arrival.is_push()
            && hash == held.content_hash
            && dropped.is_some_and(|d| held.observed_ms <= d && d < observed_ms)
        {
            next.observed_ms = next.observed_ms.max(observed_ms);
        }
        // The rest of the message follows the newer observation; an older one, or a copy of an
        // earlier version, changes nothing but what only ever accumulates.
        if (observed_ms >= held.observed_ms && !earlier_version)
            || matches!(verdict, Verdict::Replace { .. })
        {
            let held_extra: Extra = serde_json::from_str(&held.extra).unwrap_or_default();
            next.author.clone_from(&message.author);
            message.author_id.0.clone_into(&mut next.author_id);
            next.author_is_bot = message.author_is_bot;
            if let Some(reply_to) = &message.reply_to {
                next.reply_to = Some(reply_to.0.clone());
            }
            next.is_root = message.thread.as_ref().map_or(held.is_root, |t| t.is_root);
            next.numeric_id = rows::numeric_id(message).or(held.numeric_id);
            let mut thread = self.root_count_floor(
                held.row_id,
                message.thread.clone(),
                held_extra.thread.as_ref(),
            )?;
            // A copy that could not see trace metadata never takes the
            // class away either (`#3470`), as it doesn't take an entry's
            // `sent` references below. The class is sticky everywhere else
            // in the design, and replacing `extra.thread` whole was the one
            // place a transport dropping metadata could bring a renamed
            // trace back whole — for good, where no store had recorded it.
            // Only the same thread's class stands, since a class belongs to
            // a thread rather than to the message that happened to carry
            // it, and a class the copy does carry wins as a newer copy's
            // other facts do.
            if let Some(record) = &mut thread {
                if record.class.is_none() {
                    record.class = held_extra
                        .thread
                        .as_ref()
                        .filter(|held| held.id == record.id)
                        .and_then(|held| held.class.clone());
                }
            }
            next.extra = serde_json::to_string(&Extra {
                timestamp: message.timestamp.clone(),
                thread: thread.or(held_extra.thread),
                // A copy that could not see reactions never erases ones a read brought.
                reactions: message.reactions.clone().or(held_extra.reactions),
                // Nor does a copy that named no mention erase the names a read found: a name is
                // only drawn for a mention the text still holds. `#318 slack-mention-names`.
                mentions: if message.mentions.is_empty() {
                    held_extra.mentions
                } else {
                    message.mentions.clone()
                },
                // Nor does one that cannot see edits take away the mark. `#320 slack-edited-mark`.
                edited_timestamp: crate::model::later_edit(
                    message.edited_timestamp.clone(),
                    held_extra.edited_timestamp,
                ),
                // A message is posted with one key or none, so a copy that cannot see it never
                // takes it away. `#465 replication-c6-op-key-marker`.
                op_key: message.op_key.clone().or(held_extra.op_key),
                // Nor does a copy that cannot see trace metadata take an
                // entry's `sent` references away (`#1886` part C).
                sent_refs: if message.sent_refs.is_empty() {
                    held_extra.sent_refs
                } else {
                    message.sent_refs.clone()
                },
            })
            .unwrap_or(held.extra.clone());
        }
        // Once a thread is known to have replies, it stays known.
        next.thread_id = held.thread_id.clone().or(offered_thread);
        if next.content != held.content || next.author != held.author {
            let rebuilt = rows::reconstruct(
                &chan.channel_id,
                message.id.as_str(),
                &next.author_id,
                &next.author,
                next.author_is_bot,
                next.reply_to.clone(),
                next.content.clone(),
                &next.extra,
            );
            next.search_text = self.search_text(&chan.provider_key, &rebuilt);
        }
        if next == held {
            Stats::add(&self.shared.stats.rows_unchanged, 1);
            return Ok(());
        }
        self.hot.row_update.execute(params![
            next.row_id,
            next.numeric_id,
            next.edited_ms,
            next.observed_ms,
            next.thread_id,
            next.is_root,
            next.reply_to,
            next.author_id,
            next.author,
            next.author_is_bot,
            next.content,
            next.content_hash,
            next.content_partial,
            next.extra,
        ])?;
        if next.search_text != held.search_text {
            // The old text leaves the index here, in place: an edit is a deletion of the words
            // it took away.
            self.hot
                .row_update_search
                .execute(params![next.row_id, next.search_text])?;
            self.unflushed += 1;
        }
        if matches!(verdict, Verdict::Replace { .. }) {
            let live = crate::summarize::content_hash(&next.content);
            self.orphan(chan, message.id.as_str(), Some(live));
        }
        Stats::add(&self.shared.stats.rows_written, 1);
        Ok(())
    }

    fn search_text(&self, provider_key: &str, message: &crate::model::Message) -> String {
        let rendered = self.shared.search_text.rendered(provider_key, message);
        super::search_text::build(&message.author, &rendered)
    }

    /// A reply the file did not hold proves its root has at least that many replies. `#470 replication-c8-root-count`.
    ///
    /// Where the held root's own thread record says fewer — its copy predates the reply: a
    /// reply this server just posted, one the live feed brought, or one a read of the thread
    /// brought before the root was read again — it is raised to the number of replies the
    /// file holds, marked not exact, so a root served from the file is not drawn unanswered
    /// beside its own reply, and a thread list served from the file does not serve a count
    /// the held replies have outgrown as still exact (`#1814
    /// vibe-talk-thread-card-title-and-summary-due`: an exact count of one reply, kept while
    /// a second reply was held, made a three-message thread look like two and it was never
    /// queued for a summary). Only ever up, never a count of the provider's: its own count
    /// comes with the next copy of the root, which replaces this as any newer copy does.
    fn count_reply_on_root(
        &mut self,
        chan_id: i64,
        message: &crate::model::Message,
    ) -> rusqlite::Result<()> {
        let Some(thread) = message.thread.as_ref().filter(|thread| !thread.is_root) else {
            return Ok(());
        };
        let Some(root_id) = thread.root_message_id.as_ref() else {
            return Ok(());
        };
        let Some(root) = self
            .hot
            .row_select
            .query_row(params![chan_id, root_id.0], Row::from_sql)
            .optional()?
        else {
            return Ok(());
        };
        let mut extra: Extra = serde_json::from_str(&root.extra).unwrap_or_default();
        let Some(record) = extra
            .thread
            .as_mut()
            .filter(|record| record.is_root && record.id == thread.id)
        else {
            return Ok(());
        };
        if record.reply_count.unwrap_or(0) > 0 {
            // The held replies may still outgrow the recorded count: count them, as
            // `root_count_floor` counts them for a root that says none.
            let held: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM message AS reply, message AS root \
                 WHERE root.row_id = ?1 AND reply.chan = root.chan AND reply.thread_id = ?2 \
                   AND reply.is_root = 0 AND reply.row_id != root.row_id",
                params![root.row_id, thread.id],
                |row| row.get(0),
            )?;
            let held = u64::try_from(held).unwrap_or(0);
            if held <= record.reply_count.unwrap_or(0) {
                return Ok(());
            }
            record.reply_count = Some(held);
            record.reply_count_exact = false;
            let Ok(extra) = serde_json::to_string(&extra) else {
                return Ok(());
            };
            self.conn.execute(
                "UPDATE message SET extra = ?1, thread_id = ?2 WHERE row_id = ?3",
                params![extra, thread.id, root.row_id],
            )?;
            // The thread table keeps its own copy of the count, served by a thread list put
            // together from the file: raise it the same way, or the list would go on
            // serving the outgrown count as exact beside the raised root.
            self.conn.execute(
                "UPDATE thread SET reply_count = ?1, reply_count_exact = 0 \
                 WHERE chan = ?2 AND thread_id = ?3 \
                   AND (reply_count IS NULL OR reply_count < ?1)",
                params![i64::try_from(held).unwrap_or(i64::MAX), chan_id, thread.id],
            )?;
            return Ok(());
        }
        record.reply_count = Some(1);
        record.reply_count_exact = false;
        let Ok(extra) = serde_json::to_string(&extra) else {
            return Ok(());
        };
        self.conn.execute(
            "UPDATE message SET extra = ?1, thread_id = ?2 WHERE row_id = ?3",
            params![extra, thread.id, root.row_id],
        )?;
        Ok(())
    }

    /// The thread record a newer copy of a root brings, kept at no fewer replies than the file
    /// holds for it when it says none and the held record said some. `#470
    /// replication-c8-root-count`.
    ///
    /// A read that began before a reply was posted (the server's own, say) can land after the
    /// reply's row, observed later than the root's held copy, with the root's count of none: it
    /// would draw the root unanswered beside its own reply again. While the file holds a reply,
    /// the root has at least that many, marked not exact; once the reply is gone (a listing of the
    /// thread, a deletion) the provider's own count stands again.
    fn root_count_floor(
        &mut self,
        root_row: i64,
        offered: Option<crate::threads::MessageThread>,
        held: Option<&crate::threads::MessageThread>,
    ) -> rusqlite::Result<Option<crate::threads::MessageThread>> {
        let Some(mut record) = offered else {
            return Ok(None);
        };
        let offered_none = record.is_root && record.reply_count.unwrap_or(0) == 0;
        let held_some = held.is_some_and(|held| held.is_root && held.reply_count.unwrap_or(0) > 0);
        if !(offered_none && held_some) {
            return Ok(Some(record));
        }
        let replies: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM message AS reply, message AS root
             WHERE root.row_id = ?1 AND reply.chan = root.chan AND reply.thread_id = ?2
               AND reply.is_root = 0 AND reply.row_id != root.row_id",
            params![root_row, record.id],
            |row| row.get(0),
        )?;
        if replies > 0 {
            record.reply_count = Some(u64::try_from(replies).unwrap_or(0));
            record.reply_count_exact = false;
        }
        Ok(Some(record))
    }

    /// Thread records from a message: a root that has replies, or a reply.
    fn thread_from_row(
        &mut self,
        chan_id: i64,
        incoming: &Incoming,
        created: i64,
        observed_ms: i64,
    ) -> rusqlite::Result<()> {
        let message = &incoming.message;
        let record = match (&message.thread, &incoming.home) {
            (Some(thread), _) if thread.is_root => {
                if thread.reply_count.unwrap_or(0) == 0 {
                    return Ok(());
                }
                ThreadRecord {
                    thread_id: thread.id.clone(),
                    root_id: Some(message.id.clone()),
                    reply_count: thread.reply_count,
                    reply_count_exact: thread.reply_count_exact,
                    last_activity_ms: created,
                    held_name: None,
                    held_name_observed: false,
                }
            }
            (Some(thread), _) => ThreadRecord {
                thread_id: thread.id.clone(),
                root_id: thread.root_message_id.clone(),
                reply_count: None,
                reply_count_exact: false,
                last_activity_ms: created,
                held_name: None,
                held_name_observed: false,
            },
            (None, Scope::Thread(thread_id)) => ThreadRecord {
                thread_id: thread_id.clone(),
                root_id: None,
                reply_count: None,
                reply_count_exact: false,
                last_activity_ms: created,
                held_name: None,
                held_name_observed: false,
            },
            (None, _) => return Ok(()),
        };
        self.upsert_thread(chan_id, &record, observed_ms)
    }

    /// One thread record, and then what its observation proved about the
    /// held name, where it proved anything (`#3470`).
    ///
    /// A record counted at no replies and carrying no name isn't a thread
    /// yet, so silence about the name doesn't create one. A clearing
    /// observation is different (`#3470`): it proved nobody holds a name
    /// apart from the root at one instant, and throwing that away where no
    /// record stood left no freshness clock for an older page to lose to,
    /// so a read that began before a rename created the weekly name
    /// afterwards. The record it leaves carries the clock and the join and
    /// nothing more, and the counting readers skip a record in that state
    /// ([`super::reader::THREAD_COUNTED`]), which is what keeps a channel
    /// of ordinary top-level messages from inflating `thread_totals`.
    /// Where a record does stand, that same summary still updates it as
    /// any other would, because it's often the read that first names the
    /// root of a thread an earlier rootless summary kept a weekly name
    /// for. An unanswered thread with a name keeps its record either way,
    /// since a Discord forum thread exists before anybody answers it and
    /// the name is the only evidence of what it is.
    ///
    /// The name goes in afterwards and apart, for the reasons
    /// `thread_name_update` states. Only an observation that answered the
    /// question runs it, which is what keeps every other writer honest
    /// without any of them having to know about names: a reply-derived
    /// record, a root row and a bare thread record all arrive unobserved,
    /// the reply count raised on a root touches only the count, and a scope
    /// erase deletes the record outright.
    fn upsert_thread(
        &mut self,
        chan_id: i64,
        record: &ThreadRecord,
        observed_ms: i64,
    ) -> rusqlite::Result<()> {
        let unanswered_nameless = record.reply_count == Some(0) && record.held_name.is_none();
        let standing = !unanswered_nameless
            || record.held_name_observed
            || self
                .hot
                .thread_exists
                .exists(params![chan_id, record.thread_id])?;
        if standing {
            self.hot.thread_upsert.execute(params![
                chan_id,
                record.thread_id,
                record.root_id.as_ref().map(|r| r.0.clone()),
                record
                    .reply_count
                    .map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
                record.reply_count_exact,
                record.last_activity_ms,
                observed_ms,
                record.held_name,
            ])?;
        }
        if record.held_name_observed {
            self.hot.thread_name_update.execute(params![
                chan_id,
                record.thread_id,
                record.held_name,
                observed_ms,
            ])?;
        }
        Ok(())
    }

    /// A scope's head, and what the file records of the latest read of its newest end.
    fn load_head(&self, chan_id: i64, scope_key: &str) -> rusqlite::Result<Option<HeadRecord>> {
        super::reader::head_by_id(self.conn, chan_id, scope_key)
    }

    fn store_head(
        &self,
        chan_id: i64,
        scope_key: &str,
        record: &HeadRecord,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO scope_head (chan, scope_key, head_ms, unsettled_from_ms, head_listed_ms,
                    checked_ms, checked_from_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (chan, scope_key) DO UPDATE SET head_ms = excluded.head_ms,
                unsettled_from_ms = excluded.unsettled_from_ms,
                head_listed_ms = excluded.head_listed_ms,
                checked_ms = excluded.checked_ms,
                checked_from_ms = excluded.checked_from_ms",
            params![
                chan_id,
                scope_key,
                record.head.head_ms,
                record.head.unsettled_from_ms,
                record.head.head_listed_ms,
                record.checked_ms,
                record.checked_from_ms
            ],
        )?;
        Ok(())
    }

    fn load_coverage(&self, chan_id: i64, scope_key: &str) -> rusqlite::Result<Vec<Interval>> {
        super::reader::coverage_by_id(self.conn, chan_id, scope_key)
    }

    fn store_coverage(
        &self,
        chan_id: i64,
        scope_key: &str,
        intervals: &[Interval],
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM coverage WHERE chan = ?1 AND scope_key = ?2",
            params![chan_id, scope_key],
        )?;
        let mut insert = self.conn.prepare(
            "INSERT INTO coverage (chan, scope_key, t0_ms, t1_ms, listed_ms, full_ms, complete, source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for interval in intervals {
            insert.execute(params![
                chan_id,
                scope_key,
                interval.t0_ms,
                interval.t1_ms,
                interval.listed_ms,
                interval.full_ms,
                interval.complete,
                interval.source.as_str()
            ])?;
        }
        Ok(())
    }

    // ---- erase ----------------------------------------------------------------------------

    /// Erase channels, logically and at once: a channel that holds messages has its row renamed
    /// out of every reader's reach ([`ERASED_PROVIDER`]), and its rows are deleted by later
    /// steps; one that holds none is deleted outright, its tombstones, coverage and heads with
    /// it. A channel the file never held costs nothing. Each one the file named is announced as
    /// erased, so the store can forget its summaries, and is recorded as a drop once the erase has
    /// committed, since it forgot what the live feed delivered for it ([`Writer::forget_feed`]).
    fn detach(&mut self, chans: &[ChanKey]) -> rusqlite::Result<()> {
        for chan in chans {
            let Some(id) = self.find_chan(chan)? else {
                continue;
            };
            self.events.push(WriterEvent::ChannelErased {
                channel_id: ChannelId(chan.channel_id.clone()),
            });
            self.detached.push(chan.clone());
            let holds: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM message WHERE chan = ?1)",
                [id],
                |row| row.get(0),
            )?;
            if holds {
                self.conn.execute(
                    "UPDATE channel SET provider_key = ?2, channel_id = 'erased:' || chan
                     WHERE chan = ?1",
                    params![id, ERASED_PROVIDER],
                )?;
                self.work.erase = true;
                self.request_truncate();
            } else {
                self.conn
                    .execute("DELETE FROM channel WHERE chan = ?1", [id])?;
            }
            Stats::add(&self.shared.stats.erased_channels, 1);
        }
        Ok(())
    }

    /// Erase one scope of a channel: every message whose home it is goes as a deletion upstream
    /// would (a tombstone stays, and the store is told), and its memberships, coverage, head and
    /// thread record are dropped.
    ///
    /// A message whose home it is may belong to another scope too (a Slack reply also sent to the
    /// channel is in `main`; a thread's root is in its thread), and there it may still be listed
    /// upstream: the erase is the cache's doing, not a deletion. So every other scope it belongs
    /// to gives up what it claimed of the instant the message was created
    /// ([`Writer::give_up_instants`]): none may go on saying it holds every message there with one
    /// of them removed.
    fn erase_scope(&mut self, chan: &ChanKey, scope_key: &str) -> rusqlite::Result<()> {
        let Some(chan_id) = self.find_chan(chan)? else {
            return Ok(());
        };
        let Some(scope) = Scope::parse(scope_key) else {
            return Ok(());
        };
        let homes = {
            let (sql, home): (&str, &str) = match &scope {
                Scope::Thread(id) => (
                    "SELECT row_id, message_id, created_ms FROM message
                     WHERE chan = ?1 AND home_scope = 'thread' AND thread_id = ?2",
                    id.as_str(),
                ),
                Scope::Main | Scope::Flat => (
                    "SELECT row_id, message_id, created_ms FROM message
                     WHERE chan = ?1 AND home_scope = ?2",
                    scope.kind(),
                ),
            };
            let mut statement = self.conn.prepare(sql)?;
            let rows = statement
                .query_map(params![chan_id, home], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        // Read before the rows go, and their memberships with them.
        let elsewhere: Vec<(String, i64)> = {
            let mut statement = self.conn.prepare(
                "SELECT scope_key, created_ms FROM message_scope
                 WHERE chan = ?1 AND row_id = ?2 AND scope_key <> ?3",
            )?;
            let mut found = Vec::new();
            for (row_id, _, _) in &homes {
                let memberships = statement
                    .query_map(params![chan_id, row_id, scope_key], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                found.extend(memberships);
            }
            found
        };
        let now = self.now();
        for (row_id, message_id, created_ms) in homes {
            self.tombstone(chan, chan_id, row_id, &message_id, created_ms, now)?;
        }
        self.flush_deletes()?;
        // Each other scope gives up every such instant at once: its coverage is rewritten once,
        // however many of the erased messages it held.
        let mut by_scope: HashMap<String, Vec<i64>> = HashMap::new();
        for (other, created_ms) in elsewhere {
            by_scope.entry(other).or_default().push(created_ms);
        }
        for (other, instants) in by_scope {
            self.give_up_instants(chan_id, &other, &instants)?;
        }
        for table in ["message_scope", "coverage", "scope_head"] {
            self.conn.execute(
                &format!("DELETE FROM {table} WHERE chan = ?1 AND scope_key = ?2"),
                params![chan_id, scope_key],
            )?;
        }
        if let Scope::Thread(id) = &scope {
            self.conn.execute(
                "DELETE FROM thread WHERE chan = ?1 AND thread_id = ?2",
                params![chan_id, id],
            )?;
        }
        Ok(())
    }

    /// The cache removed messages of `scope_key` created at `instants` that the scope may still
    /// hold upstream. Below the head's settled top, the scope's claims over those instants go
    /// ([`coverage::puncture`]), as [`Writer::raise_floor`] trims them under rows evicted or
    /// expired; at or above it, where only the latest read of the newest end vouches for anything,
    /// that read no longer vouches for any stretch reaching down to one of them: where its listing
    /// began moves up past the newest. Either way the scope stops saying it holds every message
    /// there, until a read lists that stretch again; and a read that lists it and finds such a
    /// message held back by the erase's tombstone gives the instant up again ([`Writer::listing`]).
    fn give_up_instants(
        &self,
        chan_id: i64,
        scope_key: &str,
        instants: &[i64],
    ) -> rusqlite::Result<()> {
        let Some(newest) = instants.iter().copied().max() else {
            return Ok(());
        };
        let existing = self.load_coverage(chan_id, scope_key)?;
        let punctured = instants
            .iter()
            .fold(existing.clone(), |intervals, &instant| {
                coverage::puncture(&intervals, instant)
            });
        if punctured != existing {
            self.store_coverage(chan_id, scope_key, &punctured)?;
        }
        self.conn.execute(
            "UPDATE scope_head SET checked_from_ms = ?3
             WHERE chan = ?1 AND scope_key = ?2 AND checked_from_ms <= ?3",
            params![chan_id, scope_key, newest.saturating_add(1)],
        )?;
        Ok(())
    }

    fn erase_provider(&mut self, provider_key: &str) -> rusqlite::Result<()> {
        let doomed: Vec<ChanKey> = self
            .channels()?
            .into_iter()
            .map(|(_, chan)| chan)
            .filter(|chan| chan.provider_key == provider_key)
            .collect();
        self.detach(&doomed)?;
        self.conn.execute(
            "DELETE FROM account WHERE provider_key = ?1",
            [provider_key],
        )?;
        Ok(())
    }

    /// Sweep the file to `routes`, when given, and carry out the sweeps to `refused` the file
    /// refused before: erase every channel any of them leaves out — except the channels of a
    /// provider a snapshot does not name at all while the file holds an account record for it
    /// (`#1070 cache-account-mismatch-guard`). Those rows, and the account record that spares
    /// them, are kept: a snapshot missing a whole provider key is as often a renamed key or a
    /// foreign configuration pointed at this file as a provider truly retired, and the sweep
    /// cannot tell those apart. Only [`Writer::erase_provider`] and a file erase take a
    /// provider's account row; a channel removed under a provider the snapshot names is
    /// erased exactly as before.
    fn retain_only(
        &mut self,
        routes: Option<&RouteSnapshot>,
        refused: &[Arc<RouteSnapshot>],
    ) -> rusqlite::Result<()> {
        let accounts: Vec<String> = {
            let mut statement = self.conn.prepare("SELECT provider_key FROM account")?;
            let keys = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            keys
        };
        // Whether one snapshot spares a channel the guard covers: the snapshot names neither
        // the channel nor its provider, and the file holds that provider's account.
        let spared = |snapshot: &RouteSnapshot, chan: &ChanKey| {
            !snapshot.has_provider(&chan.provider_key)
                && accounts.iter().any(|key| key == &chan.provider_key)
        };
        let doomed: Vec<ChanKey> = self
            .channels()?
            .into_iter()
            .map(|(_, chan)| chan)
            .filter(|chan| {
                routes.is_some_and(|routes| !routes.allows(chan) && !spared(routes, chan))
                    || refused
                        .iter()
                        .any(|routes| !routes.allows(chan) && !spared(routes, chan))
            })
            .collect();
        // Including channels this process never stamped: a fill that started before the sweep,
        // for a channel added back afterwards, is from before the erase.
        for chan in &doomed {
            self.shared.epochs.bump_channel(chan);
        }
        self.detach(&doomed)?;
        Ok(())
    }

    /// Every channel the file names, erased ones aside.
    fn channels(&self) -> rusqlite::Result<Vec<(i64, ChanKey)>> {
        let mut statement = self.conn.prepare(
            "SELECT chan, provider_key, channel_id FROM channel WHERE provider_key <> ?1",
        )?;
        let rows = statement
            .query_map([ERASED_PROVIDER], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    ChanKey::new(row.get::<_, String>(1)?, row.get::<_, String>(2)?),
                ))
            })?
            .collect();
        rows
    }

    // ---- background steps -----------------------------------------------------------------

    /// The next background step that may run now, most urgent first: the owner's erases, then
    /// what the age limit and the size limit demand, then housekeeping.
    fn next_task(&self) -> Option<Task> {
        let w = &self.work;
        let now = Instant::now();
        let log = file::family(self.path)[1].clone();
        let merging_due = (w.merge || w.weekly_pages > 0)
            && w.compact.is_none()
            && self.since_merge >= MERGE_EVERY;
        let log_bytes = std::fs::metadata(&log).map_or(0, |m| m.len());
        let caught_up = self.checkpointer.is_none()
            || log_bytes <= super::checkpoint::PASSIVE_BYTES
            || self.shared.log_backlog.load(Ordering::SeqCst) <= SMALL_BACKLOG;
        let log_due = self.backfill_armed
            && ((log_bytes > WAL_HIGH_BYTES && caught_up) || log_bytes > WAL_CEILING_BYTES);
        // Deleted text in the log: truncated soon, but preferably once the checkpointer has
        // copied nearly everything, so that truncating has next to nothing to copy and sync.
        let truncate_due = w.checkpoint
            && w.checkpoint_after.is_none_or(|after| now >= after)
            && (caught_up
                || w.truncate_since
                    .is_some_and(|since| now >= since + TRUNCATE_PATIENCE));
        if w.drops {
            Some(Task::Drops)
        } else if !w.owed.is_empty() {
            Some(Task::Owed)
        } else if log_due || truncate_due {
            Some(Task::Checkpoint)
        } else if merging_due {
            Some(Task::Merge)
        } else if w.erase {
            Some(Task::Erase)
        } else if w.tombstones.is_some() {
            Some(Task::Tombstones)
        } else if w.expire.is_some() {
            Some(Task::Expire)
        } else if w.evict.is_some() {
            Some(Task::Evict)
        } else if self.rebuilding() {
            Some(Task::Rebuild)
        } else if w.compact_due || w.compact.is_some() {
            Some(Task::Compact)
        } else if w.vacuum.is_some() {
            Some(Task::Vacuum)
        } else if w.merge || w.weekly_pages > 0 {
            Some(Task::Merge)
        } else if w
            .integrity_since
            .is_some_and(|since| self.last_batch.elapsed() >= IDLE_FOR || since.elapsed() >= HOURLY)
        {
            Some(Task::Integrity)
        } else {
            None
        }
    }

    /// Run one background step, if one may run now. Returns whether one ran.
    fn step(&mut self) -> bool {
        if self.stale() {
            self.work = Work::default();
            return false;
        }
        if self
            .backoff_until
            .is_some_and(|until| Instant::now() < until)
        {
            return false;
        }
        self.backoff_until = None;
        let Some(task) = self.next_task() else {
            return false;
        };
        let started = Instant::now();
        let deadline = started + STEP;
        self.unflushed = 0;
        let result = match task {
            Task::Drops => self.drops_step(),
            Task::Owed => self.owed_step(),
            Task::Erase => self.erase_step(deadline),
            Task::Tombstones => self.tombstone_step(),
            Task::Expire => self.expire_step(deadline),
            Task::Evict => self.evict_step(),
            Task::Rebuild => self.rebuild_step(),
            Task::Compact => self.compact_step(),
            Task::Vacuum => self.vacuum_step(),
            Task::Checkpoint => {
                self.checkpoint();
                Ok(())
            }
            Task::Merge => self.merge_step(),
            Task::Integrity => {
                self.integrity();
                Ok(())
            }
        };
        if result.is_ok() {
            self.failures = 0;
        }
        if let Err(error) = result {
            self.report(task.name(), Err(error));
            let rest = BACKOFF * (1_u32 << self.failures.min(BACKOFF_DOUBLINGS));
            self.backoff_until = Some(Instant::now() + rest);
            self.failures = self.failures.saturating_add(1);
            self.abandon(task);
        }
        let took = started.elapsed();
        Stats::add(&self.shared.stats.steps, 1);
        Stats::max(&self.shared.stats.step_max_us, micros(took));
        match task {
            Task::Erase | Task::Expire | Task::Evict => self.pace_markers.learn(took),
            Task::Rebuild => self.pace_rebuild.learn(took),
            _ => {}
        }
        if task == Task::Merge {
            self.since_merge = 0;
        } else {
            self.since_merge = self.since_merge.saturating_add(1);
        }
        if !matches!(task, Task::Checkpoint | Task::Integrity) {
            self.backfill_armed = true;
        }
        self.check_bytes();
        self.publish();
        true
    }

    /// Give up a step that failed. What the owner asked to forget is never given up: an erase, an
    /// erase the file refused, a compaction owed by markers, and a rebuild are retried after the
    /// backoff, the compaction from its start; and nor is a drop the file must remember.
    fn abandon(&mut self, task: Task) {
        match task {
            Task::Drops | Task::Owed | Task::Erase | Task::Rebuild => {}
            Task::Tombstones => self.work.tombstones = None,
            Task::Expire => self.work.expire = None,
            Task::Evict => self.work.evict = None,
            Task::Compact => {
                self.work.compact = None;
                self.work.compact_due = true;
                let restored = self.transaction(|w| w.fts_option("usermerge", USERMERGE));
                self.report("compaction", restored);
            }
            Task::Vacuum => self.work.vacuum = None,
            Task::Checkpoint => self.work.checkpoint = false,
            Task::Merge => {
                self.work.merge = false;
                self.work.weekly_pages = 0;
            }
            Task::Integrity => self.work.integrity_since = None,
        }
    }

    /// Delete rows of erased channels until the step's time is up; once none are left, the
    /// channel rows themselves, whose cascades take tombstones, coverage, heads and thread
    /// records. A large erase deletes by marker and leaves a compaction owed; a small one takes
    /// each row out of the index in place.
    fn erase_step(&mut self, deadline: Instant) -> rusqlite::Result<()> {
        let markers = match self.work.erase_markers {
            Some(markers) => markers,
            None => {
                let rows: i64 = self.conn.query_row(
                    "SELECT COUNT(*) FROM message
                     WHERE chan IN (SELECT chan FROM channel WHERE provider_key = ?1)",
                    [ERASED_PROVIDER],
                    |row| row.get(0),
                )?;
                let total: i64 =
                    self.conn
                        .query_row("SELECT COUNT(*) FROM message", [], |row| row.get(0))?;
                let markers = Self::by_marker(rows, total);
                self.work.erase_markers = Some(markers);
                markers
            }
        };
        let pick = if markers { CHUNK_LIMIT } else { PICK };
        let finished = self.transaction(|w| {
            let picked: Vec<i64> = {
                let mut select = w.conn.prepare(
                    "SELECT row_id FROM message
                     WHERE chan IN (SELECT chan FROM channel WHERE provider_key = ?1) LIMIT ?2",
                )?;
                let picked = select
                    .query_map(params![ERASED_PROVIDER, pick], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                picked
            };
            if picked.is_empty() {
                w.conn.execute(
                    "DELETE FROM channel WHERE provider_key = ?1",
                    [ERASED_PROVIDER],
                )?;
                return Ok(true);
            }
            let deleted = w.delete_rows(&picked, markers, deadline)?;
            Stats::add(&w.shared.stats.erased_rows, deleted);
            Ok(false)
        })?;
        if finished {
            self.work.erase = false;
            self.work.erase_markers = None;
        }
        self.request_truncate();
        Ok(())
    }

    /// Delete `rows` inside the current transaction until `deadline`, at least one. By marker:
    /// FTS5 `secure-delete` off, the deletions, back on (which writes the markers out, cheaply),
    /// and the compaction owed recorded in the same transaction, so that a crash before it runs
    /// still leaves it owed. In place: each row's entries leave the index pages before the next
    /// row, so the clock sees what they cost. Returns how many went.
    fn delete_rows(
        &mut self,
        rows: &[i64],
        markers: bool,
        deadline: Instant,
    ) -> rusqlite::Result<u64> {
        if markers {
            self.fts_option("secure-delete", 0)?;
        }
        // By marker, the clock stops early: writing the markers out at the end takes the rest of
        // the step, by an amount the pace has learnt.
        let deadline = if markers {
            let started = deadline.checked_sub(STEP).unwrap_or_else(Instant::now);
            self.pace_markers.deadline(started)
        } else {
            deadline
        };
        let mut deleted = 0;
        for row_id in rows {
            self.hot.row_delete.execute([row_id])?;
            if !markers {
                self.hot.fts_flush.execute([])?;
            }
            deleted += 1;
            if Instant::now() >= deadline {
                break;
            }
        }
        if markers {
            self.fts_option("secure-delete", 1)?;
            self.conn.execute(
                "INSERT INTO meta (key, value) VALUES ('compaction_due', '1')
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [],
            )?;
            self.owe_compaction();
        }
        Ok(deleted)
    }

    fn tombstone_step(&mut self) -> rusqlite::Result<()> {
        let Some(before) = self.work.tombstones else {
            return Ok(());
        };
        let deleted = self.transaction(|w| {
            w.conn.execute(
                "DELETE FROM tombstone WHERE (chan, message_id) IN
                    (SELECT chan, message_id FROM tombstone WHERE deleted_ms < ?1 LIMIT ?2)",
                params![before, CHUNK_LIMIT],
            )
        })?;
        if i64::try_from(deleted).unwrap_or(i64::MAX) < CHUNK_LIMIT {
            self.work.tombstones = None;
        }
        Ok(())
    }

    /// Plan the age and revalidation pass at `now`.
    fn expire_plan(&self, now: i64) -> rusqlite::Result<Expire> {
        let cutoffs: HashMap<i64, i64> = self
            .channels()?
            .into_iter()
            .map(|(id, chan)| (id, self.shared.limits.cutoff_ms(&chan.channel_id, now)))
            .collect();
        let max_cutoff = cutoffs.values().copied().max().unwrap_or(i64::MIN);
        // The revalidation phase stops at the newest row present when the pass began.
        let until: i64 =
            self.conn
                .query_row("SELECT COALESCE(MAX(row_id), 0) FROM message", [], |row| {
                    row.get(0)
                })?;
        let total: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM message", [], |row| row.get(0))?;
        Ok(Expire {
            cutoffs,
            max_cutoff,
            week_ago: now.saturating_sub(REVALIDATE_WITHIN_MS),
            until,
            total,
            deleted: 0,
            phase: Phase::Floors,
        })
    }

    fn expire_step(&mut self, deadline: Instant) -> rusqlite::Result<()> {
        let Some(mut plan) = self.work.expire.take() else {
            return Ok(());
        };
        let done = self.transaction(|w| w.expire_in(&mut plan, deadline))?;
        if !done {
            self.work.expire = Some(plan);
        }
        self.request_truncate();
        Ok(())
    }

    /// One step of the pass. Returns whether the pass is over.
    fn expire_in(&mut self, plan: &mut Expire, deadline: Instant) -> rusqlite::Result<bool> {
        match plan.phase {
            Phase::Age { after } => {
                let picked: Vec<(i64, i64, i64)> = {
                    let mut select = self.conn.prepare(
                        "SELECT row_id, chan, created_ms FROM message
                         WHERE created_ms < ?1
                           AND (created_ms > ?2 OR (created_ms = ?2 AND row_id > ?3))
                         ORDER BY created_ms, row_id LIMIT ?4",
                    )?;
                    let picked = select
                        .query_map(params![plan.max_cutoff, after.0, after.1, PICK], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    picked
                };
                if picked.is_empty() {
                    plan.phase = Phase::Revalidate { after: 0 };
                    return Ok(false);
                }
                let last = picked
                    .last()
                    .map_or(after, |&(row_id, _, created)| (created, row_id));
                // An erased channel has no cutoff here: its rows go by the erase.
                let mut floors: HashMap<i64, i64> = HashMap::new();
                let due: Vec<(i64, (i64, i64))> = picked
                    .into_iter()
                    .filter(|&(_, chan, created)| {
                        let cutoff = plan.cutoffs.get(&chan).copied().unwrap_or(i64::MIN);
                        let due = created < cutoff;
                        if due {
                            floors.insert(chan, cutoff);
                        }
                        due
                    })
                    .map(|(row_id, _, created)| (row_id, (created, row_id)))
                    .collect();
                // The Floors step trimmed every claim to its cutoff already. Trimmed again here,
                // in the transaction that deletes the rows, so that not even a claim stamped since
                // under a clock that stepped back outlives them.
                for (chan, cutoff) in floors {
                    self.raise_floor(chan, cutoff)?;
                }
                let cursor = if due.is_empty() {
                    last
                } else {
                    let ids: Vec<i64> = due.iter().map(|&(row_id, _)| row_id).collect();
                    let markers = Self::by_marker(plan.deleted + count_i64(ids.len()), plan.total);
                    let deleted = self.delete_rows(&ids, markers, deadline)?;
                    plan.deleted += i64::try_from(deleted).unwrap_or(i64::MAX);
                    Stats::add(&self.shared.stats.expired_rows, deleted);
                    match usize::try_from(deleted).ok().filter(|&n| n < due.len()) {
                        Some(n) => due[n.saturating_sub(1)].1,
                        None => last,
                    }
                };
                plan.phase = Phase::Age { after: cursor };
                Ok(false)
            }
            Phase::Floors => {
                for (chan, cutoff) in &plan.cutoffs {
                    self.raise_floor(*chan, *cutoff)?;
                }
                plan.phase = Phase::Age {
                    after: (i64::MIN, i64::MIN),
                };
                Ok(false)
            }
            Phase::Revalidate { after } => {
                // In the very transaction that deletes rows, before it picks them: no claim this
                // step keeps can be over a row it deletes.
                self.drop_unrevalidated_claims(plan.week_ago)?;
                let until = plan.until;
                if after >= until {
                    return Ok(true);
                }
                let high = after.saturating_add(WINDOW).min(until);
                let picked: Vec<i64> = {
                    let mut select = self.conn.prepare(
                        "SELECT row_id FROM message
                         WHERE row_id > ?1 AND row_id <= ?2 AND observed_ms < ?3
                           AND NOT EXISTS (
                             SELECT 1 FROM message_scope s
                             JOIN coverage c ON c.chan = s.chan AND c.scope_key = s.scope_key
                             WHERE s.row_id = message.row_id
                               AND c.t0_ms <= message.created_ms AND message.created_ms < c.t1_ms
                               AND c.full_ms >= ?3)
                         ORDER BY row_id",
                    )?;
                    let picked = select
                        .query_map(params![after, high, plan.week_ago], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<i64>>>()?;
                    picked
                };
                let cursor = if picked.is_empty() {
                    high
                } else {
                    let markers =
                        Self::by_marker(plan.deleted + count_i64(picked.len()), plan.total);
                    let deleted = self.delete_rows(&picked, markers, deadline)?;
                    plan.deleted += i64::try_from(deleted).unwrap_or(i64::MAX);
                    Stats::add(&self.shared.stats.expired_rows, deleted);
                    match usize::try_from(deleted).ok().filter(|&n| n < picked.len()) {
                        Some(n) => picked[n.saturating_sub(1)],
                        None => high,
                    }
                };
                plan.phase = Phase::Revalidate { after: cursor };
                Ok(cursor >= until)
            }
        }
    }

    /// The revalidation phase's claims and heads. It deletes every row observed before `week_ago`
    /// that no claim revalidated since (`full_ms` at or after it) holds, and a claim that was not
    /// would still say every message of its stretch is held, with those rows gone. So every such
    /// claim goes, whatever rows it holds: a claim may be weakened, never kept over a deletion.
    /// The rows of a head's unsettled band are held by no claim at all, only by the read of the
    /// newest end that listed them, so a head whose scope's newest end was last read before
    /// `week_ago` goes too.
    fn drop_unrevalidated_claims(&self, week_ago: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM coverage WHERE full_ms IS NULL OR full_ms < ?1",
            [week_ago],
        )?;
        self.conn.execute(
            "DELETE FROM scope_head WHERE COALESCE(checked_ms, head_listed_ms) < ?1",
            [week_ago],
        )?;
        Ok(())
    }

    /// Coverage of a channel never reaches below `floor`: the rows there are gone.
    fn raise_floor(&self, chan_id: i64, floor: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM coverage WHERE chan = ?1 AND t1_ms <= ?2",
            params![chan_id, floor],
        )?;
        self.conn.execute(
            "UPDATE coverage SET t0_ms = ?2 WHERE chan = ?1 AND t0_ms < ?2 AND t1_ms > ?2",
            params![chan_id, floor],
        )?;
        Ok(())
    }

    /// The size limit. Above it, a round deletes the oldest rows across channels, as many as the
    /// excess over 90 % of the limit suggests; a compaction then gives their space back, and the
    /// next check measures again. A few rounds between hourly passes at most.
    fn check_bytes(&mut self) {
        let w = &self.work;
        if self.stale()
            || w.evict.is_some()
            || w.compact_due
            || w.compact.is_some()
            || w.vacuum.is_some()
        {
            return;
        }
        let max = self.shared.limits.max_bytes;
        // The gate measure: occupied bytes on disk for a file, page_count ×
        // page_size for a memory database (`#2846` D1). Eviction below keeps
        // its used-bytes target either way.
        let occupied = if self.shared.memory {
            occupied_bytes(self.conn).unwrap_or(u64::MAX)
        } else {
            file::bytes_on_disk(self.path)
        };
        if occupied <= max {
            self.work.rounds = 0;
            return;
        }
        // Rounds of anything, eviction or tidying, are counted: a file that cannot get under
        // its limit (a reader holding the log, a limit below the schema) must not keep the
        // writer measuring and checkpointing for ever. They start again with the hourly pass.
        if self.work.rounds >= EVICTION_ROUNDS {
            return;
        }
        self.work.rounds += 1;
        let target = max / 10 * 9;
        let measured = self.page_counted_bytes().and_then(|(used, free)| {
            let rows: i64 = self
                .conn
                .query_row("SELECT COUNT(*) FROM message", [], |row| row.get(0))?;
            Ok((used, free, u64::try_from(rows).unwrap_or(0)))
        });
        match measured {
            Ok((used, _, rows)) if used >= target && rows > 0 => {
                // The share of rows to go is the share of bytes over the target, plus one
                // percent.
                let share = (used - target).saturating_mul(rows) / used.max(1) + rows / 100 + 1;
                self.work.evict = Some(usize::try_from(share).unwrap_or(usize::MAX));
            }
            Ok((_, free, _)) => {
                // The pages in use fit: what is over is free pages, or the write-ahead log.
                if free > 0 {
                    self.work.vacuum = Some(None);
                }
                self.request_truncate();
            }
            Err(error) => self.report("size check", Err(error)),
        }
    }

    /// The size of the pages in use, and how many pages are free.
    fn page_counted_bytes(&self) -> rusqlite::Result<(u64, i64)> {
        let pages: i64 = self.conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let free: i64 = self
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        let size: i64 = self.conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        Ok((
            u64::try_from((pages - free).max(0) * size).unwrap_or(0),
            free,
        ))
    }

    /// One eviction step: the oldest rows, by marker, with coverage raised above them in the
    /// same transaction. FTS5 `secure-delete` is off only inside this transaction, and back on
    /// before it commits.
    fn evict_step(&mut self) -> rusqlite::Result<()> {
        let Some(left) = self.work.evict else {
            return Ok(());
        };
        let started = Instant::now();
        let take = left.min(DELETE_CHUNK);
        let deleted = self.transaction(|w| {
            let picked: Vec<(i64, i64, i64)> = {
                let mut select = w.conn.prepare(
                    "SELECT row_id, chan, created_ms FROM message
                     ORDER BY created_ms, row_id LIMIT ?1",
                )?;
                let picked = select
                    .query_map([i64::try_from(take).unwrap_or(i64::MAX)], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                picked
            };
            if picked.is_empty() {
                return Ok(0);
            }
            let ids: Vec<i64> = picked.iter().map(|&(row_id, _, _)| row_id).collect();
            let deleted = w.delete_rows(&ids, true, started + STEP)?;
            let deleted = usize::try_from(deleted)
                .unwrap_or(usize::MAX)
                .min(picked.len());
            let mut floors: HashMap<i64, i64> = HashMap::new();
            for &(_, chan, created) in &picked[..deleted] {
                let floor = floors.entry(chan).or_insert(created);
                *floor = (*floor).max(created);
            }
            for (chan, newest) in floors {
                w.raise_floor(chan, newest.saturating_add(1))?;
            }
            Ok(deleted)
        })?;
        Stats::add(&self.shared.stats.eviction_chunks, 1);
        Stats::max(
            &self.shared.stats.eviction_chunk_max_us,
            micros(started.elapsed()),
        );
        Stats::add(&self.shared.stats.evicted_rows, count(deleted));
        if deleted == 0 || deleted >= left {
            // The compaction its markers owe gives the space back; the next size check measures.
            self.work.evict = None;
        } else {
            self.work.evict = Some(left - deleted);
        }
        self.request_truncate();
        Ok(())
    }

    /// One step of rebuilding `search_text` with the current rendering rules, by marker inside
    /// the step's own transaction, as eviction does: the old text of a row being re-rendered is
    /// nothing anyone asked to forget, and a compaction follows to give the space back.
    fn rebuild_step(&mut self) -> rusqlite::Result<()> {
        let version = super::search_text::stored_version(self.shared.search_text.as_ref());
        let source = Arc::clone(&self.shared.search_text);
        let deadline = self.pace_rebuild.deadline(Instant::now());
        let (done, changed) = self.transaction(|w| {
            let after: i64 = w
                .conn
                .query_row(
                    "SELECT value FROM meta WHERE key = 'search_text_rebuild_after'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let rows: Vec<(i64, String, crate::model::Message, String)> = {
                let mut statement = w.conn.prepare(
                    "SELECT m.row_id, c.provider_key, c.channel_id, m.message_id, m.author_id,
                            m.author, m.author_is_bot, m.reply_to, m.content, m.extra,
                            m.search_text
                     FROM message m JOIN channel c ON c.chan = m.chan
                     WHERE m.row_id > ?1 ORDER BY m.row_id LIMIT ?2",
                )?;
                let rows = statement
                    .query_map(params![after, REBUILD_PICK], |row| {
                        let channel_id: String = row.get(2)?;
                        let message = rows::reconstruct(
                            &channel_id,
                            &row.get::<_, String>(3)?,
                            &row.get::<_, String>(4)?,
                            &row.get::<_, String>(5)?,
                            row.get(6)?,
                            row.get(7)?,
                            row.get(8)?,
                            &row.get::<_, String>(9)?,
                        );
                        Ok((row.get(0)?, row.get(1)?, message, row.get(10)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            w.fts_option("secure-delete", 0)?;
            let mut last = after;
            let mut examined = 0;
            let mut changed = 0;
            for (row_id, provider_key, message, stored) in &rows {
                let rendered = source.rendered(provider_key, message);
                let text = super::search_text::build(&message.author, &rendered);
                if &text != stored {
                    w.hot.row_update_search.execute(params![row_id, text])?;
                    changed += 1;
                }
                last = *row_id;
                examined += 1;
                if Instant::now() >= deadline {
                    break;
                }
            }
            w.fts_option("secure-delete", 1)?;
            if changed > 0 {
                w.conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('compaction_due', '1')
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [],
                )?;
                // Remembered across steps, and restarts, for the end of the rebuild below.
                w.conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('search_text_rebuild_changed', '1')
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [],
                )?;
                w.owe_compaction();
            }
            let reached_end =
                examined == rows.len() && i64::try_from(rows.len()).unwrap_or(0) < REBUILD_PICK;
            if reached_end {
                // A rebuild that rewrote rows deleted their old entries by marker, and under
                // `detail = none` (cache schema 5) the markers and what they shadow outlive the
                // compaction and even an `optimize`: 20,000 rewritten rows left the index at 27 MB
                // where it is 10 MB built afresh. So the index is built afresh from the column,
                // once, at the end (`#604 server-side-search`; tests/cache_bench.rs measures it).
                // Deleting in place instead (`secure-delete` on) costs about forty times as long.
                let rewrote: bool = w.conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'search_text_rebuild_changed')",
                    [],
                    |row| row.get(0),
                )?;
                if rewrote {
                    let afresh = Instant::now();
                    w.conn.execute(
                        "INSERT INTO message_fts (message_fts) VALUES ('rebuild')",
                        [],
                    )?;
                    w.conn.execute(
                        "DELETE FROM meta WHERE key = 'search_text_rebuild_changed'",
                        [],
                    )?;
                    // The index is fresh: no marker is left for a compaction to drop.
                    w.conn
                        .execute("DELETE FROM meta WHERE key = 'compaction_due'", [])?;
                    if w.work.compact.is_none() {
                        w.work.compact_due = false;
                        w.work.compact_again = false;
                    }
                    tracing::info!(
                        took_ms = u64::try_from(afresh.elapsed().as_millis()).unwrap_or(u64::MAX),
                        "the message cache's search index was built afresh after its search text \
                         was rebuilt"
                    );
                }
                w.conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('search_text_version', ?1)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [&version],
                )?;
                w.conn.execute(
                    "DELETE FROM meta WHERE key = 'search_text_rebuild_after'",
                    [],
                )?;
            } else {
                w.conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('search_text_rebuild_after', ?1)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [last.to_string()],
                )?;
            }
            Ok((reached_end, changed))
        })?;
        let _ = changed;
        if done {
            self.shared
                .search_text_current
                .store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    /// One compaction step: rewrite the index without what markers cancel, in steps between
    /// batches, and know when it is really done.
    ///
    /// The first step gathers every segment into one merge (FTS5's `merge` with a negative page
    /// count), whose output is the only segment of a new last level: the kind of merge that
    /// drops deleted entries and their markers alike. The rest go on with it (a positive count),
    /// with `usermerge` lowered so that neither it nor a level of segments new since it began
    /// waits on the other. Batches keep writing segments meanwhile, so "a step found nothing to
    /// merge" says nothing; [`structure::merge_done`] reads the index's structure record after
    /// every step, in the step's own transaction, and the compaction is over when that merge is.
    /// If the structure cannot be read, or the merge is not of the kind that drops markers, or
    /// it has run four times longer than the index's size suggests, the rest is done in one go
    /// with `optimize`: slower, but never left undone.
    fn compact_step(&mut self) -> rusqlite::Result<()> {
        let mut compact = match self.work.compact.take() {
            Some(compact) => compact,
            None => {
                let pages: i64 =
                    self.conn
                        .query_row("SELECT COUNT(*) FROM message_fts_data", [], |row| {
                            row.get(0)
                        })?;
                self.transaction(|w| w.fts_option("usermerge", COMPACT_USERMERGE))?;
                self.work.compact_due = false;
                self.work.compact_again = false;
                let expected = pages / COMPACT_PAGES + 1;
                Compact {
                    started: Instant::now(),
                    output: None,
                    steps: 0,
                    cap: u32::try_from(expected.saturating_mul(4) + 100).unwrap_or(u32::MAX),
                }
            }
        };
        let slice_started = Instant::now();
        let output = compact.output;
        let progress = self.transaction(|w| {
            let pages = if output.is_some() {
                COMPACT_PAGES
            } else {
                -COMPACT_PAGES
            };
            w.conn.execute(
                "INSERT INTO message_fts (message_fts, rank) VALUES ('merge', ?1)",
                [pages],
            )?;
            let Some(now) = structure::read(w.conn)? else {
                return Ok(Progress::Unsure(
                    "the index's structure record did not parse",
                ));
            };
            Ok(match output {
                Some(output) if structure::merge_done(&now, output) => Progress::Done,
                Some(output) => Progress::Going(output),
                None => match now.sole_merge() {
                    Some(merge) if merge.oldest => Progress::Going(merge.output),
                    None if now.quiet() => Progress::Done,
                    _ => Progress::Unsure("the compaction's merge is not one that drops markers"),
                },
            })
        });
        let progress = match progress {
            Ok(progress) => progress,
            Err(error) => {
                // Abandoning it puts `usermerge` back; the debt stays recorded in the file.
                self.work.compact = Some(compact);
                return Err(error);
            }
        };
        compact.steps += 1;
        Stats::add(&self.shared.stats.compaction_steps, 1);
        Stats::max(
            &self.shared.stats.compaction_slice_max_us,
            micros(slice_started.elapsed()),
        );
        match progress {
            Progress::Going(output) if compact.steps < compact.cap => {
                compact.output = Some(output);
                self.work.compact = Some(compact);
                return Ok(());
            }
            Progress::Going(_) => self.optimize("the compaction ran past its expected length")?,
            Progress::Unsure(why) => self.optimize(why)?,
            Progress::Done => {}
        }
        self.transaction(|w| {
            w.fts_option("usermerge", USERMERGE)?;
            if !w.work.compact_again {
                w.conn
                    .execute("DELETE FROM meta WHERE key = 'compaction_due'", [])?;
            }
            Ok(())
        })?;
        if std::mem::take(&mut self.work.compact_again) {
            self.work.compact_due = true;
        }
        Stats::add(&self.shared.stats.compactions, 1);
        Stats::max(
            &self.shared.stats.compaction_max_us,
            micros(compact.started.elapsed()),
        );
        self.work.vacuum = Some(None);
        self.request_truncate();
        self.work.merge = true;
        Ok(())
    }

    /// Finish a compaction in one statement: FTS5's `optimize` merges every segment into one.
    fn optimize(&mut self, why: &str) -> rusqlite::Result<()> {
        tracing::warn!(
            reason = why,
            "the message cache compacts its index in one go; the writer pauses for it"
        );
        self.transaction(|w| {
            w.conn.execute(
                "INSERT INTO message_fts (message_fts) VALUES ('optimize')",
                [],
            )?;
            Ok(())
        })
    }

    fn vacuum_step(&mut self) -> rusqlite::Result<()> {
        let Some(budget) = self.work.vacuum else {
            return Ok(());
        };
        let pages = budget.map_or(VACUUM_PAGES, |left| left.min(VACUUM_PAGES));
        self.drain(&format!("PRAGMA incremental_vacuum({pages})"))?;
        let free: i64 = self
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        let left = budget.map(|left| left - pages);
        if free == 0 || left.is_some_and(|left| left <= 0) {
            self.work.vacuum = None;
            self.request_truncate();
        } else {
            self.work.vacuum = Some(left);
        }
        Ok(())
    }

    /// One merge step of the index's segments, which FTS5 would otherwise do inside a batch's
    /// commit. Ends the merging when a step finds nothing to merge.
    fn merge_step(&mut self) -> rusqlite::Result<()> {
        let before = self.conn.total_changes();
        self.transaction(|w| {
            w.conn.execute(
                "INSERT INTO message_fts (message_fts, rank) VALUES ('merge', ?1)",
                [MERGE_PAGES],
            )?;
            Ok(())
        })?;
        Stats::add(&self.shared.stats.merge_steps, 1);
        let idle = self.conn.total_changes().saturating_sub(before) <= 1;
        if self.work.weekly_pages > 0 {
            self.work.weekly_pages -= MERGE_PAGES;
            if idle || self.work.weekly_pages <= 0 {
                self.work.weekly_pages = 0;
                let now = self.now();
                self.transaction(|w| {
                    w.conn.execute(
                        "INSERT INTO meta (key, value) VALUES ('last_merge_ms', ?1)
                         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                        [now.to_string()],
                    )?;
                    Ok(())
                })?;
            }
        }
        if idle {
            self.work.merge = false;
        }
        Ok(())
    }

    // ---- maintenance ----------------------------------------------------------------------

    /// What every new writer does first: make sure `secure-delete` is on and automatic merging
    /// off whatever an earlier build or a crash left, and find the work a crash interrupted.
    fn start(&mut self) {
        // The writer alone gets a larger page cache: it walks the index's segments on every
        // insert, merge and delete, and re-reading them from the file was a tenth of its time.
        let cache = self
            .conn
            .pragma_update(None, "cache_size", WRITER_CACHE_KIB.to_string());
        self.report("page cache", cache);
        if self.checkpointer.is_some() {
            // The checkpointer copies the log back, off this thread.
            let automatic = self.conn.pragma_update(None, "wal_autocheckpoint", 0);
            self.report("automatic checkpoint", automatic);
        }
        let options = self.transaction(|w| {
            w.fts_option("secure-delete", 1)?;
            w.fts_option("automerge", 0)?;
            w.fts_option("usermerge", USERMERGE)?;
            // Markers a crash (or an earlier build) left uncompacted: the debt is recorded with
            // them, and cleared only when a compaction has dropped them.
            let owed: bool = w.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'compaction_due')",
                [],
                |row| row.get(0),
            )?;
            w.work.compact_due = owed;
            Ok(())
        });
        self.report("index options", options);
        let erased = self
            .conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM channel WHERE provider_key = ?1)",
                [ERASED_PROVIDER],
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(false);
        self.work.erase = erased;
        self.work.merge = true;
        self.publish();
    }

    fn maintain(&mut self, kind: Maintenance) {
        match kind {
            Maintenance::Hourly => self.schedule_hourly(),
            Maintenance::Weekly => self.work.weekly_pages = WEEKLY_MERGE_PAGES,
            Maintenance::RebuildSearchText => self
                .shared
                .search_text_current
                .store(false, Ordering::SeqCst),
            Maintenance::Bounds => {
                self.work.rounds = 0;
                self.check_bytes();
            }
        }
    }

    fn report(&self, what: &str, result: rusqlite::Result<()>) {
        if let Err(error) = result {
            tracing::warn!(code = %sqlite_code(&error), step = what, "message cache maintenance failed");
        }
    }

    /// The hourly pass, as background work: expired tombstones, the age limit, rows not
    /// revalidated within a week, the integrity check (at a quiet moment), a bounded vacuum, a
    /// checkpoint, and the weekly merge when it is due.
    fn schedule_hourly(&mut self) {
        self.last_hourly = Instant::now();
        let now = self.now();
        self.work.tombstones = Some(now.saturating_sub(TOMBSTONE_KEEP_MS));
        match self.expire_plan(now) {
            Ok(plan) => self.work.expire = Some(plan),
            Err(error) => self.report("age limit", Err(error)),
        }
        self.work.integrity_since.get_or_insert_with(Instant::now);
        self.work.vacuum.get_or_insert(Some(HOURLY_VACUUM_PAGES));
        self.request_truncate();
        self.work.rounds = 0;
        let last_merge: i64 = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'last_merge_ms'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if now.saturating_sub(last_merge) >= WEEKLY_MS {
            self.work.weekly_pages = WEEKLY_MERGE_PAGES;
        }
    }

    /// The FTS integrity check against the content table; on failure, a rebuild from it, which
    /// needs nothing from upstream.
    fn integrity(&mut self) {
        self.work.integrity_since = None;
        let checked = self.conn.execute(
            "INSERT INTO message_fts (message_fts, rank) VALUES ('integrity-check', 1)",
            [],
        );
        if let Err(error) = checked {
            Stats::add(&self.shared.stats.integrity_failures, 1);
            tracing::warn!(
                code = %sqlite_code(&error),
                "the message cache's full-text index failed its integrity check; rebuilding it"
            );
            let rebuilt = self.transaction(|w| {
                w.conn.execute(
                    "INSERT INTO message_fts (message_fts) VALUES ('rebuild')",
                    [],
                )?;
                Ok(())
            });
            self.report("index rebuild", rebuilt);
        }
    }

    /// Run a statement that may answer rows, and discard them.
    fn drain(&self, sql: &str) -> rusqlite::Result<()> {
        let mut statement = self.conn.prepare(sql)?;
        let mut rows = statement.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// A checkpoint by the writer itself, between its steps: a `TRUNCATE` one when deleted text
    /// may be in the log and no read is running, a `PASSIVE` one otherwise. Neither waits: the
    /// busy timeout is zero for it, and a busy answer (a read in progress, or the checkpointer
    /// in the middle of its own) leaves it to be tried again shortly. With nothing else writing,
    /// it copies every frame the checkpointer has not, so the next write restarts the log.
    fn checkpoint(&mut self) {
        let started = Instant::now();
        self.backfill_armed = false;
        let truncate =
            self.work.checkpoint && self.shared.readers_in_use.load(Ordering::SeqCst) == 0;
        let mode = if truncate { "TRUNCATE" } else { "PASSIVE" };
        let _ = self.conn.pragma_update(None, "busy_timeout", 0);
        let answer = self
            .conn
            .query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |row| {
                row.get::<_, i64>(0)
            });
        let _ = self.conn.pragma_update(None, "busy_timeout", 2000);
        match answer {
            Ok(0) if truncate => {
                Stats::add(&self.shared.stats.checkpoints_truncated, 1);
                self.work.checkpoint = false;
                self.work.checkpoint_after = None;
                self.work.truncate_since = None;
            }
            _ => {
                self.work.checkpoint_after = Some(Instant::now() + CHECKPOINT_RETRY);
            }
        }
        Stats::max(
            &self.shared.stats.writer_checkpoint_max_us,
            micros(started.elapsed()),
        );
    }
}
