//! A view's layout read from the file, in one snapshot (`#2426` R5a, [`crate::channel_layout`]).
//!
//! The view's messages older than a position (the newest when there is none), newest first; how
//! many messages the view holds and how many are newer than the chunk, counted, never stored; and
//! whether the claims make that every message of the view. Counts walk the `message_scope`
//! primary key (`chan, scope_key, created_ms, row_id`) or `message_by_time`, so a total costs a
//! range count, with a join only for the rows tied on a millisecond and for the threads and roots
//! a raw view leaves out (`#1608`, `#3453`). The SQLite steps each count took
//! are kept beside it: the cost a test measures, the same on a busy host as on a quiet one.

use rusqlite::{params, Connection, OptionalExtension, StatementStatus};

use super::coverage::covers;
use super::coverage::Interval;
use super::reader::{
    cached, chan_id, coverage_by_id, head_by_id, scoped, HeadRecord, MESSAGE_COLUMNS,
};
use super::rows::{CachedMessage, Scope};
use super::ChanKey;
use crate::classification::Excluded;
use crate::model::MessageId;

/// Which messages a layout lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutView {
    /// One scope's messages: Main, or a bridge's Flat (its whole list).
    Scope(Scope),
    /// Every message the file holds of the channel, each once: Slack's All (Main and the replies
    /// of the threads rooted on it) and Discord's (a channel and its threads' scopes). Equal to
    /// the page's All when the file holds the whole history and every thread whole, which is
    /// what `exact` then says.
    AllRows,
}

/// The SQLite virtual-machine steps the counts took: a load-invariant cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutSteps {
    /// Steps of the total's statements.
    pub total: u64,
    /// Steps of the newer count's statements (0 when the chunk is the newest).
    pub newer: u64,
}

/// What one layout read found.
#[derive(Clone, Debug, Default)]
pub struct LayoutRead {
    /// The chunk's messages, newest first, at most the asked limit.
    pub rows: Vec<CachedMessage>,
    /// Whether the file holds messages of the view older than the chunk's last.
    pub more_before: bool,
    /// How many messages of the view the file holds.
    pub total: u64,
    /// How many of them are newer than the chunk's first (the position and everything above it).
    pub newer: u64,
    /// Whether `total` is every message of the view: the claims cover the view from its start to
    /// its newest message without a hole (for [`LayoutView::AllRows`], Main's claims, and every
    /// thread's record exact with its replies all held).
    pub exact: bool,
    /// Whether nothing of the view is older than the chunk's last message.
    pub reaches_start: bool,
    /// The view's newest message and when this server last saw it.
    pub newest: Option<(MessageId, i64)>,
    /// What the counts cost.
    pub steps: LayoutSteps,
}

/// A layout read's outcome.
#[derive(Clone, Debug)]
pub enum LayoutAnswer {
    /// The read.
    Read(LayoutRead),
    /// The position named is not a message of the view (another channel's, a reply Main does not
    /// list, a transcript thread's, or unknown): no chunk can stand below it.
    NotInView,
}

/// SQLite sorts a missing `numeric_id` below every number; this stands for it in comparisons.
const NO_NUMBER: i64 = i64::MIN;

/// The rows a raw view leaves out are no row of it: excluded threads, and
/// excluded roots by their own id (`#3453`). The root half is the point — an
/// unanswered root has a NULL `thread_id`, so the thread test alone lets
/// exactly the weekly thread, before its first request lands, through every
/// row query here.
const NOT_EXCLUDED: &str =
    "(m.thread_id IS NULL OR m.thread_id NOT IN (SELECT value FROM json_each(?{T}))) \
                             AND m.message_id NOT IN (SELECT value FROM json_each(?{R}))";

/// A position in the view's order: creation time, then numeric id, then id.
type Position = (i64, i64, String);

/// Whether the file holds every message of a scope from its start up to and including
/// `upto_ms`: its claims cover the settled stretch from the start, and where `upto_ms` lies in the
/// head's unsettled band, the latest read of the newest end listed the whole band (as a served
/// newest page relies on, [`super::shadow`]). No head: the claims alone.
fn whole_to(intervals: &[Interval], head: Option<&HeadRecord>, upto_ms: i64) -> bool {
    let end = upto_ms.saturating_add(1);
    match head {
        Some(record) if upto_ms <= record.head.head_ms => {
            let band = record.head.unsettled_from_ms;
            let settled_end = end.min(band);
            let settled = settled_end <= 0 || covers(intervals, 0, settled_end).is_some();
            let banded = upto_ms < band || record.checked_from_ms.is_some_and(|from| from <= band);
            settled && banded
        }
        _ => covers(intervals, 0, end).is_some(),
    }
}

fn steps(statement: &rusqlite::Statement<'_>) -> u64 {
    u64::try_from(statement.get_status(StatementStatus::VmStep)).unwrap_or(0)
}

fn count(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> rusqlite::Result<(u64, u64)> {
    let mut statement = connection.prepare(sql)?;
    let n: i64 = statement.query_row(params, |row| row.get(0))?;
    Ok((u64::try_from(n).unwrap_or(0), steps(&statement)))
}

/// Read `view` of `chan`: up to `limit` messages older than `before` (newest when `None`), with
/// `excluded` left out of rows and counts alike — its threads whole, and its roots by their own
/// id for the rows that name no thread (`#3453`).
pub(crate) fn read(
    connection: &Connection,
    chan: &ChanKey,
    view: &LayoutView,
    before: Option<&str>,
    limit: usize,
    excluded: &Excluded,
) -> rusqlite::Result<LayoutAnswer> {
    let snapshot = connection.unchecked_transaction()?;
    let Some(id) = chan_id(&snapshot, chan)? else {
        return Ok(match before {
            Some(_) => LayoutAnswer::NotInView,
            None => LayoutAnswer::Read(LayoutRead::default()),
        });
    };
    let threads =
        serde_json::to_string(&excluded.thread_id_list()).unwrap_or_else(|_| "[]".to_owned());
    // `None` when no root is excluded, so the counts skip their root term
    // whole instead of paying a statement to learn it's zero.
    let roots = (!excluded.root_message_ids.is_empty()).then(|| {
        serde_json::to_string(&excluded.root_message_id_list()).unwrap_or_else(|_| "[]".to_owned())
    });
    let excluded = (threads.as_str(), roots.as_deref());
    let scope_key = match view {
        LayoutView::Scope(scope) => Some(scope.key()),
        LayoutView::AllRows => None,
    };
    let answer = match &scope_key {
        Some(key) => scope_read(&snapshot, chan, id, key, before, limit, excluded)?,
        None => all_rows_read(&snapshot, chan, id, before, limit, excluded)?,
    };
    snapshot.finish()?;
    Ok(answer)
}

#[allow(clippy::too_many_lines)]
fn scope_read(
    connection: &Connection,
    chan: &ChanKey,
    id: i64,
    key: &str,
    before: Option<&str>,
    limit: usize,
    (excluded, roots): (&str, Option<&str>),
) -> rusqlite::Result<LayoutAnswer> {
    let filter = NOT_EXCLUDED.replace("{T}", "3").replace("{R}", "4");
    let root_ids = roots.unwrap_or("[]");
    let position: Option<Position> = match before {
        None => None,
        Some(message_id) => {
            let found = connection
                .query_row(
                    &format!(
                        "SELECT s.created_ms, IFNULL(m.numeric_id, {NO_NUMBER}), m.message_id
                         FROM message m JOIN message_scope s ON s.row_id = m.row_id
                         WHERE m.chan = ?1 AND s.chan = ?1 AND s.scope_key = ?2 AND {filter}
                           AND m.message_id = ?5"
                    ),
                    params![id, key, excluded, root_ids, message_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            match found {
                Some(position) => Some(position),
                None => return Ok(LayoutAnswer::NotInView),
            }
        }
    };
    let take = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    let order = "ORDER BY s.created_ms DESC, m.numeric_id DESC, m.message_id DESC";
    let mut rows = match &position {
        None => {
            let mut statement = connection.prepare(&format!(
                "SELECT {MESSAGE_COLUMNS}, s.vouched_ms
                 FROM message_scope s JOIN message m ON m.row_id = s.row_id
                 WHERE s.chan = ?1 AND s.scope_key = ?2 AND {filter} {order} LIMIT ?5"
            ))?;
            let rows = statement
                .query_map(params![id, key, excluded, root_ids, take], |row| {
                    scoped(&chan.channel_id, row)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        }
        Some((at_ms, number, message_id)) => {
            let mut statement = connection.prepare(&format!(
                "SELECT {MESSAGE_COLUMNS}, s.vouched_ms
                 FROM message_scope s JOIN message m ON m.row_id = s.row_id
                 WHERE s.chan = ?1 AND s.scope_key = ?2 AND {filter}
                   AND (s.created_ms, IFNULL(m.numeric_id, {NO_NUMBER}), m.message_id) < (?5, ?6, ?7)
                 {order} LIMIT ?8"
            ))?;
            let rows = statement
                .query_map(
                    params![id, key, excluded, root_ids, at_ms, number, message_id, take],
                    |row| scoped(&chan.channel_id, row),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        }
    };
    let more_before = rows.len() > limit;
    rows.truncate(limit);
    // The total: the scope's primary-key range, less the rows the view leaves out. The counts
    // don't use the row filter at all, so the root half has to stand here too or they'd disagree
    // with the rows about an unanswered root (`#3453`).
    let (all, all_steps) = count(
        connection,
        "SELECT COUNT(*) FROM message_scope WHERE chan = ?1 AND scope_key = ?2",
        params![id, key],
    )?;
    // Driven from the excluded threads' own rows (`message_by_thread`), so the cost is theirs,
    // not the view's; a view member is found by its scope row.
    let in_excluded = "m.thread_id IN (SELECT value FROM json_each(?3))
         AND EXISTS (SELECT 1 FROM message_scope s
                     WHERE s.chan = ?1 AND s.scope_key = ?2 AND s.row_id = m.row_id)";
    // The roots that term didn't already count: an answered root has a `thread_id` and would
    // otherwise go twice. Counted on its own, by the `(chan, message_id)` index, rather than
    // OR-ed into a statement `INDEXED BY message_by_thread`, because an OR there is how the
    // index is lost.
    let root_only = "m.message_id IN (SELECT value FROM json_each(?4))
         AND (m.thread_id IS NULL OR m.thread_id NOT IN (SELECT value FROM json_each(?3)))
         AND EXISTS (SELECT 1 FROM message_scope s
                     WHERE s.chan = ?1 AND s.scope_key = ?2 AND s.row_id = m.row_id)";
    let (out, mut out_steps) = count(
        connection,
        &format!(
            "SELECT COUNT(*) FROM message m INDEXED BY message_by_thread
             WHERE m.chan = ?1 AND {in_excluded}"
        ),
        params![id, key, excluded],
    )?;
    let out = match roots {
        None => out,
        Some(roots) => {
            let (roots_out, steps) = count(
                connection,
                &format!("SELECT COUNT(*) FROM message m WHERE m.chan = ?1 AND {root_only}"),
                params![id, key, excluded, roots],
            )?;
            out_steps += steps;
            out + roots_out
        }
    };
    let total = all.saturating_sub(out);
    // Newer: the position and everything above it, the range past its millisecond plus the rows
    // tied on it at or above it, less the rows the view leaves out among them.
    let (newer, newer_steps) = match &position {
        None => (0, 0),
        Some((at_ms, number, message_id)) => {
            let (above, a) = count(
                connection,
                "SELECT COUNT(*) FROM message_scope
                 WHERE chan = ?1 AND scope_key = ?2 AND created_ms > ?3",
                params![id, key, at_ms],
            )?;
            let (tied, t) = count(
                connection,
                &format!(
                    "SELECT COUNT(*) FROM message_scope s JOIN message m ON m.row_id = s.row_id
                     WHERE s.chan = ?1 AND s.scope_key = ?2 AND s.created_ms = ?3
                       AND (IFNULL(m.numeric_id, {NO_NUMBER}), m.message_id) >= (?4, ?5)"
                ),
                params![id, key, at_ms, number, message_id],
            )?;
            let (out_above, mut o) = count(
                connection,
                &format!(
                    "SELECT COUNT(*) FROM message m INDEXED BY message_by_thread
                     WHERE m.chan = ?1 AND {in_excluded}
                       AND (m.created_ms, IFNULL(m.numeric_id, {NO_NUMBER}), m.message_id)
                           >= (?4, ?5, ?6)"
                ),
                params![id, key, excluded, at_ms, number, message_id],
            )?;
            let out_above = match roots {
                None => out_above,
                Some(roots) => {
                    let (roots_out, steps) = count(
                        connection,
                        &format!(
                            "SELECT COUNT(*) FROM message m WHERE m.chan = ?1 AND {root_only}
                               AND (m.created_ms, IFNULL(m.numeric_id, {NO_NUMBER}), m.message_id)
                                   >= (?5, ?6, ?7)"
                        ),
                        params![id, key, excluded, roots, at_ms, number, message_id],
                    )?;
                    o += steps;
                    out_above + roots_out
                }
            };
            ((above + tied).saturating_sub(out_above), a + t + o)
        }
    };
    let newest = newest_of(
        connection,
        &format!(
            "SELECT m.message_id, m.observed_ms, s.created_ms
             FROM message_scope s JOIN message m ON m.row_id = s.row_id
             WHERE s.chan = ?1 AND s.scope_key = ?2 AND {filter} {order} LIMIT 1"
        ),
        params![id, key, excluded, root_ids],
    )?;
    let coverage = coverage_by_id(connection, id, key)?;
    let head = head_by_id(connection, id, key)?;
    let exact = newest
        .as_ref()
        .is_some_and(|(_, _, newest_ms)| whole_to(&coverage, head.as_ref(), *newest_ms));
    let reaches_start = !more_before
        && rows
            .last()
            .is_some_and(|oldest| whole_to(&coverage, head.as_ref(), oldest.created_ms));
    Ok(LayoutAnswer::Read(LayoutRead {
        rows,
        more_before,
        total,
        newer,
        exact,
        reaches_start,
        newest: newest.map(|(message_id, observed_ms, _)| (message_id, observed_ms)),
        steps: LayoutSteps {
            total: all_steps + out_steps,
            newer: newer_steps,
        },
    }))
}

#[allow(clippy::too_many_lines)]
fn all_rows_read(
    connection: &Connection,
    chan: &ChanKey,
    id: i64,
    before: Option<&str>,
    limit: usize,
    (excluded, roots): (&str, Option<&str>),
) -> rusqlite::Result<LayoutAnswer> {
    let filter = NOT_EXCLUDED.replace("{T}", "2").replace("{R}", "3");
    let root_ids = roots.unwrap_or("[]");
    let position: Option<Position> = match before {
        None => None,
        Some(message_id) => {
            let found = connection
                .query_row(
                    &format!(
                        "SELECT m.created_ms, IFNULL(m.numeric_id, {NO_NUMBER}), m.message_id
                         FROM message m WHERE m.chan = ?1 AND {filter} AND m.message_id = ?4"
                    ),
                    params![id, excluded, root_ids, message_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            match found {
                Some(position) => Some(position),
                None => return Ok(LayoutAnswer::NotInView),
            }
        }
    };
    let take = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    let order = "ORDER BY m.created_ms DESC, m.numeric_id DESC, m.message_id DESC";
    let mut rows = match &position {
        None => {
            let mut statement = connection.prepare(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM message m
                 WHERE m.chan = ?1 AND {filter} {order} LIMIT ?4"
            ))?;
            let rows = statement
                .query_map(params![id, excluded, root_ids, take], |row| {
                    cached(&chan.channel_id, row)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        }
        Some((at_ms, number, message_id)) => {
            let mut statement = connection.prepare(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM message m
                 WHERE m.chan = ?1 AND {filter}
                   AND (m.created_ms, IFNULL(m.numeric_id, {NO_NUMBER}), m.message_id) < (?4, ?5, ?6)
                 {order} LIMIT ?7"
            ))?;
            let rows = statement
                .query_map(
                    params![id, excluded, root_ids, at_ms, number, message_id, take],
                    |row| cached(&chan.channel_id, row),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        }
    };
    let more_before = rows.len() > limit;
    rows.truncate(limit);
    let in_excluded = "thread_id IN (SELECT value FROM json_each(?2))";
    // The excluded roots that term didn't already count (`#3453`), as in `scope_read`: an
    // answered root has a `thread_id`, an unanswered one is only its own id.
    let root_only = "message_id IN (SELECT value FROM json_each(?3))
         AND (thread_id IS NULL OR thread_id NOT IN (SELECT value FROM json_each(?2)))";
    let by_thread = "message INDEXED BY message_by_thread";
    let (all, all_steps) = count(
        connection,
        "SELECT COUNT(*) FROM message WHERE chan = ?1",
        params![id],
    )?;
    let (out, mut out_steps) = count(
        connection,
        &format!("SELECT COUNT(*) FROM {by_thread} WHERE chan = ?1 AND {in_excluded}"),
        params![id, excluded],
    )?;
    let out = match roots {
        None => out,
        Some(roots) => {
            let (roots_out, steps) = count(
                connection,
                &format!("SELECT COUNT(*) FROM message WHERE chan = ?1 AND {root_only}"),
                params![id, excluded, roots],
            )?;
            out_steps += steps;
            out + roots_out
        }
    };
    let total = all.saturating_sub(out);
    let (newer, newer_steps) = match &position {
        None => (0, 0),
        Some((at_ms, number, message_id)) => {
            let (above, a) = count(
                connection,
                "SELECT COUNT(*) FROM message WHERE chan = ?1 AND created_ms > ?2",
                params![id, at_ms],
            )?;
            let (tied, t) = count(
                connection,
                &format!(
                    "SELECT COUNT(*) FROM message WHERE chan = ?1 AND created_ms = ?2
                       AND (IFNULL(numeric_id, {NO_NUMBER}), message_id) >= (?3, ?4)"
                ),
                params![id, at_ms, number, message_id],
            )?;
            let (out_above, mut o) = count(
                connection,
                &format!(
                    "SELECT COUNT(*) FROM {by_thread} WHERE chan = ?1 AND {in_excluded}
                       AND (created_ms, IFNULL(numeric_id, {NO_NUMBER}), message_id) >= (?3, ?4, ?5)"
                ),
                params![id, excluded, at_ms, number, message_id],
            )?;
            let out_above = match roots {
                None => out_above,
                Some(roots) => {
                    let (roots_out, steps) = count(
                        connection,
                        &format!(
                            "SELECT COUNT(*) FROM message WHERE chan = ?1 AND {root_only}
                               AND (created_ms, IFNULL(numeric_id, {NO_NUMBER}), message_id)
                                   >= (?4, ?5, ?6)"
                        ),
                        params![id, excluded, roots, at_ms, number, message_id],
                    )?;
                    o += steps;
                    out_above + roots_out
                }
            };
            ((above + tied).saturating_sub(out_above), a + t + o)
        }
    };
    let newest = newest_of(
        connection,
        &format!(
            "SELECT m.message_id, m.observed_ms, m.created_ms FROM message m
             WHERE m.chan = ?1 AND {filter} {order} LIMIT 1"
        ),
        params![id, excluded, root_ids],
    )?;
    // Exact: Main's claims cover the conversation from its start to the newest message, and every
    // thread (but an excluded one) is counted exactly with all its replies held.
    let main = coverage_by_id(connection, id, &Scope::Main.key())?;
    let main_head = head_by_id(connection, id, &Scope::Main.key())?;
    let short: i64 = connection.query_row(
        "SELECT COUNT(*) FROM thread t
         WHERE t.chan = ?1 AND t.thread_id NOT IN (SELECT value FROM json_each(?2))
           AND NOT (t.reply_count_exact = 1 AND t.reply_count IS NOT NULL
                    AND t.reply_count <= (SELECT COUNT(*) FROM message m
                                          WHERE m.chan = t.chan AND m.thread_id = t.thread_id
                                            AND m.is_root = 0))",
        params![id, excluded],
        |row| row.get(0),
    )?;
    // Main's own newest: a reply newer than every top-level message is vouched by its thread.
    let main_newest: Option<i64> = connection
        .query_row(
            "SELECT MAX(created_ms) FROM message_scope WHERE chan = ?1 AND scope_key = ?2",
            params![id, Scope::Main.key()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let exact = short == 0
        && newest.is_some()
        && main_newest.is_some_and(|newest_ms| whole_to(&main, main_head.as_ref(), newest_ms));
    let reaches_start = !more_before
        && rows
            .last()
            .is_some_and(|oldest| whole_to(&main, main_head.as_ref(), oldest.created_ms));
    Ok(LayoutAnswer::Read(LayoutRead {
        rows,
        more_before,
        total,
        newer,
        exact,
        reaches_start,
        newest: newest.map(|(message_id, observed_ms, _)| (message_id, observed_ms)),
        steps: LayoutSteps {
            total: all_steps + out_steps,
            newer: newer_steps,
        },
    }))
}

fn newest_of(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> rusqlite::Result<Option<(MessageId, i64, i64)>> {
    connection
        .query_row(sql, params, |row| {
            Ok((MessageId(row.get(0)?), row.get(1)?, row.get(2)?))
        })
        .optional()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::fixtures::{self, newest_proof, Fixture, T0};
    use crate::cache::{Limits, ListStart, Read};
    use crate::model::Message;

    /// A cache with no age limit in effect (the cutoff falls before provider time 0), so a claim
    /// from a scope's start reaches 0 (`super::super::below`): the only copy whose total can be
    /// exact. A copy with an age limit never is (`an_age_limited_copy...`).
    fn unlimited(tag: &str) -> Fixture {
        Fixture::with_limits(
            tag,
            Limits {
                max_days: u16::MAX,
                ..Limits::default()
            },
        )
    }

    /// `n` top-level messages of `C1` Main, a second apart and older than `T0`, ids `m000000`
    /// upward (oldest first), listed with a claim from the scope's start when `whole`.
    fn seed(fx: &Fixture, n: usize, whole: bool) {
        let rows: Vec<Message> = (0..n)
            .map(|i| {
                let ago = i64::try_from(n - i).expect("small") * 1_000;
                fixtures::message(&format!("m{i:06}"), "ann", &format!("body {i}"), T0 - ago)
            })
            .collect();
        fx.list(rows, T0, whole.then(|| newest_proof(ListStart::ScopeStart)));
    }

    fn read_view(
        fx: &Fixture,
        view: &LayoutView,
        before: Option<&str>,
        limit: usize,
        excluded: &[&str],
    ) -> LayoutAnswer {
        read_excluded(
            fx,
            view,
            before,
            limit,
            &Excluded {
                thread_ids: excluded.iter().map(|s| (*s).to_owned()).collect(),
                root_message_ids: Default::default(),
            },
        )
    }

    fn read_excluded(
        fx: &Fixture,
        view: &LayoutView,
        before: Option<&str>,
        limit: usize,
        excluded: &Excluded,
    ) -> LayoutAnswer {
        match fx.cache.layout(&fx.chan, view, before, limit, excluded) {
            Read::Served(answer) => answer,
            other => panic!("not served: {other:?}"),
        }
    }

    fn main_read(fx: &Fixture, before: Option<&str>, limit: usize) -> LayoutRead {
        match read_view(fx, &LayoutView::Scope(Scope::Main), before, limit, &[]) {
            LayoutAnswer::Read(read) => read,
            LayoutAnswer::NotInView => panic!("{before:?} not in view"),
        }
    }

    fn ids(read: &LayoutRead) -> Vec<&str> {
        read.rows
            .iter()
            .map(|row| row.message.id.as_str())
            .collect()
    }

    /// Run SQL against the cache file directly: a state no listing makes in one line.
    fn sql(fx: &Fixture, statement: &str) {
        fx.settle();
        let connection = rusqlite::Connection::open(fx.path()).expect("the file opens");
        connection.execute_batch(statement).expect("the SQL runs");
    }

    #[test]
    fn the_newest_chunk_is_newest_first_with_the_views_counts() {
        let fx = unlimited("layout-newest");
        seed(&fx, 10, true);
        let read = main_read(&fx, None, 4);
        assert_eq!(ids(&read), ["m000009", "m000008", "m000007", "m000006"]);
        assert!(read.more_before && !read.reaches_start);
        assert_eq!((read.total, read.newer), (10, 0));
        assert!(read.exact, "claimed from the scope's start: every message");
        assert_eq!(
            read.newest.as_ref().map(|(id, _)| id.as_str()),
            Some("m000009")
        );
    }

    #[test]
    fn a_chunk_below_a_message_counts_what_is_newer_and_ends_at_the_start() {
        let fx = unlimited("layout-below");
        seed(&fx, 10, true);
        let middle = main_read(&fx, Some("m000006"), 4);
        assert_eq!(ids(&middle), ["m000005", "m000004", "m000003", "m000002"]);
        assert_eq!(middle.newer, 4, "m000006 and the three above it");
        assert!(middle.more_before && !middle.reaches_start);
        let last = main_read(&fx, Some("m000003"), 4);
        assert_eq!(ids(&last), ["m000002", "m000001", "m000000"]);
        assert_eq!(last.newer, 7);
        assert!(!last.more_before && last.reaches_start);
        assert_eq!(last.total, 10);
    }

    #[test]
    fn an_age_limited_copy_is_never_exact_even_claimed_from_the_start() {
        // The default limit stamps the claim from the cutoff: messages older than it may exist
        // upstream that the file will never hold, so the total is a lower bound.
        let fx = Fixture::new("layout-age-limited");
        seed(&fx, 6, true);
        let read = main_read(&fx, None, 10);
        assert_eq!(read.total, 6);
        assert!(!read.exact && !read.reaches_start);
    }

    #[test]
    fn without_a_claim_from_the_start_the_total_is_not_exact() {
        let fx = unlimited("layout-unclaimed");
        seed(&fx, 6, false);
        let read = main_read(&fx, None, 10);
        assert_eq!(read.total, 6);
        assert!(!read.exact, "older messages may exist the copy never read");
        assert!(!read.reaches_start);
    }

    #[test]
    fn a_position_outside_the_view_answers_not_in_view() {
        let fx = Fixture::new("layout-outside");
        seed(&fx, 4, true);
        // Unknown anywhere.
        assert!(matches!(
            read_view(&fx, &LayoutView::Scope(Scope::Main), Some("nope"), 5, &[]),
            LayoutAnswer::NotInView
        ));
        // Another channel's message.
        let other = ChanKey::new("p", "C2");
        fx.offer(
            &other,
            super::super::Observation::Listing(super::super::Listing {
                scope: Scope::Main,
                rows: vec![super::super::Incoming::new(
                    fixtures::message("c2msg", "bo", "elsewhere", T0 - 500),
                    Scope::Main,
                )],
                observed_ms: T0,
                proof: None,
            }),
        );
        assert!(matches!(
            read_view(&fx, &LayoutView::Scope(Scope::Main), Some("c2msg"), 5, &[]),
            LayoutAnswer::NotInView
        ));
        // A reply Main does not list: not a position of Main, but one of All.
        fx.list_scope(
            Scope::Thread("m000001".into()),
            vec![fixtures::reply("r1", "m000001", "a reply", T0 - 2_500)],
            T0,
            None,
        );
        assert!(matches!(
            read_view(&fx, &LayoutView::Scope(Scope::Main), Some("r1"), 5, &[]),
            LayoutAnswer::NotInView
        ));
        let LayoutAnswer::Read(all) = read_view(&fx, &LayoutView::AllRows, Some("r1"), 5, &[])
        else {
            panic!("a reply is a position of All");
        };
        assert_eq!(all.total, 5, "four messages and the reply");
    }

    #[test]
    fn transcript_threads_leave_rows_and_counts_alike() {
        let fx = Fixture::new("layout-transcripts");
        seed(&fx, 5, true);
        fx.list_scope(
            Scope::Thread("m000002".into()),
            vec![
                fixtures::reply("r1", "m000002", "trace one", T0 - 2_600),
                fixtures::reply("r2", "m000002", "trace two", T0 - 2_400),
            ],
            T0,
            None,
        );
        // The root carries its thread, as every provider's root does.
        sql(
            &fx,
            "UPDATE message SET thread_id = 'm000002', is_root = 1 WHERE message_id = 'm000002'",
        );
        let LayoutAnswer::Read(main) =
            read_view(&fx, &LayoutView::Scope(Scope::Main), None, 10, &["m000002"])
        else {
            panic!("served");
        };
        assert_eq!(main.total, 4, "the transcript's root left out of Main");
        assert!(!ids(&main).contains(&"m000002"));
        let LayoutAnswer::Read(all) = read_view(&fx, &LayoutView::AllRows, None, 10, &["m000002"])
        else {
            panic!("served");
        };
        assert_eq!(all.total, 4, "and its replies out of All");
        let LayoutAnswer::Read(below) =
            read_view(&fx, &LayoutView::AllRows, Some("m000003"), 10, &["m000002"])
        else {
            panic!("served");
        };
        assert_eq!(
            below.newer, 2,
            "m000003 and m000004; the transcript's rows are not counted"
        );
        assert_eq!(ids(&below), ["m000001", "m000000"]);
        // And a position inside the transcript is not one of the view.
        assert!(matches!(
            read_view(&fx, &LayoutView::AllRows, Some("r1"), 10, &["m000002"]),
            LayoutAnswer::NotInView
        ));
    }

    #[test]
    fn an_unanswered_excluded_root_leaves_rows_and_counts_alike() {
        // `#3453`: the weekly thread before its first request lands. Its root has
        // a NULL `thread_id`, so the thread test alone let it through the row
        // queries AND the counts, which would have counted in layout a root the
        // timeline hides. Once a reply answers it the row gains a thread, and
        // the counts must not subtract it twice.
        let fx = Fixture::new("layout-system-root");
        seed(&fx, 5, true);
        let hidden = Excluded {
            thread_ids: ["weekly".to_owned()].into(),
            root_message_ids: ["m000002".to_owned()].into(),
        };
        let LayoutAnswer::Read(main) =
            read_excluded(&fx, &LayoutView::Scope(Scope::Main), None, 10, &hidden)
        else {
            panic!("served");
        };
        assert_eq!(ids(&main), ["m000004", "m000003", "m000001", "m000000"]);
        assert_eq!(main.total, 4, "the count agrees with the rows");
        assert_eq!(
            main.newest.as_ref().map(|(id, _)| id.as_str()),
            Some("m000004")
        );
        let LayoutAnswer::Read(below) = read_excluded(
            &fx,
            &LayoutView::Scope(Scope::Main),
            Some("m000003"),
            10,
            &hidden,
        ) else {
            panic!("served");
        };
        assert_eq!(ids(&below), ["m000001", "m000000"]);
        assert_eq!(
            below.newer, 2,
            "m000003 and m000004; the root isn't newer work"
        );
        let LayoutAnswer::Read(all) = read_excluded(&fx, &LayoutView::AllRows, None, 10, &hidden)
        else {
            panic!("served");
        };
        assert_eq!(all.total, 4);
        assert!(
            matches!(
                read_excluded(
                    &fx,
                    &LayoutView::Scope(Scope::Main),
                    Some("m000002"),
                    10,
                    &hidden
                ),
                LayoutAnswer::NotInView
            ),
            "a hidden root isn't a position of the view"
        );
        // Answered: the root gains its thread and a reply stands in it, so the
        // thread term counts both and the root term must add nothing.
        fx.list_scope(
            Scope::Thread("weekly".into()),
            vec![fixtures::reply("r1", "weekly", "a request", T0 - 2_400)],
            T0,
            None,
        );
        sql(
            &fx,
            "UPDATE message SET thread_id = 'weekly', is_root = 1 WHERE message_id = 'm000002'",
        );
        let LayoutAnswer::Read(main) =
            read_excluded(&fx, &LayoutView::Scope(Scope::Main), None, 10, &hidden)
        else {
            panic!("served");
        };
        assert_eq!(main.total, 4, "not subtracted twice once it has a thread");
        let LayoutAnswer::Read(all) =
            read_excluded(&fx, &LayoutView::AllRows, Some("m000003"), 10, &hidden)
        else {
            panic!("served");
        };
        assert_eq!(all.total, 4, "the reply leaves All with its root");
        assert_eq!(all.newer, 2);
        // Shown, it counts beside its rows, because the set carries neither half.
        let LayoutAnswer::Read(shown) =
            read_excluded(&fx, &LayoutView::AllRows, None, 10, &Excluded::default())
        else {
            panic!("served");
        };
        assert_eq!(shown.total, 6);
    }

    #[test]
    fn a_partial_row_is_counted_and_said_so() {
        let fx = Fixture::new("layout-partial");
        seed(&fx, 5, true);
        sql(
            &fx,
            "UPDATE message SET content_partial = 1 WHERE message_id = 'm000003'",
        );
        let read = main_read(&fx, None, 10);
        assert_eq!(
            read.total, 5,
            "a message of the view, whatever is held of its text"
        );
        let partial: Vec<&str> = read
            .rows
            .iter()
            .filter(|row| row.content_partial)
            .map(|row| row.message.id.as_str())
            .collect();
        assert_eq!(partial, ["m000003"]);
        assert_eq!(main_read(&fx, Some("m000002"), 10).newer, 3);
    }

    #[test]
    fn rows_tied_on_a_millisecond_keep_the_timelines_order() {
        let fx = Fixture::new("layout-ties");
        let at = T0 - 5_000;
        fx.list(
            vec![
                fixtures::message("t-a", "ann", "a", at),
                fixtures::message("t-b", "ann", "b", at),
                fixtures::message("t-c", "ann", "c", at),
                fixtures::message("t-d", "ann", "d", at + 1),
            ],
            T0,
            Some(newest_proof(ListStart::ScopeStart)),
        );
        let newest = main_read(&fx, None, 10);
        assert_eq!(
            ids(&newest),
            ["t-d", "t-c", "t-b", "t-a"],
            "no numeric ids: the tie falls to the id, newest first"
        );
        let timeline: Vec<String> = fx.ids(&Scope::Main).into_iter().rev().collect();
        assert_eq!(ids(&newest), timeline);
        let below = main_read(&fx, Some("t-c"), 10);
        assert_eq!(ids(&below), ["t-b", "t-a"]);
        assert_eq!(
            below.newer, 2,
            "the tied position and the one after its millisecond"
        );
    }

    #[test]
    fn all_rows_is_exact_only_with_every_thread_whole() {
        let fx = unlimited("layout-all-exact");
        seed(&fx, 3, true);
        fx.list_scope(
            Scope::Thread("m000001".into()),
            vec![
                fixtures::reply("r1", "m000001", "one", T0 - 1_800),
                fixtures::reply("r2", "m000001", "two", T0 - 1_600),
            ],
            T0,
            None,
        );
        sql(
            &fx,
            "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact,
                                 last_activity_ms, verified_ms)
             SELECT chan, 'm000001', 'm000001', 2, 1, 0, 0 FROM channel WHERE channel_id = 'C1'
             ON CONFLICT (chan, thread_id) DO UPDATE SET reply_count = 2, reply_count_exact = 1",
        );
        let all = |fx: &Fixture| match read_view(fx, &LayoutView::AllRows, None, 10, &[]) {
            LayoutAnswer::Read(read) => read,
            LayoutAnswer::NotInView => panic!("served"),
        };
        let whole = all(&fx);
        assert_eq!(whole.total, 5);
        assert!(
            whole.exact,
            "Main claimed from its start, the thread's two replies held"
        );
        sql(
            &fx,
            "UPDATE thread SET reply_count = 4 WHERE thread_id = 'm000001'",
        );
        assert!(!all(&fx).exact, "two of four replies held");
        sql(
            &fx,
            "UPDATE thread SET reply_count = 2, reply_count_exact = 0 WHERE thread_id = 'm000001'",
        );
        assert!(
            !all(&fx).exact,
            "a count that is not the provider's exact one"
        );
    }

    /// The counts' cost in SQLite steps, at 5,000 and 50,000 messages: linear in the view, the
    /// same on any host. Printed for the evidence; bounded here.
    #[test]
    fn the_counts_cost_steps_linear_in_the_view() {
        let mut measured = Vec::new();
        for n in [5_000_usize, 50_000] {
            let fx = Fixture::new(&format!("layout-steps-{n}"));
            seed(&fx, n, true);
            let newest = main_read(&fx, None, 2_000);
            assert_eq!(newest.total, u64::try_from(n).expect("small"));
            let middle_id = format!("m{:06}", n / 2);
            let middle = main_read(&fx, Some(&middle_id), 2_000);
            assert_eq!(middle.newer, u64::try_from(n - n / 2).expect("small"));
            let LayoutAnswer::Read(all) =
                read_view(&fx, &LayoutView::AllRows, Some(&middle_id), 2_000, &[])
            else {
                panic!("served");
            };
            eprintln!(
                "layout steps at {n}: main total {} newer {}; all total {} newer {}",
                newest.steps.total, middle.steps.newer, all.steps.total, all.steps.newer
            );
            measured.push((n, newest.steps, middle.steps, all.steps));
        }
        for (n, newest, middle, all) in &measured {
            let bound = 8 * u64::try_from(*n).expect("small") + 1_000;
            for steps in [newest.total, middle.newer, all.total, all.newer] {
                assert!(
                    steps <= bound,
                    "{steps} steps at {n} messages, bound {bound}"
                );
            }
        }
        let (small, large) = (&measured[0], &measured[1]);
        let ratio = large.1.total as f64 / small.1.total.max(1) as f64;
        assert!(
            (8.0..=12.0).contains(&ratio),
            "ten times the messages costs about ten times the steps, not {ratio:.2}"
        );
    }
}
