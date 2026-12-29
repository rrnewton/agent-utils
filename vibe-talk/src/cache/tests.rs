//! Behaviour tests for the cache as a whole: the file, the writer, the merge rules applied, the
//! coverage stamps, the erase protocol and the bounds. `#208 persistent-cache`, milestone
//! `cache-store`.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicI64;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use super::coverage::{Interval, Source, SETTLE_AFTER_LOCAL_MS, SETTLE_MS};
use super::fixtures::{self, message, newest_proof, reply, Fixture, ManualClock, T0};
use super::*;
use crate::model::{Message, Reaction};
use crate::threads::MessageThread;

pub(super) const STEP: i64 = 600_000;

/// Message `i`: created `i` steps of ten minutes after the origin.
pub(super) fn m(i: i64) -> Message {
    message(
        &format!("m{i}"),
        "ada",
        &format!("body number {i}"),
        T0 + i * STEP,
    )
}

/// A root of `thread`, counting `replies` replies exactly.
pub(super) fn threaded_root(
    id: &str,
    thread: &str,
    content: &str,
    at: i64,
    replies: u64,
) -> Message {
    let mut root = message(id, "ada", content, at);
    root.thread = Some(MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: thread.to_owned(),
        root_message_id: Some(mid(id)),
        is_root: true,
        broadcast: false,
        reply_count: Some(replies),
        reply_count_exact: true,
        unread_count: None,
        unread_exact: false,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: None,
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    });
    root
}

pub(super) fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn mid(id: &str) -> MessageId {
    MessageId(id.to_owned())
}

pub(super) fn push(fx: &Fixture, message: Message, update: bool, observed_ms: i64) {
    fx.offer(
        &fx.chan,
        Observation::Push {
            push: Push::Upsert {
                message: Box::new(Incoming::new(message, Scope::Main)),
                update,
                partial: false,
            },
            observed_ms,
        },
    );
}

pub(super) fn push_delete(fx: &Fixture, id: &str, observed_ms: i64) {
    fx.offer(
        &fx.chan,
        Observation::Push {
            push: Push::Delete {
                id: mid(id),
                created_ms: None,
            },
            observed_ms,
        },
    );
}

pub(super) fn held(fx: &Fixture, id: &str) -> Option<CachedMessage> {
    fx.cache
        .message(&fx.chan, &mid(id))
        .served()
        .expect("served")
}

pub(super) fn content(fx: &Fixture, id: &str) -> Option<String> {
    held(fx, id).map(|m| m.message.content)
}

pub(super) fn intervals(fx: &Fixture, scope: &Scope) -> Vec<Interval> {
    fx.cache.coverage(&fx.chan, scope).served().expect("served")
}

pub(super) fn sql_count(cache: &MessageCache, sql: &str) -> i64 {
    cache
        .read(None, |c| c.query_row(sql, [], |r| r.get(0)))
        .served()
        .expect("served")
}

/// The FTS integrity check against the content table, on a private connection: the readers are
/// query-only.
pub(super) fn integrity(fx: &Fixture) {
    let connection = rusqlite::Connection::open(fx.path()).expect("open");
    connection
        .execute(
            "INSERT INTO message_fts (message_fts, rank) VALUES ('integrity-check', 1)",
            [],
        )
        .expect("the full-text index agrees with the message table");
}

// ---- the file ----------------------------------------------------------------------------------

#[test]
fn every_connection_has_its_pragmas_after_a_close_and_a_reopen() {
    let dir = crate::testing::TempDir::new("cache-pragmas");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let expected: Vec<(String, String)> = [
        ("secure_delete", "1"),
        ("synchronous", "1"),
        ("journal_size_limit", "4194304"),
        ("busy_timeout", "2000"),
        ("temp_store", "2"),
        ("foreign_keys", "1"),
        ("journal_mode", "wal"),
        ("application_id", "1987333443"),
        ("auto_vacuum", "2"),
    ]
    .iter()
    .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
    .collect();
    for _ in 0..2 {
        let cache = fixtures::open(&dir, &clock, Limits::default());
        let probed = cache.probe_pragmas();
        assert_eq!(
            probed.len(),
            4,
            "the writer, the checkpointer and both readers"
        );
        for (connection, pragmas) in probed.iter().enumerate() {
            assert_eq!(pragmas, &expected, "connection {connection}");
        }
        drop(cache);
    }
}

#[cfg(unix)]
#[test]
fn the_file_and_its_wal_and_shm_are_0600() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::new("cache-modes");
    fx.list(vec![m(1)], T0, None);
    for member in file::family(&fx.path()).iter().take(3) {
        let mode = std::fs::metadata(member)
            .unwrap_or_else(|e| panic!("{} exists: {e}", member.display()))
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{}", member.display());
    }
    let dir_mode = std::fs::metadata(fx.path().parent().expect("dir"))
        .expect("dir")
        .permissions()
        .mode();
    assert_eq!(dir_mode & 0o777, 0o700);
}

#[test]
fn a_foreign_file_is_refused_and_left_exactly_as_it_was() {
    let dir = crate::testing::TempDir::new("cache-foreign");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let cache_dir = dir.path().join("cache");
    file::ensure_private_dir(&cache_dir).expect("dir");
    let path = cache_dir.join("c.sqlite3");
    let open = || {
        MessageCache::open(CacheOptions {
            clock: Arc::clone(&clock) as Arc<dyn Clock>,
            ..CacheOptions::new(&path)
        })
    };
    std::fs::write(&path, b"somebody else's notes").expect("write");
    assert!(matches!(open(), Err(CacheError::Foreign(_))));
    assert_eq!(
        std::fs::read(&path).expect("read"),
        b"somebody else's notes"
    );

    std::fs::remove_file(&path).expect("rm");
    let other = rusqlite::Connection::open(&path).expect("other db");
    other
        .execute_batch("CREATE TABLE theirs (x); INSERT INTO theirs VALUES (1);")
        .expect("theirs");
    drop(other);
    let before = std::fs::read(&path).expect("read");
    assert!(matches!(open(), Err(CacheError::Foreign(_))));
    assert_eq!(std::fs::read(&path).expect("read"), before);
}

#[test]
fn a_half_created_file_is_taken_as_ours_and_initialised() {
    let dir = crate::testing::TempDir::new("cache-half");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let cache_dir = dir.path().join("cache");
    file::ensure_private_dir(&cache_dir).expect("dir");
    let path = cache_dir.join("c.sqlite3");
    // An empty file: created, and nothing more, before a crash.
    file::create_if_absent(&path).expect("create");
    let cache = fixtures::open(&dir, &clock, Limits::default());
    assert_eq!(cache.counts().served().expect("counts"), Counts::default());
    drop(cache);
    file::unlink_family(&path);
    // A SQLite file with no application id and no schema.
    let bare = rusqlite::Connection::open(&path).expect("bare");
    bare.execute_batch("CREATE TABLE t (x); DROP TABLE t;")
        .expect("touch");
    drop(bare);
    assert_eq!(
        schema::read_header(&path).expect("header"),
        schema::Header::Unmarked
    );
    let cache = fixtures::open(&dir, &clock, Limits::default());
    let writer = cache.probe_pragmas().remove(0);
    assert!(
        writer.contains(&("auto_vacuum".to_owned(), "2".to_owned())),
        "{writer:?}"
    );
    drop(cache);
    assert_eq!(
        schema::read_header(&path).expect("header"),
        schema::Header::Ours
    );
}

#[test]
fn a_second_open_of_one_path_refuses_and_the_store_file_is_refused() {
    let fx = Fixture::new("cache-twice");
    let second = MessageCache::open(CacheOptions::new(fx.path()));
    assert!(matches!(second, Err(CacheError::Locked(_))), "{second:?}");
    let store = fx.dir.path().join("cache").join("store.sqlite3");
    let refused = MessageCache::open(CacheOptions {
        store_path: Some(store.clone()),
        ..CacheOptions::new(&store)
    });
    assert!(matches!(refused, Err(CacheError::Filesystem(_))));
}

#[test]
fn an_unreadable_file_of_ours_is_rebuilt() {
    let dir = crate::testing::TempDir::new("cache-corrupt");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let cache_dir = dir.path().join("cache");
    file::ensure_private_dir(&cache_dir).expect("dir");
    let path = cache_dir.join("c.sqlite3");
    let mut bytes = vec![0x5a_u8; 8192];
    bytes[..16].copy_from_slice(b"SQLite format 3\0");
    bytes[68..72].copy_from_slice(&schema::APPLICATION_ID_BYTES);
    std::fs::write(&path, &bytes).expect("write");
    let cache = fixtures::open(&dir, &clock, Limits::default());
    assert_eq!(cache.counts().served().expect("usable"), Counts::default());
}

#[test]
fn a_newer_additive_schema_is_used_and_an_incompatible_one_is_rebuilt() {
    let fx = Fixture::new("cache-compat");
    fx.list(vec![m(1)], T0, None);
    let path = fx.path();
    let Fixture {
        cache, clock, dir, ..
    } = fx;
    drop(cache);
    let poke = |version: i64, compat: &str| {
        let c = rusqlite::Connection::open(&path).expect("open");
        c.pragma_update(None, "user_version", version)
            .expect("version");
        c.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'schema_compat'",
            [compat],
        )
        .expect("compat");
    };
    let known = i64::try_from(schema::STEPS.len()).expect("a few steps");
    poke(known + 1, &known.to_string());
    let cache = fixtures::open(&dir, &clock, Limits::default());
    assert_eq!(cache.counts().served().expect("counts").messages, 1, "kept");
    drop(cache);
    poke(known + 1, &(known + 1).to_string());
    let cache = fixtures::open(&dir, &clock, Limits::default());
    assert_eq!(
        cache.counts().served().expect("counts").messages,
        0,
        "rebuilt"
    );
}

#[test]
fn migrations_are_additive_and_keep_what_the_file_holds() {
    let fx = Fixture::new("cache-migrate");
    fx.list(vec![m(1), m(2)], T0, None);
    let path = fx.path();
    drop(fx.cache);
    let connection = rusqlite::Connection::open(&path).expect("open");
    let mut ladder = schema::STEPS.to_vec();
    ladder.push(schema::Step {
        sql: "ALTER TABLE message ADD COLUMN later_column INTEGER;
              CREATE INDEX message_by_later ON message (later_column);",
        compat: 1,
    });
    schema::migrate(&connection, &ladder).expect("additive step");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("version");
    assert_eq!(version, i64::try_from(ladder.len()).expect("a few steps"));
    let rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM message WHERE later_column IS NULL",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(rows, 2);
    // Applying the ladder again does nothing.
    schema::migrate(&connection, &ladder).expect("idempotent");
}

#[test]
fn a_file_of_schema_one_takes_the_record_of_what_was_left_out_and_keeps_its_rows() {
    let dir = crate::testing::TempDir::new("cache-migrate-v2");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let cache_dir = dir.path().join("cache");
    file::ensure_private_dir(&cache_dir).expect("dir");
    let path = cache_dir.join("c.sqlite3");
    file::create_if_absent(&path).expect("create");
    {
        let connection = rusqlite::Connection::open(&path).expect("open");
        schema::prepare_writer(&connection, schema::Header::Empty, &schema::STEPS[..1])
            .expect("schema 1");
        connection
            .execute_batch(
                "INSERT INTO channel (chan, provider_key, channel_id) VALUES (1, 'p', 'C1');
                 INSERT INTO scope_head (chan, scope_key, head_ms, unsettled_from_ms,
                        head_listed_ms) VALUES (1, 'main', 5, 6, 7);",
            )
            .expect("rows");
    }
    let cache = fixtures::open(&dir, &clock, Limits::default());
    assert_eq!(cache.counts().served().expect("counts").channels, 1, "kept");
    let (dropped, checked, checked_from): (Option<i64>, Option<i64>, Option<i64>) = cache
        .read(None, |c| {
            c.query_row(
                "SELECT c.dropped_ms, h.checked_ms, h.checked_from_ms FROM channel c
                 JOIN scope_head h ON h.chan = c.chan",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .served()
        .expect("served");
    assert_eq!((dropped, checked, checked_from), (None, None, None));
}

/// `#602 history-settings-and-limits`. A file of schema 4, its index holding positions, opens at
/// schema 5 with every row kept and the index rebuilt without them: searchable by trigrams, sound,
/// still erasing what it deletes (`secure-delete`), and kept in step by its triggers.
#[test]
fn a_file_of_schema_four_rebuilds_its_index_without_positions_and_keeps_its_rows() {
    let dir = crate::testing::TempDir::new("cache-migrate-v5");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let cache_dir = dir.path().join("cache");
    file::ensure_private_dir(&cache_dir).expect("dir");
    let path = cache_dir.join("c.sqlite3");
    file::create_if_absent(&path).expect("create");
    {
        let connection = rusqlite::Connection::open(&path).expect("open");
        schema::prepare_writer(&connection, schema::Header::Empty, &schema::STEPS[..4])
            .expect("schema 4");
        connection
            .execute_batch(
                "INSERT INTO channel (chan, provider_key, channel_id) VALUES (1, 'p', 'C1');",
            )
            .expect("channel");
        for i in 0..50 {
            connection
                .execute(
                    "INSERT INTO message (chan, message_id, created_ms, observed_ms, home_scope,
                        author_id, author, author_is_bot, content, content_hash, search_text)
                     VALUES (1, ?1, ?2, ?2, 'main', 'U1', 'ada', 0, ?3, 'h', ?3)",
                    rusqlite::params![format!("m{i}"), T0 + i, format!("ada said wombatfig {i}")],
                )
                .expect("row");
        }
        let sql: String = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name = 'message_fts'",
                [],
                |r| r.get(0),
            )
            .expect("schema");
        assert!(sql.contains("detail = full"), "{sql}");
    }
    let cache = fixtures::open(&dir, &clock, Limits::default());
    let read = |sql: &'static str| {
        cache
            .read(None, move |c| {
                c.query_row(sql, [], |r| r.get::<_, String>(0))
            })
            .served()
            .expect("served")
    };
    assert!(
        read("SELECT sql FROM sqlite_schema WHERE name = 'message_fts'").contains("detail = none")
    );
    let count = |term: &str| -> i64 {
        let query = search::fts_query(&[term.to_owned()]);
        cache
            .read(None, move |c| {
                c.query_row(
                    "SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH ?1",
                    [query.as_str()],
                    |r| r.get(0),
                )
            })
            .served()
            .expect("served")
    };
    assert_eq!(count("wombatfig"), 50, "every row is in the rebuilt index");
    assert_eq!(count("platypus"), 0);
    let secure: i64 = cache
        .read(None, |c| {
            c.query_row(
                "SELECT v FROM message_fts_config WHERE k = 'secure-delete'",
                [],
                |r| r.get(0),
            )
        })
        .served()
        .expect("served");
    assert_eq!(secure, 1, "the rebuilt index still erases what it deletes");
    drop(cache);
    let connection = rusqlite::Connection::open(&path).expect("reopen");
    connection
        .execute(
            "INSERT INTO message_fts (message_fts, rank) VALUES ('integrity-check', 1)",
            [],
        )
        .expect("the rebuilt index is sound");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(
        version,
        i64::try_from(super::schema::STEPS.len()).expect("step count fits"),
        "the file migrated to the latest schema"
    );
}

/// A head written before cache schema 3 does not say where the read that set it began listing, and
/// a membership does not say which read vouched for it: the band of such a head is vouched for by
/// nothing until the next read of the newest end, which records both.
#[test]
fn a_head_of_schema_two_vouches_for_no_band_until_the_next_read_of_the_newest_end() {
    let fx = Fixture::new("cache-migrate-v3");
    let proof = Some(newest_proof(ListStart::At(T0 + STEP)));
    let first = T0 + 6 * STEP + 1_000;
    fx.clock.set(first);
    fx.list((1..=6).map(m).collect(), first, proof);
    let path = fx.path();
    let Fixture {
        cache, clock, dir, ..
    } = fx;
    drop(cache);
    {
        // What a file of schema 2 held: no reach, no vouch.
        let c = rusqlite::Connection::open(&path).expect("open");
        c.execute_batch(
            "UPDATE scope_head SET checked_from_ms = NULL;
             UPDATE message_scope SET vouched_ms = NULL;",
        )
        .expect("as schema 2 left them");
    }
    let fx = Fixture {
        cache: fixtures::open(&dir, &clock, Limits::default()),
        chan: ChanKey::new("p", "C1"),
        clock,
        dir,
    };
    fx.cache
        .retain_only(RouteSnapshot::new([fx.chan.clone()], ["p".to_owned()]));
    fx.settle();
    let window = shadow::Ask::Window {
        consumer: shadow::Consumer::Messages,
        limit: 1,
    };
    let decide = |asked_ms: i64| {
        let query = shadow::query(&window, observe::Shape::DiscordNative, false).expect("query");
        let view = fx
            .cache
            .shadow_view(&fx.chan, &query, &Excluded::default())
            .served()
            .expect("served");
        let facts = shadow::Facts {
            asked_ms,
            live_fed: false,
            fed_since_ms: None,
            dropped_ms: None,
            barrier: true,
            feed: shadow::Feed::AdditionsOnly,
        };
        (shadow::decide(&window, &view, &facts), view)
    };
    let (decision, view) = decide(first + 1_000);
    assert_eq!(
        (view.head_checked_from_ms, view.rows[0].vouched_ms),
        (None, None)
    );
    assert_eq!(decision, shadow::Decision::Miss(shadow::Miss::Gap));
    let second = first + 5_000;
    fx.clock.set(second);
    fx.list((1..=6).map(m).collect(), second, proof);
    let (decision, view) = decide(second + 1_000);
    assert_eq!(
        (view.head_checked_from_ms, view.rows[0].vouched_ms),
        (Some(T0 + STEP), Some(second))
    );
    assert_eq!(decision, shadow::Decision::Serve);
}

// ---- the full-text index and privacy -----------------------------------------------------------

/// The oracle test: after mixed inserts, edits, deletions by push and by absence, and a cascade
/// erase, `MATCH` finds exactly what `instr` finds, and the index passes its integrity check.
#[test]
fn match_agrees_with_instr_through_mixed_writes_and_erases() {
    let fx = Fixture::new("cache-oracle");
    let words = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
    ];
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let pick = |n: u64| usize::try_from(n).unwrap_or(0);
    let other = ChanKey::new("p", "C2");
    let mut observed = T0;
    for round in 0..40_i64 {
        observed += 1_000;
        let mut rows = Vec::new();
        for _ in 0..(1 + next(6)) {
            let i = i64::try_from(next(30)).unwrap_or(0);
            let text = format!(
                "{} {} round{round}",
                words[pick(next(8))],
                words[pick(next(8))]
            );
            rows.push(message(&format!("m{i}"), "ada", &text, T0 + i * STEP));
        }
        let chan = if next(4) == 0 { &other } else { &fx.chan };
        let listing = |proof: Option<Proof>| {
            Observation::Listing(Listing {
                scope: Scope::Main,
                rows: rows
                    .iter()
                    .cloned()
                    .map(|r| Incoming::new(r, Scope::Main))
                    .collect(),
                observed_ms: observed,
                proof,
            })
        };
        match next(5) {
            0 => fx.offer(
                chan,
                Observation::Push {
                    push: Push::Delete {
                        id: mid(&format!("m{}", next(30))),
                        created_ms: None,
                    },
                    observed_ms: observed,
                },
            ),
            1 => fx.offer(chan, listing(Some(newest_proof(ListStart::ScopeStart)))),
            _ => fx.offer(chan, listing(None)),
        }
        if round == 30 {
            fx.cache.erase_channels(std::slice::from_ref(&other));
            fx.settle();
        }
        let terms = words
            .iter()
            .map(|w| (*w).to_owned())
            .chain([format!("round{round}"), "number".to_owned()]);
        for term in terms {
            let (by_index, by_scan) = fx
                .cache
                .read(None, |c| {
                    let quoted = search::fts_query(std::slice::from_ref(&term));
                    let mut a =
                        c.prepare("SELECT rowid FROM message_fts WHERE message_fts MATCH ?1")?;
                    let found: BTreeSet<i64> = a
                        .query_map([quoted], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    let mut b =
                        c.prepare("SELECT row_id FROM message WHERE instr(search_text, ?1) > 0")?;
                    let scanned: BTreeSet<i64> = b
                        .query_map([&term], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok((found, scanned))
                })
                .served()
                .expect("served");
            assert_eq!(by_index, by_scan, "round {round}, term {term:?}");
        }
    }
    integrity(&fx);
    assert_eq!(fx.cache.stats().ops_failed, 0);
}

#[test]
fn a_tombstoned_unique_string_leaves_the_index_the_file_and_the_wal() {
    let fx = Fixture::new("cache-privacy");
    let secret = "zebracorn-quasar-71f3";
    fx.list(
        vec![
            message("keep", "ada", "ordinary words", T0),
            message(
                "gone",
                "ada",
                &format!("a message saying {secret} once"),
                T0 + 1,
            ),
        ],
        T0,
        None,
    );
    push_delete(&fx, "gone", T0 + 10);
    // The writer checkpointed after the tombstone batch; no `optimize` anywhere.
    let found: i64 = fx
        .cache
        .read(None, |c| {
            c.query_row(
                "SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH ?1",
                [search::fts_query(&[secret.to_owned()])],
                |r| r.get(0),
            )
        })
        .served()
        .expect("served");
    assert_eq!(found, 0);
    assert!(fx.cache.stats().checkpoints_truncated >= 1);
    let needle = secret.as_bytes();
    for member in file::family(&fx.path()).iter().take(2) {
        let bytes = std::fs::read(member).unwrap_or_default();
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "{} still holds the deleted text",
            member.display()
        );
    }
    assert!(fx
        .cache
        .tombstoned(&fx.chan, &mid("gone"))
        .served()
        .expect("served"));
    integrity(&fx);
}

#[test]
fn listing_an_unchanged_row_again_writes_nothing() {
    let fx = Fixture::new("cache-unchanged");
    let rows = vec![m(1), m(2), m(3)];
    fx.list(rows.clone(), T0, None);
    let before = fx.cache.stats();
    assert_eq!(before.rows_written, 3);
    fx.list(rows, T0 + 5_000, None);
    let after = fx.cache.stats();
    assert_eq!(after.rows_written, 3, "nothing rewritten");
    assert_eq!(after.rows_unchanged, 3);
}

#[test]
fn every_batch_is_counted_in_the_duration_histogram_the_stats_carry() {
    let fx = Fixture::new("cache-batch-histogram");
    assert_eq!(fx.cache.stats().batch_us.count(), 0);
    assert_eq!(fx.cache.stats().batch_us.quantile_us(0.99), 0, "none yet");
    for i in 1..=5 {
        fx.list(vec![m(i)], T0 + i, None);
    }
    let stats = fx.cache.stats();
    assert!(stats.batches >= 1);
    assert_eq!(
        stats.batch_us.count(),
        stats.batches,
        "one duration per batch"
    );
    let (p50, p99) = (
        stats.batch_us.quantile_us(0.5),
        stats.batch_us.quantile_us(0.99),
    );
    assert!(
        p50 <= p99 && p99 <= stats.batch_max_us,
        "{p50} {p99} {}",
        stats.batch_max_us
    );
    let json = serde_json::to_value(&stats).expect("numbers serialize");
    assert_eq!(json["batch_us"]["count"], stats.batches);
    assert_eq!(json["batch_us"]["p99_us"], p99);
    assert!(json["batch_us"]["octaves_us"].is_array());
}

#[test]
fn a_shadow_view_reads_the_head_the_coverage_and_the_rows_and_honours_blocks() {
    let fx = Fixture::new("cache-shadow-view");
    let proof = newest_proof(ListStart::At(T0 + STEP));
    fx.list(vec![m(1), m(2), m(3), m(4)], T0 + 1_000, Some(proof));
    let applied = fx.cache.applied_seq();
    let view = |query: &shadow::Query| fx.cache.shadow_view(&fx.chan, query, &Excluded::default());
    let ids_of = |rows: &[CachedMessage]| -> Vec<String> {
        rows.iter().map(|row| row.message.id.0.clone()).collect()
    };

    let newest = view(&shadow::Query::Newest {
        scope: Scope::Main,
        limit: 2,
    })
    .served()
    .expect("served");
    assert_eq!(
        newest.head,
        fx.cache
            .head(&fx.chan, &Scope::Main)
            .served()
            .expect("served")
    );
    assert!(newest.head.is_some());
    assert_eq!(newest.coverage, intervals(&fx, &Scope::Main));
    assert_eq!(ids_of(&newest.rows), ids(&["m3", "m4"]));

    let span = |from: i64, until: Option<i64>, limit: usize| {
        view(&shadow::Query::Span {
            scope: Scope::Main,
            from_ms: from,
            until_ms: until,
            limit,
        })
        .served()
        .expect("served")
    };
    let between = span(T0 + 2 * STEP, Some(T0 + 4 * STEP), 10);
    assert_eq!(
        ids_of(&between.rows),
        ids(&["m2", "m3"]),
        "until is exclusive"
    );
    assert_eq!(between.head, newest.head);
    assert_eq!(ids_of(&span(T0 + 2 * STEP, None, 1).rows), ids(&["m2"]));

    let one = view(&shadow::Query::Message { id: mid("m2") })
        .served()
        .expect("served");
    assert_eq!(ids_of(&one.rows), ids(&["m2"]));
    assert_eq!(one.home, Some(Scope::Main));
    assert_eq!(one.coverage, intervals(&fx, &Scope::Main));
    assert_eq!(
        view(&shadow::Query::Message { id: mid("absent") }),
        Read::Served(shadow::View::default())
    );

    // The scope blocked: neither it nor a message at home in it is read.
    fx.cache.block_scope(&fx.chan, &Scope::Main);
    assert_eq!(
        view(&shadow::Query::Newest {
            scope: Scope::Main,
            limit: 2
        }),
        Read::Blocked
    );
    assert_eq!(
        view(&shadow::Query::Message { id: mid("m2") }),
        Read::Blocked
    );
    fx.cache.unblock(&fx.chan, Some(&Scope::Main));
    assert_eq!(fx.cache.blocks(), 0);
    fx.cache.block_channel(&fx.chan);
    assert_eq!(fx.cache.blocks(), 1);
    assert_eq!(
        view(&shadow::Query::Message { id: mid("m2") }),
        Read::Blocked
    );
    fx.cache.unblock(&fx.chan, None);

    let covered: i64 = intervals(&fx, &Scope::Main)
        .iter()
        .map(|interval| interval.t1_ms - interval.t0_ms)
        .sum();
    assert!(covered > 0);
    assert_eq!(fx.cache.covered_ms(), Read::Served(covered));
    assert_eq!(fx.cache.applied_seq(), applied, "reading wrote nothing");
}

// ---- the merge rules ---------------------------------------------------------------------------

#[test]
fn a_read_that_started_before_a_pushed_edit_never_reverts_it() {
    let fx = Fixture::new("cache-revert");
    fx.list(vec![m(1)], T0 + 100, None);
    let edited = Message {
        content: "edited body".to_owned(),
        ..m(1)
    };
    push(&fx, edited, true, T0 + 200);
    assert_eq!(content(&fx, "m1").as_deref(), Some("edited body"));
    // A read that started at 150 (or a snapshot as of 150) brings the old text: kept out.
    fx.list(vec![m(1)], T0 + 150, None);
    assert_eq!(content(&fx, "m1").as_deref(), Some("edited body"));
    // A later read with newer text replaces it.
    let again = Message {
        content: "edited twice".to_owned(),
        ..m(1)
    };
    fx.list(vec![again], T0 + 300, None);
    assert_eq!(content(&fx, "m1").as_deref(), Some("edited twice"));
}

#[test]
fn a_deletion_leaves_only_ids_and_times_and_only_a_later_read_brings_it_back() {
    let fx = Fixture::new("cache-tombstone");
    fx.list(vec![m(1)], T0 + 100, None);
    push_delete(&fx, "m1", T0 + 200);
    assert_eq!(content(&fx, "m1"), None);
    let columns: Vec<String> = fx
        .cache
        .read(None, |c| {
            let mut s = c.prepare("SELECT name FROM pragma_table_info('tombstone')")?;
            let names = s.query_map([], |r| r.get(0))?.collect();
            names
        })
        .served()
        .expect("served");
    assert_eq!(
        columns,
        ids(&["chan", "message_id", "created_ms", "deleted_ms"])
    );
    fx.list(vec![m(1)], T0 + 150, None);
    assert_eq!(content(&fx, "m1"), None, "a read from before the deletion");
    assert_eq!(fx.cache.stats().rows_held_by_tombstone, 1);
    fx.list(vec![m(1)], T0 + 250, None);
    assert!(content(&fx, "m1").is_some(), "a read from after it");
    assert!(!fx
        .cache
        .tombstoned(&fx.chan, &mid("m1"))
        .served()
        .expect("served"));
    // A deletion of an id the cache never held still leaves a tombstone.
    push_delete(&fx, "never-seen", T0 + 300);
    assert!(fx
        .cache
        .tombstoned(&fx.chan, &mid("never-seen"))
        .served()
        .expect("served"));
}

#[test]
fn absence_from_an_exhaustive_home_listing_spares_the_band_and_rows_pushed_meanwhile() {
    let fx = Fixture::new("cache-absence");
    let proof = newest_proof(ListStart::ScopeStart);
    fx.list(vec![m(1), m(2), m(3), m(10)], T0 + 100, Some(proof));
    // Pushed while the next read runs: observed at 150, after that read started at 120.
    push(&fx, m(4), false, T0 + 150);
    // In m10's band: a row created a minute before m10, seen before the read.
    let late = message("late", "ada", "late", T0 + 10 * STEP - 60_000);
    push(&fx, late, false, T0 + 110);
    // The read that started at 120 lacks m2, m4 and the late one.
    fx.list(vec![m(1), m(3), m(10)], T0 + 120, Some(proof));
    assert_eq!(content(&fx, "m2"), None, "absent and seen before: deleted");
    assert!(
        content(&fx, "m4").is_some(),
        "pushed after the read started"
    );
    assert!(content(&fx, "late").is_some(), "inside the unsettled band");
    assert!(fx
        .cache
        .tombstoned(&fx.chan, &mid("m2"))
        .served()
        .expect("served"));
    // A listing without a proof deletes nothing.
    fx.list(vec![m(10)], T0 + 130, None);
    assert!(content(&fx, "m1").is_some());
}

#[test]
fn a_message_never_held_is_absent_on_arrival_when_a_later_listing_proved_its_stretch_without_it() {
    let fx = Fixture::new("cache-absent-on-arrival");
    let rows = |rows: Vec<Message>, observed_ms: i64| Observation::Rows {
        rows: rows
            .into_iter()
            .map(|m| Incoming::new(m, Scope::Main))
            .collect(),
        scope: None,
        observed_ms,
    };
    // A read that started at 200 proves main from its start without m2 and m4.
    let proof = newest_proof(ListStart::ScopeStart);
    fx.list(vec![m(1), m(3), m(10)], T0 + 200, Some(proof));
    // A read that started at 150, before it, lands only now: m2 was gone by 200.
    fx.offer(&fx.chan, rows(vec![m(2)], T0 + 150));
    assert_eq!(content(&fx, "m2"), None, "a deleted message put back");
    assert!(fx
        .cache
        .tombstoned(&fx.chan, &mid("m2"))
        .served()
        .expect("served"));
    // So was m4, which the live feed saw at 190 and the poller publishes late.
    push(&fx, m(4), false, T0 + 190);
    assert_eq!(content(&fx, "m4"), None);
    assert_eq!(fx.cache.stats().rows_held_by_tombstone, 2);
    // A read that began after the listing says it exists again.
    fx.offer(&fx.chan, rows(vec![m(4)], T0 + 250));
    assert!(content(&fx, "m4").is_some());
    // The unsettled band proves nothing: a row seen before the listing, inside it, is held.
    let late = message("late", "ada", "late", T0 + 10 * STEP - 60_000);
    push(&fx, late, false, T0 + 150);
    assert!(content(&fx, "late").is_some());
    // Nor does a listing of main say anything of a reply, whose home is its thread.
    fx.offer(
        &fx.chan,
        Observation::Rows {
            rows: vec![Incoming::new(
                reply("r1", "m1", "a reply", T0 + 2 * STEP),
                Scope::Thread("m1".to_owned()),
            )],
            scope: None,
            observed_ms: T0 + 150,
        },
    );
    assert!(content(&fx, "r1").is_some());
}

#[test]
fn a_push_of_the_text_already_held_protects_the_row_from_an_older_listings_absence() {
    let fx = Fixture::new("cache-push-refresh");
    let proof = newest_proof(ListStart::At(T0));
    fx.list(vec![m(1), m(2), m(10)], T0 + 100, Some(proof));
    let before = fx.cache.stats().rows_written;
    // The live feed says m2 is there, as it is, at 200.
    push(&fx, m(2), true, T0 + 200);
    // A read that started at 150 lacks it: it began before the push saw it, so proves nothing.
    fx.list(vec![m(1), m(10)], T0 + 150, Some(proof));
    assert!(content(&fx, "m2").is_some());
    assert_eq!(
        held(&fx, "m2").expect("held").observed_ms,
        T0 + 200,
        "the push moved the time its text was last seen"
    );
    // A re-listing of unchanged rows still writes nothing.
    fx.list(vec![m(1), m(2), m(10)], T0 + 300, None);
    assert_eq!(
        fx.cache.stats().rows_written,
        before + 1,
        "only the push wrote"
    );
}

#[test]
fn listing_a_threads_replies_again_rewrites_neither_its_rows_nor_its_record() {
    let fx = Fixture::new("cache-thread-quiet");
    let replies = || {
        vec![
            reply("r1", "m1", "one", T0 + STEP + 1),
            reply("r2", "m1", "two", T0 + STEP + 2),
        ]
    };
    let thread = Scope::Thread("m1".to_owned());
    fx.list_scope(thread.clone(), replies(), T0 + 10, None);
    let verified = |fx: &Fixture| {
        sql_count(
            &fx.cache,
            "SELECT verified_ms FROM thread WHERE thread_id = 'm1'",
        )
    };
    assert_eq!(verified(&fx), T0 + 10);
    let written = fx.cache.stats().rows_written;
    fx.list_scope(thread, replies(), T0 + 50, None);
    assert_eq!(fx.cache.stats().rows_written, written);
    assert_eq!(verified(&fx), T0 + 10, "a reply carries no count to verify");
    // A thread list that counts the replies does verify the record.
    fx.offer(
        &fx.chan,
        Observation::Threads {
            threads: vec![ThreadRecord {
                thread_id: "m1".to_owned(),
                root_id: Some(mid("m1")),
                reply_count: Some(2),
                reply_count_exact: true,
                last_activity_ms: T0 + STEP + 2,
                held_name: None,
                held_name_observed: false,
            }],
            observed_ms: T0 + 60,
        },
    );
    assert_eq!(verified(&fx), T0 + 60);
}

#[test]
fn thread_facts_holds_every_reply_of_a_thread_longer_than_a_page() {
    // `#1986 vibe-talk-one-page-complete-rows`: the serve-time count must not be bounded by a
    // page (50, or the server's 99): a thread holding 120 replies answers with all 120.
    let fx = Fixture::new("cache-thread-facts");
    let replies: Vec<Message> = (1..=120_i64)
        .map(|i| {
            let mut row = reply(
                &format!("r{i}"),
                "m1",
                &format!("reply number {i}"),
                T0 + STEP + i,
            );
            row.author = format!("author-{}", i % 3);
            row.author_id = crate::model::UserId(format!("U-{}", i % 3));
            // `#3401 bridge-warnings-auto-read`: the count judges a warning by its author too,
            // so the held reply has to carry the flag the file already held.
            row.author_is_bot = i % 3 == 0;
            row
        })
        .collect();
    fx.list_scope(Scope::Thread("m1".to_owned()), replies, T0 + 10, None);
    let facts = fx
        .cache
        .thread_facts(&fx.chan, &ids(&["m1", "unknown"]))
        .served()
        .expect("served");
    assert_eq!(facts.len(), 1, "only the held thread, absent never empty");
    assert_eq!(facts[0].thread_id, "m1");
    assert_eq!(facts[0].replies.len(), 120);
    assert_eq!(facts[0].replies[0].id.as_str(), "r1", "oldest first");
    assert_eq!(facts[0].replies[119].id.as_str(), "r120");
    assert!(
        facts[0].replies[2].author_is_bot && !facts[0].replies[3].author_is_bot,
        "a held reply lost whether its author is a bot"
    );
    let (count, latest) = fx
        .cache
        .thread_totals(&fx.chan, &Excluded::default())
        .served()
        .expect("served");
    assert_eq!(count, 1);
    assert_eq!(latest, Some(T0 + STEP + 120));
    // `#3453`: an excluded thread leaves both halves, so a total beside hidden rows
    // doesn't claim their thread or their activity.
    let (count, latest) = fx
        .cache
        .thread_totals(
            &fx.chan,
            &Excluded {
                thread_ids: ["m1".to_owned()].into(),
                root_message_ids: Default::default(),
            },
        )
        .served()
        .expect("served");
    assert_eq!((count, latest), (0, None));
}

#[test]
fn thread_counts_leave_excluded_records_out_by_thread_or_root() {
    // `#3470`: every count a cache answer makes, beside an ordinary
    // control of the same shape. The hidden rootless record is excluded
    // by its root alone, because a classification can know a root whose
    // record names a thread it never saw.
    let fx = Fixture::new("cache-thread-counts-excluded");
    fx.list(
        vec![
            threaded_root("ord-zero-root", "ord-zero", "ordinary", T0, 1),
            threaded_root("sys-zero-root", "sys-zero", "weekly", T0 + STEP, 1),
        ],
        T0 + 2 * STEP,
        None,
    );
    let record = |thread: &str, root: &str, activity: i64| ThreadRecord {
        thread_id: thread.to_owned(),
        root_id: Some(mid(root)),
        reply_count: Some(1),
        reply_count_exact: true,
        last_activity_ms: activity,
        held_name: None,
        held_name_observed: false,
    };
    fx.offer(
        &fx.chan,
        Observation::Threads {
            threads: vec![
                record("ord-ghost", "ord-missing", T0 + 5 * STEP),
                record("sys-ghost", "sys-missing", T0 + 9 * STEP),
                record("ord-zero", "ord-zero-root", T0 + 4 * STEP),
                record("sys-zero", "sys-zero-root", T0 + 8 * STEP),
            ],
            observed_ms: T0 + 3 * STEP,
        },
    );
    // The writer keeps no record a provider counts at no replies, so the
    // inventory state Discord's list can leave behind is written directly.
    rusqlite::Connection::open(fx.path())
        .expect("open")
        .execute(
            "UPDATE thread SET reply_count = 0 WHERE thread_id IN ('ord-zero', 'sys-zero')",
            [],
        )
        .expect("zero the counts");
    let excluded = Excluded {
        thread_ids: ["sys-zero".to_owned()].into(),
        root_message_ids: ["sys-missing".to_owned()].into(),
    };
    assert_eq!(
        fx.cache
            .thread_unlisted(&fx.chan, &Excluded::default())
            .served()
            .expect("served"),
        (2, 2),
        "the controls aren't there to be left out of"
    );
    assert_eq!(
        fx.cache
            .thread_unlisted(&fx.chan, &excluded)
            .served()
            .expect("served"),
        (1, 1),
        "a hidden record still made the list say it was missing threads"
    );
    assert_eq!(
        fx.cache
            .thread_totals(&fx.chan, &excluded)
            .served()
            .expect("served"),
        (2, Some(T0 + 5 * STEP)),
        "a hidden record counted, or its activity dated the channel"
    );

    // A channel whose only thread is hidden: the snapshot's rows stay raw
    // for the cursors, and `has_threads` describes the view.
    let other = ChanKey::new("p", "C2");
    fx.offer(
        &other,
        Observation::Listing(Listing {
            scope: Scope::Main,
            rows: vec![Incoming::new(
                threaded_root("sys-only-root", "sys-only", "weekly", T0, 1),
                Scope::Main,
            )],
            observed_ms: T0 + STEP,
            proof: None,
        }),
    );
    fx.offer(
        &other,
        Observation::Threads {
            threads: vec![record("sys-only", "sys-only-root", T0 + STEP)],
            observed_ms: T0 + STEP,
        },
    );
    let query = shadow::Query::Newest {
        scope: Scope::Main,
        limit: 10,
    };
    let hidden = Excluded {
        thread_ids: ["sys-only".to_owned()].into(),
        root_message_ids: ["sys-only-root".to_owned()].into(),
    };
    for (set, has_threads) in [(&Excluded::default(), true), (&hidden, false)] {
        let view = fx
            .cache
            .shadow_view(&other, &query, set)
            .served()
            .expect("served");
        assert_eq!(view.has_threads, has_threads);
        assert_eq!(
            view.rows
                .iter()
                .map(|row| row.message.id.0.clone())
                .collect::<Vec<_>>(),
            ["sys-only-root"],
            "the rows weren't raw"
        );
    }
}

#[test]
fn a_blocked_scopes_title_candidate_goes_and_the_rest_stand() {
    // `#3470`: candidates aren't Main's alone, and they're roots alone.
    // Blocking Main used to refuse the whole read, and a doubted thread's
    // row classed its thread all the same, so each row now answers for its
    // own home. A reply discussing the title can't class anything by its
    // text, so it shouldn't come back in full on every resolve either.
    let fx = Fixture::new("cache-title-candidates-blocked");
    let title = crate::system_threads::glossary_definition_title("2026-12-21");
    fx.list(
        vec![threaded_root("weekly-root", "weekly", &title, T0, 1)],
        T0 + STEP,
        None,
    );
    fx.list_scope(
        Scope::Thread("weekly".to_owned()),
        vec![
            threaded_root("thread-root", "weekly", &title, T0 + STEP, 1),
            reply(
                "weekly-answer",
                "weekly",
                &format!("about {title}, at some length"),
                T0 + 2 * STEP,
            ),
            reply("weekly-quote", "weekly", &title, T0 + 3 * STEP),
        ],
        T0 + STEP,
        None,
    );
    // A threadless root is a root for this read, and a plain top-level
    // message discussing the title is a candidate and nothing more.
    fx.list(
        vec![
            message("bare-root", "bridge", &title, T0 + 4 * STEP),
            message("plain", "ann", &format!("about {title}"), T0 + 5 * STEP),
        ],
        T0 + 6 * STEP,
        None,
    );
    let candidates = || {
        fx.cache
            .definition_title_candidates(&fx.chan)
            .served()
            .expect("served")
            .into_iter()
            .map(|row| row.message.id.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        candidates(),
        ["weekly-root", "thread-root", "bare-root", "plain"],
        "a reply came back as a title candidate"
    );
    fx.cache
        .block_scope(&fx.chan, &Scope::Thread("weekly".to_owned()));
    assert_eq!(
        candidates(),
        ["weekly-root", "bare-root", "plain"],
        "a doubted thread's row stood"
    );
    fx.cache
        .unblock(&fx.chan, Some(&Scope::Thread("weekly".to_owned())));
    fx.cache.block_scope(&fx.chan, &Scope::Main);
    assert_eq!(
        candidates(),
        ["thread-root"],
        "Main in doubt discarded a row nobody doubted"
    );
}

#[test]
fn held_whole_ids_answers_a_channel_in_one_batch_and_each_row_for_its_own_home() {
    // `#3462`: a glossary snapshot asks whether its sources still link,
    // and the answer is ids alone. A push snippet, a message the file
    // doesn't hold and one another channel holds are all absent, while
    // a row in doubt goes without discarding the rest of the batch.
    let fx = Fixture::new("cache-held-whole-ids");
    fx.list(
        vec![
            message("whole", "ada", "the definition site", T0),
            threaded_root("weekly-root", "weekly", "the weekly thread", T0 + STEP, 1),
        ],
        T0 + STEP,
        None,
    );
    fx.list_scope(
        Scope::Thread("weekly".to_owned()),
        vec![reply(
            "in-thread",
            "weekly",
            "a reply that defines it",
            T0 + 2 * STEP,
        )],
        T0 + 2 * STEP,
        None,
    );
    fx.offer(
        &fx.chan,
        Observation::Push {
            push: Push::Upsert {
                message: Box::new(Incoming::new(
                    message("snippet", "ada", "only a push", T0 + 3 * STEP),
                    Scope::Main,
                )),
                update: false,
                partial: true,
            },
            observed_ms: T0 + 3 * STEP,
        },
    );
    let other = ChanKey::new("p", "C2");
    fx.offer(
        &other,
        Observation::Listing(Listing {
            scope: Scope::Main,
            rows: vec![Incoming::new(
                message("elsewhere", "ada", "another channel's site", T0),
                Scope::Main,
            )],
            observed_ms: T0 + STEP,
            proof: None,
        }),
    );
    // Past one chunk of placeholders, since a glossary's sources can
    // outnumber SQLite's variable limit where a dismissal's ids rarely do.
    let mut wanted = ids(&["whole", "in-thread", "snippet", "elsewhere", "gone"]);
    wanted.extend((0..500).map(|at| format!("missing-{at}")));
    let whole = |chan: &ChanKey| {
        fx.cache
            .held_whole_ids(chan, &wanted)
            .served()
            .expect("served")
            .into_iter()
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        whole(&fx.chan),
        BTreeSet::from(["in-thread".to_owned(), "whole".to_owned()]),
        "a snippet, a missing message or another channel's row linked"
    );
    assert_eq!(
        whole(&other),
        BTreeSet::from(["elsewhere".to_owned()]),
        "the batch answered for the wrong channel"
    );
    fx.cache
        .block_scope(&fx.chan, &Scope::Thread("weekly".to_owned()));
    assert_eq!(
        whole(&fx.chan),
        BTreeSet::from(["whole".to_owned()]),
        "a doubted thread's source stood, or took the batch with it"
    );
    fx.cache
        .unblock(&fx.chan, Some(&Scope::Thread("weekly".to_owned())));
    fx.cache.block_scope(&fx.chan, &Scope::Main);
    assert_eq!(
        whole(&fx.chan),
        BTreeSet::from(["in-thread".to_owned()]),
        "Main in doubt discarded a source nobody doubted"
    );
    fx.cache.unblock(&fx.chan, Some(&Scope::Main));
    // A damaged row loses itself and nothing else. The per-message read
    // came back with no message for this one, while collecting the batch
    // whole let its undecodable thread id fail the channel's query and
    // dangle every source in it.
    rusqlite::Connection::open(fx.path())
        .expect("open")
        .execute(
            "UPDATE message SET thread_id = CAST(x'ff' AS TEXT) \
             WHERE message_id = 'in-thread'",
            [],
        )
        .expect("damage one row");
    assert_eq!(
        whole(&fx.chan),
        BTreeSet::from(["whole".to_owned()]),
        "one undecodable row took its channel with it"
    );
}

#[tokio::test]
async fn a_forum_name_survives_in_the_copy_and_joins_its_root() {
    // `#3470`: the copy didn't keep a forum thread's held name, so without
    // a store the decision died with the provider read that derived it and
    // layout never caught up. This drives a real Discord thread list
    // through `observe::timeline`, replies and all, and reads the evidence
    // back in one snapshot.
    use crate::system_threads::glossary_definition_title;
    use crate::threads::{ThreadSummary, TimelinePage, TimelineRequest, TimelineView};

    let fx = Fixture::new("cache-forum-held-name");
    let forum_title = glossary_definition_title("2026-12-21");
    let rootless_title = glossary_definition_title("2026-12-28");
    let summary = |id: &str, title: &str, root: Option<Message>| ThreadSummary {
        class: None,
        system: None,
        hue: None,
        id: id.to_owned(),
        root,
        title: title.to_owned(),
        reply_count: Some(2),
        reply_count_exact: false,
        updated_at: crate::clock::iso_from_ms(T0 + STEP),
        display_name: None,
        summary: None,
        unread_count: None,
        unread_exact: false,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: None,
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    };
    let page = TimelinePage {
        threads: vec![
            summary(
                "forum",
                &forum_title,
                Some(threaded_root(
                    "forum-root",
                    "forum",
                    "Definition requests for this week go here.",
                    T0,
                    2,
                )),
            ),
            // Discord builds the summary rootless and fills the root only
            // where the lookup answers. This one didn't.
            summary("rootless", &rootless_title, None),
            summary(
                "derived",
                &forum_title,
                Some(threaded_root(
                    "derived-root",
                    "derived",
                    &format!("about it\n> {forum_title}\nmore"),
                    T0,
                    2,
                )),
            ),
        ],
        ..TimelinePage::default()
    };
    let request = TimelineRequest {
        view: TimelineView::Threads,
        ..TimelineRequest::default()
    };
    for observation in super::observe::timeline(
        super::observe::Shape::DiscordNative,
        &request,
        super::observe::TimelineRead::Newest,
        &page,
        T0 + STEP,
    ) {
        fx.offer(&fx.chan, observation);
    }
    // Replies derive records with no name and no count. One mustn't erase
    // the forum name, and the other is what first names the rootless
    // thread's root.
    let mut answer = reply("forum-answer", "forum", "a definition", T0 + 2 * STEP);
    answer.thread.as_mut().expect("thread").root_message_id = Some(mid("forum-root"));
    let mut request_row = reply("rootless-request", "rootless", "what is it?", T0 + 2 * STEP);
    request_row.thread.as_mut().expect("thread").root_message_id = Some(mid("rootless-root"));
    fx.list_scope(
        Scope::Thread("forum".to_owned()),
        vec![answer],
        T0 + 3 * STEP,
        None,
    );
    fx.list_scope(
        Scope::Thread("rootless".to_owned()),
        vec![request_row],
        T0 + 3 * STEP,
        None,
    );
    // A threadless weekly root whose reply the copy holds, and a transcript
    // thread the caller already knows from the store.
    fx.list(
        vec![message(
            "bare-root",
            "bridge",
            &glossary_definition_title("2026-12-14"),
            T0 + STEP,
        )],
        T0 + 3 * STEP,
        None,
    );
    let mut bare_answer = reply("bare-answer", "bare", "a definition", T0 + 2 * STEP);
    bare_answer.thread.as_mut().expect("thread").root_message_id = Some(mid("bare-root"));
    fx.list_scope(
        Scope::Thread("bare".to_owned()),
        vec![bare_answer],
        T0 + 3 * STEP,
        None,
    );
    // A forum thread nobody has answered: the name keeps its record.
    fx.offer(
        &fx.chan,
        Observation::Threads {
            threads: vec![ThreadRecord {
                thread_id: "unanswered".to_owned(),
                root_id: Some(mid("unanswered-root")),
                reply_count: Some(0),
                reply_count_exact: true,
                last_activity_ms: T0,
                held_name: Some(crate::system_threads::glossary_definition_title(
                    "2027-01-04",
                )),
                held_name_observed: true,
            }],
            observed_ms: T0 + 3 * STEP,
        },
    );
    fx.offer(
        &fx.chan,
        Observation::Threads {
            threads: vec![ThreadRecord {
                thread_id: "trace".to_owned(),
                root_id: Some(mid("trace-root")),
                reply_count: Some(4),
                reply_count_exact: false,
                last_activity_ms: T0,
                held_name: None,
                held_name_observed: false,
            }],
            observed_ms: T0 + 3 * STEP,
        },
    );

    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &["trace".to_owned()])
        .served()
        .expect("served");
    assert_eq!(
        evidence
            .held_names
            .iter()
            .map(|(record, root)| (
                record.thread_id.as_str(),
                record.held_name.as_deref(),
                record.root_id.as_ref().map(MessageId::as_str),
                root.as_ref().map(|root| root.message.id.as_str()),
            ))
            .collect::<Vec<_>>(),
        [
            (
                "forum",
                Some(forum_title.as_str()),
                Some("forum-root"),
                Some("forum-root")
            ),
            (
                "rootless",
                Some(rootless_title.as_str()),
                Some("rootless-root"),
                None
            ),
            (
                "unanswered",
                Some("vibe-talk glossary definitions, week of 2027-01-04"),
                Some("unanswered-root"),
                None
            ),
        ],
        "a reply erased a name, a derived title was kept, or a root id was lost with its text"
    );
    assert!(
        evidence
            .candidates
            .iter()
            .any(|row| row.message.id.as_str() == "bare-root"),
        "the threadless root wasn't a candidate"
    );
    assert!(
        !evidence
            .candidates
            .iter()
            .any(|row| row.message.id.as_str() == "forum-answer"),
        "a reply was a candidate"
    );
    assert_eq!(
        evidence.joins,
        [
            ("bare".to_owned(), mid("bare-root")),
            ("derived".to_owned(), mid("derived-root")),
            ("forum".to_owned(), mid("forum-root")),
            ("rootless".to_owned(), mid("rootless-root")),
            ("trace".to_owned(), mid("trace-root")),
            ("unanswered".to_owned(), mid("unanswered-root")),
        ],
        "a candidate, a held name, or a known thread didn't join"
    );
    // The targeted lookups live egress asks for.
    assert_eq!(
        fx.cache
            .thread_by_root(&fx.chan, &mid("forum-root"))
            .served()
            .expect("served")
            .expect("a record")
            .held_name
            .as_deref(),
        Some(forum_title.as_str())
    );
    assert_eq!(
        fx.cache
            .held_root_for_thread(&fx.chan, "forum")
            .served()
            .expect("served")
            .expect("the root row names its thread")
            .message
            .id
            .as_str(),
        "forum-root"
    );
    assert_eq!(
        fx.cache
            .held_name_records(&fx.chan, Some("rootless"))
            .served()
            .expect("served")
            .len(),
        1
    );
    assert!(
        fx.cache
            .held_name_records(&fx.chan, Some("derived"))
            .served()
            .expect("served")
            .is_empty(),
        "a derived title answered as a held name"
    );

    // The root turns up, but only as a snippet a push brought: the name
    // still answers rootless, since a partial text mustn't answer first.
    fx.offer(
        &fx.chan,
        Observation::Push {
            push: Push::Upsert {
                message: Box::new(Incoming::new(
                    threaded_root("rootless-root", "rootless", "requests", T0, 2),
                    Scope::Main,
                )),
                update: false,
                partial: true,
            },
            observed_ms: T0 + 4 * STEP,
        },
    );
    let records = fx
        .cache
        .held_name_records(&fx.chan, Some("rootless"))
        .served()
        .expect("served");
    assert_eq!(records.len(), 1);
    assert!(
        records[0].1.is_none(),
        "a partial root travelled with the name"
    );
    assert_eq!(
        records[0].0.root_id.as_ref().map(MessageId::as_str),
        Some("rootless-root")
    );

    // An explicit pin for the threadless root's thread goes with the root,
    // even where nothing has taught this view the join yet: the record is
    // what names both halves, and the pin read never consulted it.
    let mut view = crate::classification::Classification::empty(&ChannelId("C1".to_owned()));
    view.observe_messages(
        &crate::store::disabled::DisabledStore,
        &[message(
            "bare-root",
            "bridge",
            &glossary_definition_title("2026-12-14"),
            T0 + STEP,
        )],
        true,
    )
    .await
    .expect("the threadless root alone");
    assert!(view.excluded(false).thread_ids.is_empty());
    let explicit = vec![
        ("bare".to_owned(), true, T0 + 9 * STEP),
        ("forum".to_owned(), true, T0 + 8 * STEP),
    ];
    let pinned = fx
        .cache
        .pinned_threads(
            &fx.chan,
            &explicit,
            &view.excluded(false),
            &view.excluded(false),
            10,
            None,
        )
        .served()
        .expect("served");
    assert_eq!(
        pinned
            .rows
            .iter()
            .map(|row| row.thread_id.as_str())
            .collect::<Vec<_>>(),
        ["forum"]
    );
    assert_eq!(pinned.total, 1);
}

/// One trace's class, as Slack's metadata forms it.
fn carried_class(agent: &str) -> crate::transcripts::ThreadClass {
    crate::transcripts::ThreadClass {
        agent: agent.to_owned(),
        team: None,
        day: "2026-12-25".to_owned(),
        source: crate::transcripts::ClassSource::Metadata,
    }
}

/// The same message, carrying `class` in its thread record as an ingested
/// trace row does.
fn classed(mut message: Message, class: crate::transcripts::ThreadClass) -> Message {
    message.thread.as_mut().expect("a threaded row").class = Some(class);
    message
}

/// A thread summary as a Discord thread list carries one, counting
/// `replies` where it counts anything.
fn forum_summary(
    id: &str,
    title: &str,
    root: Option<Message>,
    replies: Option<u64>,
) -> crate::threads::ThreadSummary {
    crate::threads::ThreadSummary {
        class: None,
        system: None,
        hue: None,
        id: id.to_owned(),
        root,
        title: title.to_owned(),
        reply_count: replies,
        reply_count_exact: replies.is_some(),
        updated_at: crate::clock::iso_from_ms(T0 + STEP),
        display_name: None,
        summary: None,
        unread_count: None,
        unread_exact: false,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: None,
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    }
}

/// One Discord thread list, observed at `observed_ms`, through the real
/// observation code. Only a cache test can land a page observed earlier
/// after one observed later, and that's the shape a held name's freshness
/// clock exists for: a read that began first doesn't always finish first.
fn offer_summaries(
    fx: &Fixture,
    summaries: Vec<crate::threads::ThreadSummary>,
    partial: Vec<MessageId>,
    observed_ms: i64,
) {
    let page = crate::threads::TimelinePage {
        threads: summaries,
        partial,
        ..crate::threads::TimelinePage::default()
    };
    let request = crate::threads::TimelineRequest {
        view: crate::threads::TimelineView::Threads,
        limit: 50,
        ..crate::threads::TimelineRequest::default()
    };
    for observation in super::observe::timeline(
        super::observe::Shape::DiscordNative,
        &request,
        super::observe::TimelineRead::Newest,
        &page,
        observed_ms,
    ) {
        fx.offer(&fx.chan, observation);
    }
}

/// What the copy alone classes, with no store to remember any of it. The
/// order is the resolver's — joins, held names, candidates, carried
/// classes, joins again — while the integration tests are what prove the
/// resolver itself keeps it.
async fn classification_from_copy(fx: &Fixture) -> crate::classification::Classification {
    let store = crate::store::disabled::DisabledStore;
    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("served");
    let mut view = crate::classification::Classification::empty(&ChannelId("C1".to_owned()));
    view.observe_thread_roots(&store, &evidence.joins, true)
        .await
        .expect("joins");
    let summaries: Vec<_> = evidence
        .held_names
        .iter()
        .map(|(record, root)| {
            forum_summary(
                &record.thread_id,
                record.held_name.as_deref().expect("a held name"),
                root.as_ref().map(|root| root.message.clone()),
                record.reply_count,
            )
        })
        .collect();
    view.observe_summaries(&store, &summaries, true)
        .await
        .expect("held names");
    view.observe_messages(
        &store,
        &evidence
            .candidates
            .iter()
            .map(|row| row.message.clone())
            .collect::<Vec<_>>(),
        true,
    )
    .await
    .expect("candidates");
    view.observe_transcripts(
        &store,
        &evidence
            .transcripts
            .iter()
            .map(|carried| (carried.thread_id.clone(), carried.class.clone()))
            .collect::<Vec<_>>(),
        true,
    )
    .await
    .expect("carried classes");
    view.observe_thread_roots(&store, &evidence.joins, true)
        .await
        .expect("joins again");
    view
}

/// The held name and its clock, straight from the file, since no read
/// answers the clock and the tests below are about exactly that column.
fn held_name_and_clock(fx: &Fixture, thread: &str) -> (Option<String>, Option<i64>) {
    let record = fx
        .cache
        .thread(&fx.chan, thread)
        .served()
        .expect("served")
        .expect("a record stands");
    let clock = sql_count(
        &fx.cache,
        &format!("SELECT COALESCE(held_name_ms, -1) FROM thread WHERE thread_id = '{thread}'"),
    );
    (record.held_name, (clock >= 0).then_some(clock))
}

#[tokio::test]
async fn a_trace_the_copy_carries_classes_before_anybody_records_it() {
    // `#3470`, the delta review's first blocker. The class rode in each
    // row's `extra` all along and nothing indexed it, so a trace nobody
    // had recorded yet classed only on a read that happened to meet one of
    // its rows, after that read's counts had been made. The root's text
    // isn't the fixed title here on purpose: a title candidate would class
    // it whatever the index did, and a root somebody edited after the
    // bridge posted it is a real shape rather than a trick.
    let fx = Fixture::new("cache-carried-transcript");
    let class = carried_class("liaison");
    fx.list(
        vec![
            threaded_root("ordinary-root", "ordinary", "ordinary work", T0, 1),
            classed(
                threaded_root(
                    "trace-root",
                    "trace",
                    "liaison's day, renamed",
                    T0 + STEP,
                    25,
                ),
                class.clone(),
            ),
            // Nobody has answered this one, so its row has no thread column
            // and no thread record. Its own `extra` is the only thing that
            // names either half.
            classed(
                threaded_root(
                    "unanswered-root",
                    "unanswered",
                    "a fresh day, renamed too",
                    T0 + 2 * STEP,
                    0,
                ),
                carried_class("coordx"),
            ),
            // A trace root with no class anywhere: a Discord or bridge
            // root, or a Slack row a newer classless copy overwrote. The
            // long root beside it is the control, since discussing the
            // title isn't wearing it.
            threaded_root(
                "classless-root",
                "classless",
                "coordx main session trace, 2026-12-25 ET",
                T0 + 3 * STEP,
                1,
            ),
            threaded_root(
                "long-root",
                "long",
                "about coordx main session trace, 2026-12-25 ET\nand why it hides",
                T0 + 4 * STEP,
                1,
            ),
        ],
        T0 + 5 * STEP,
        None,
    );
    let entries: Vec<Message> = (0..25_i64)
        .map(|n| {
            let mut entry = reply(
                &format!("trace-entry-{n}"),
                "trace",
                &format!("thinking {n}"),
                T0 + STEP + n,
            );
            entry.thread.as_mut().expect("thread").root_message_id = Some(mid("trace-root"));
            classed(entry, class.clone())
        })
        .collect();
    fx.list_scope(
        Scope::Thread("trace".to_owned()),
        entries,
        T0 + 5 * STEP,
        None,
    );
    // A trace the copy holds only as push snippets. A text no read has
    // proven whole shouldn't class its thread, here as everywhere else.
    for (message, home) in [
        (
            classed(
                threaded_root(
                    "partial-root",
                    "partial",
                    "a snippet of a day",
                    T0 + STEP,
                    1,
                ),
                carried_class("snippet"),
            ),
            Scope::Main,
        ),
        (
            classed(
                reply("partial-entry", "partial", "thinking", T0 + STEP + 1),
                carried_class("snippet"),
            ),
            Scope::Thread("partial".to_owned()),
        ),
    ] {
        fx.offer(
            &fx.chan,
            Observation::Push {
                push: Push::Upsert {
                    message: Box::new(Incoming::new(message, home)),
                    update: false,
                    partial: true,
                },
                observed_ms: T0 + 5 * STEP,
            },
        );
    }
    assert_eq!(
        sql_count(
            &fx.cache,
            "SELECT COUNT(*) FROM message WHERE message_id = 'unanswered-root' AND thread_id IS NULL",
        ),
        1,
        "the fixture's unanswered root gained a thread column"
    );

    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("served");
    let threads: Vec<&str> = evidence
        .transcripts
        .iter()
        .map(|carried| carried.thread_id.as_str())
        .collect();
    assert_eq!(
        threads,
        ["trace", "trace", "unanswered"],
        "twenty-five entries didn't collapse, a snippet taught, or the unanswered root stayed invisible: {:?}",
        evidence.transcripts
    );
    // Two rows for the answered trace rather than one, because its root
    // lives in Main and its entries live in the thread scope, and each has
    // to answer for its own home below.
    assert!(
        evidence
            .transcripts
            .iter()
            .all(|carried| carried.root_id.is_some()),
        "a classed row lost the root it named: {:?}",
        evidence.transcripts
    );
    assert_eq!(
        evidence.transcripts[2].root_id,
        Some(mid("unanswered-root")),
        "the unanswered root didn't name itself"
    );
    let candidates: Vec<&str> = evidence
        .candidates
        .iter()
        .map(|row| row.message.id.as_str())
        .collect();
    assert!(
        candidates.contains(&"classless-root") && candidates.contains(&"long-root"),
        "a classless trace title wasn't a candidate: {candidates:?}"
    );
    assert!(
        !candidates.contains(&"trace-root"),
        "the renamed root was a candidate, so this doesn't prove the index: {candidates:?}"
    );
    for join in [
        ("trace".to_owned(), mid("trace-root")),
        ("unanswered".to_owned(), mid("unanswered-root")),
        ("classless".to_owned(), mid("classless-root")),
    ] {
        assert!(
            evidence.joins.contains(&join),
            "{join:?} didn't join: {:?}",
            evidence.joins
        );
    }
    let view = classification_from_copy(&fx).await;
    for thread in ["trace", "unanswered", "classless"] {
        assert!(view.is_transcript(thread), "{thread} didn't class");
    }
    assert!(
        view.excluded(true).contains_root("unanswered-root"),
        "the unanswered root didn't leave with its thread, so layout would keep it standing"
    );
    for thread in ["partial", "long", "ordinary"] {
        assert!(
            !view.is_transcript(thread) && !view.is_system(thread),
            "{thread} classed on evidence that shouldn't teach"
        );
    }

    // A blocked thread scope takes the entries that live there and leaves
    // the Main root nobody doubted, which only works because the two
    // arrived apart. The join stands (`#3468`), as a held name does: it's
    // the record that places a root Main still serves, and it hands out
    // no entry of the thread.
    fx.cache
        .block_scope(&fx.chan, &Scope::Thread("trace".to_owned()));
    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("served");
    assert_eq!(
        evidence
            .transcripts
            .iter()
            .filter(|carried| carried.thread_id == "trace")
            .count(),
        1,
        "a doubted thread took its Main root with it, or kept its entries"
    );
    assert!(
        evidence
            .joins
            .contains(&("trace".to_owned(), mid("trace-root"))),
        "a blocked thread lost the join that places its Main root: {:?}",
        evidence.joins
    );
    assert!(classification_from_copy(&fx).await.is_transcript("trace"));
    fx.cache
        .unblock(&fx.chan, Some(&Scope::Thread("trace".to_owned())));

    // The other way round: Main in doubt leaves the entries, so the trace
    // still classes from the scope nobody questioned.
    fx.cache.block_scope(&fx.chan, &Scope::Main);
    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("served");
    assert_eq!(
        evidence
            .transcripts
            .iter()
            .map(|carried| carried.thread_id.as_str())
            .collect::<Vec<_>>(),
        ["trace"],
        "Main in doubt discarded entries nobody doubted, or kept a Main root"
    );
    assert!(classification_from_copy(&fx).await.is_transcript("trace"));
}

#[tokio::test]
async fn a_carried_class_nobody_can_read_costs_its_row_rather_than_the_channel() {
    // The writer only ever serialises its own typed record, so these are
    // corruption rather than a provider shape — but a resolve that failed
    // on one row's evidence would take the whole channel away, and that's
    // the worse answer. A class that does parse keeps standing even where
    // the root beside it isn't text, since only the direct join is missing
    // then.
    let fx = Fixture::new("cache-carried-corrupt");
    fx.list(
        vec![
            classed(
                threaded_root("sound-root", "sound", "a renamed day", T0, 1),
                carried_class("liaison"),
            ),
            threaded_root("number-root", "number", "ordinary", T0 + STEP, 1),
            threaded_root("broken-root", "broken", "ordinary too", T0 + 2 * STEP, 1),
            threaded_root(
                "rootless-root",
                "rootless",
                "and ordinary",
                T0 + 3 * STEP,
                1,
            ),
        ],
        T0 + 4 * STEP,
        None,
    );
    let class = serde_json::to_string(&carried_class("coordx")).expect("a class is JSON");
    rusqlite::Connection::open(fx.path())
        .expect("open")
        .execute_batch(&format!(
            "UPDATE message SET extra = '{{\"thread\":{{\"id\":\"number\",\"class\":123}}}}'
              WHERE message_id = 'number-root';
             UPDATE message SET extra = '{{\"thread\":{{\"id\":\"broken\",\"class\":\"not a class\"}}}}'
              WHERE message_id = 'broken-root';
             UPDATE message SET extra = '{{\"thread\":{{\"id\":\"rootless\",\"class\":{class},\"root_message_id\":123}}}}', is_root = 0
              WHERE message_id = 'rootless-root';"
        ))
        .expect("tamper with the evidence");

    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("one bad row refused the channel's evidence");
    assert_eq!(
        evidence
            .transcripts
            .iter()
            .map(|carried| (
                carried.thread_id.as_str(),
                carried.root_id.as_ref().map(MessageId::as_str)
            ))
            .collect::<Vec<_>>(),
        [("rootless", None), ("sound", Some("sound-root"))],
        "{:?}",
        evidence.transcripts
    );
    let view = classification_from_copy(&fx).await;
    assert!(view.is_transcript("sound") && view.is_transcript("rootless"));
    assert!(!view.is_transcript("number") && !view.is_transcript("broken"));
}

#[tokio::test]
async fn a_classless_reread_doesnt_erase_a_renamed_trace() {
    // `#3470`, the delta-2 major. The writer replaced `extra.thread`
    // whole where the offered copy had one, while `sent_refs` beside it
    // survived a copy that couldn't see them, so a renamed trace re-read
    // through a transport that drops metadata answered no classes and no
    // joins with its record still counting. The title can't rescue this
    // fixture: the root was renamed before the copy ever held it.
    let fx = Fixture::new("cache-classless-reread");
    let class = carried_class("liaison");
    let entry = |id: &str, at: i64| {
        let mut entry = reply(id, "trace", "thinking", at);
        entry.thread.as_mut().expect("thread").root_message_id = Some(mid("trace-root"));
        entry
    };
    fx.list(
        vec![
            threaded_root("ordinary-root", "ordinary", "ordinary work", T0, 1),
            classed(
                threaded_root(
                    "trace-root",
                    "trace",
                    "liaison's day, renamed",
                    T0 + STEP,
                    2,
                ),
                class.clone(),
            ),
            classed(
                threaded_root(
                    "moved-root",
                    "before",
                    "another renamed day",
                    T0 + 2 * STEP,
                    1,
                ),
                carried_class("coordx"),
            ),
        ],
        T0 + 4 * STEP,
        None,
    );
    let mut first = classed(entry("trace-1", T0 + 2 * STEP), class.clone());
    first.sent_refs = vec![crate::transcripts::SentRef {
        thread: "ordinary".to_owned(),
        msg: "ordinary-root".to_owned(),
        ts: "1".to_owned(),
        chars: 10,
    }];
    fx.list_scope(
        Scope::Thread("trace".to_owned()),
        vec![
            first,
            classed(entry("trace-2", T0 + 3 * STEP), class.clone()),
        ],
        T0 + 4 * STEP,
        None,
    );

    // A newer read through a transport that drops metadata: the root
    // first, then every entry, which is the order that used to strip the
    // evidence a row at a time until none was left.
    fx.list(
        vec![
            threaded_root(
                "trace-root",
                "trace",
                "liaison's day, renamed",
                T0 + STEP,
                2,
            ),
            // The same message under another thread's record. A class
            // belongs to its thread, so this one mustn't travel.
            threaded_root(
                "moved-root",
                "after",
                "another renamed day",
                T0 + 2 * STEP,
                1,
            ),
        ],
        T0 + 10 * STEP,
        None,
    );
    fx.list_scope(
        Scope::Thread("trace".to_owned()),
        vec![
            entry("trace-1", T0 + 2 * STEP),
            entry("trace-2", T0 + 3 * STEP),
        ],
        T0 + 11 * STEP,
        None,
    );

    for id in ["trace-root", "trace-1", "trace-2"] {
        let held = held(&fx, id).expect("the copy holds the row");
        assert_eq!(
            held.message
                .thread
                .as_ref()
                .and_then(|thread| thread.class.clone()),
            Some(class.clone()),
            "{id} lost its class to a classless copy"
        );
    }
    assert_eq!(
        held(&fx, "trace-1").expect("entry").message.sent_refs.len(),
        1,
        "the class survived where its neighbour didn't"
    );
    assert!(
        held(&fx, "moved-root")
            .expect("root")
            .message
            .thread
            .as_ref()
            .is_some_and(|thread| thread.id == "after" && thread.class.is_none()),
        "a class travelled to another thread"
    );
    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("served");
    assert!(
        evidence
            .transcripts
            .iter()
            .any(|carried| carried.thread_id == "trace"),
        "the evidence lost the trace: {:?}",
        evidence.transcripts
    );
    assert!(
        evidence
            .joins
            .contains(&("trace".to_owned(), mid("trace-root"))),
        "{:?}",
        evidence.joins
    );
    let view = classification_from_copy(&fx).await;
    assert!(view.is_transcript("trace"));
    assert!(!view.is_transcript("after") && !view.is_transcript("ordinary"));
    assert!(view.excluded(true).covers(None, "trace-root"));
}

#[tokio::test]
async fn a_forum_trace_name_reaches_the_evidence_with_its_root() {
    // `#3470`. Held-name evidence searched only the weekly phrase, so the
    // copy held a forum trace's title and nobody asked it for that. The
    // veto and the derived-title control stand beside it, since widening
    // the question is only right while the guard still decides the answer.
    let fx = Fixture::new("cache-forum-trace-name");
    let weekly = crate::system_threads::glossary_definition_title("2026-12-21");
    let trace = "coordx main session trace, 2026-12-25 ET";
    offer_summaries(
        &fx,
        vec![
            forum_summary(
                "trace",
                trace,
                Some(threaded_root(
                    "trace-root",
                    "trace",
                    "first trace entry",
                    T0,
                    1,
                )),
                Some(1),
            ),
            forum_summary(
                "both",
                &weekly,
                Some(threaded_root("both-root", "both", trace, T0 + STEP, 1)),
                Some(1),
            ),
            forum_summary(
                "talk",
                trace,
                Some(threaded_root(
                    "talk-root",
                    "talk",
                    &format!("{trace}\nand why traces leak"),
                    T0 + 2 * STEP,
                    1,
                )),
                Some(1),
            ),
        ],
        Vec::new(),
        T0 + 10 * STEP,
    );

    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("served");
    assert_eq!(
        evidence
            .held_names
            .iter()
            .map(|(record, root)| (
                record.thread_id.as_str(),
                record.held_name.as_deref(),
                root.as_ref().map(|root| root.message.id.as_str())
            ))
            .collect::<Vec<_>>(),
        [
            ("both", Some(weekly.as_str()), Some("both-root")),
            ("trace", Some(trace), Some("trace-root")),
        ],
        "the trace name didn't arrive, or a derived one did"
    );
    let view = classification_from_copy(&fx).await;
    assert!(view.is_transcript("trace"));
    assert!(view.is_system("both") && !view.is_transcript("both"));
    assert!(!view.is_transcript("talk") && !view.is_system("talk"));
}

#[tokio::test]
async fn two_records_naming_one_long_root_both_get_it() {
    // `#3470` delta review, a plain bug whatever the data looks like. The
    // held-name read took each root out of its map as it handed it over, so
    // the second of two records naming one root got a rootless summary —
    // and a rootless summary's name stands on its own, which classed a
    // conversation the first record had correctly refused. No consistent
    // provider writes duplicate records, and the fix doesn't depend on one
    // doing so.
    let fx = Fixture::new("cache-duplicate-records");
    let weekly = crate::system_threads::glossary_definition_title("2026-12-21");
    fx.list(
        vec![message(
            "long-root",
            "bridge",
            &format!("about it\n> {weekly}\nmore text"),
            T0,
        )],
        T0 + STEP,
        None,
    );
    offer_summaries(
        &fx,
        vec![
            forum_summary("aaa", &weekly, None, Some(2)),
            forum_summary("zzz", &weekly, None, Some(2)),
        ],
        Vec::new(),
        T0 + STEP,
    );
    for thread in ["aaa", "zzz"] {
        let mut answer = reply(&format!("{thread}-answer"), thread, "a reply", T0 + STEP);
        answer.thread.as_mut().expect("thread").root_message_id = Some(mid("long-root"));
        fx.list_scope(
            Scope::Thread(thread.to_owned()),
            vec![answer],
            T0 + 2 * STEP,
            None,
        );
    }

    let evidence = fx
        .cache
        .classification_evidence(&fx.chan, &[])
        .served()
        .expect("served");
    assert_eq!(
        evidence
            .held_names
            .iter()
            .map(|(record, root)| (
                record.thread_id.as_str(),
                root.as_ref().map(|root| root.message.id.as_str())
            ))
            .collect::<Vec<_>>(),
        [("aaa", Some("long-root")), ("zzz", Some("long-root"))],
        "one record took the root the other needed"
    );
    let view = classification_from_copy(&fx).await;
    assert!(
        !view.is_system("aaa") && !view.is_system("zzz"),
        "a long root discussing the title classed a conversation"
    );
}

#[tokio::test]
async fn a_held_name_clears_and_an_older_page_cant_put_it_back() {
    // `#3470` delta review. Renaming a forum thread to a title its root
    // explains used to leave the weekly name standing, because the summary
    // could only say nothing, and any different name could write whatever
    // the count's clock said. Without a store that's permanent: the
    // decision is supposed to follow the copy's evidence, and the copy
    // couldn't be told the name had gone. A recorded system row in a store
    // stays sticky by design, which is why the visibility half of this is
    // store-less.
    let fx = Fixture::new("cache-held-name-clears");
    let weekly = crate::system_threads::glossary_definition_title("2026-12-21");
    let root = || threaded_root("forum-root", "forum", "what does gate mean?", T0, 2);
    let forum =
        |title: &str, replies: Option<u64>| forum_summary("forum", title, Some(root()), replies);

    offer_summaries(
        &fx,
        vec![forum(&weekly, Some(2))],
        Vec::new(),
        T0 + 10 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (Some(weekly.clone()), Some(T0 + 10 * STEP))
    );
    assert!(classification_from_copy(&fx).await.is_system("forum"));

    // Nothing that didn't look at the name may move it. A reply derives a
    // record with no count and no answer, a blank title hasn't said
    // whether the provider is holding a name, and a root held only as a
    // snippet can't reliably explain a title or fail to.
    let mut answer = reply("forum-answer", "forum", "a definition", T0 + STEP);
    answer.thread.as_mut().expect("thread").root_message_id = Some(mid("forum-root"));
    fx.list_scope(
        Scope::Thread("forum".to_owned()),
        vec![answer],
        T0 + 11 * STEP,
        None,
    );
    offer_summaries(&fx, vec![forum("   ", Some(2))], Vec::new(), T0 + 12 * STEP);
    offer_summaries(
        &fx,
        vec![forum("what does gate mean?", Some(2))],
        vec![mid("forum-root")],
        T0 + 13 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (Some(weekly.clone()), Some(T0 + 10 * STEP)),
        "a reply, a blank title or a snippet moved a name none of them observed"
    );

    // The rename itself. The root explains this title whole, which proves
    // no name stands apart from it, and the thread reads ordinary again.
    offer_summaries(
        &fx,
        vec![forum("what does gate mean?", Some(2))],
        Vec::new(),
        T0 + 14 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (None, Some(T0 + 14 * STEP)),
        "a summary proving there's no held name didn't clear one"
    );
    assert!(
        !classification_from_copy(&fx).await.is_system("forum"),
        "a renamed forum thread stayed hidden without a store"
    );

    // A page observed before the rename lands after it. It carries the
    // weekly name, and it's exactly the read that mustn't win.
    offer_summaries(
        &fx,
        vec![forum(&weekly, Some(2))],
        Vec::new(),
        T0 + 11 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (None, Some(T0 + 14 * STEP)),
        "an older page restored a name somebody had renamed away"
    );
    assert!(!classification_from_copy(&fx).await.is_system("forum"));

    // Renamed to an ordinary held name instead, and then the same older
    // page again: the name the provider holds now is the one that stands.
    offer_summaries(
        &fx,
        vec![forum("Weekly planning", Some(2))],
        Vec::new(),
        T0 + 15 * STEP,
    );
    offer_summaries(
        &fx,
        vec![forum(&weekly, Some(2))],
        Vec::new(),
        T0 + 12 * STEP,
    );
    let mut another = reply("forum-answer-2", "forum", "more", T0 + 2 * STEP);
    another.thread.as_mut().expect("thread").root_message_id = Some(mid("forum-root"));
    fx.list_scope(
        Scope::Thread("forum".to_owned()),
        vec![another],
        T0 + 16 * STEP,
        None,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (Some("Weekly planning".to_owned()), Some(T0 + 15 * STEP)),
        "an older page or a reply took the ordinary name away"
    );
    assert!(!classification_from_copy(&fx).await.is_system("forum"));
}

#[tokio::test]
async fn a_held_names_clock_moves_on_every_answer_and_only_on_answers() {
    // The clock is the name's own because the count's couldn't do this
    // work, and two shapes say why. A summary repeating the name already
    // held still has to move it, or a page observed between the two could
    // land afterwards with a different name and win. A summary counting
    // nothing has to move it too, where `verified_ms` stands still — while
    // a root row carrying a count advances `verified_ms` without saying
    // anything about the name at all.
    let fx = Fixture::new("cache-held-name-clock");
    let weekly = crate::system_threads::glossary_definition_title("2026-12-21");
    let root = || threaded_root("forum-root", "forum", "what does gate mean?", T0, 2);
    let forum =
        |title: &str, replies: Option<u64>| forum_summary("forum", title, Some(root()), replies);

    offer_summaries(
        &fx,
        vec![forum("Weekly planning", Some(2))],
        Vec::new(),
        T0 + 10 * STEP,
    );
    // The same name again, much later, and then a page observed between
    // the two. Skipping the same-name write is what would let it win.
    offer_summaries(
        &fx,
        vec![forum("Weekly planning", Some(2))],
        Vec::new(),
        T0 + 20 * STEP,
    );
    offer_summaries(
        &fx,
        vec![forum(&weekly, Some(2))],
        Vec::new(),
        T0 + 15 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (Some("Weekly planning".to_owned()), Some(T0 + 20 * STEP)),
        "a repeated name didn't advance its clock, so an intermediate page won"
    );

    // The later call at one instant stands, as it does for the count.
    offer_summaries(
        &fx,
        vec![forum("Planning, again", Some(2))],
        Vec::new(),
        T0 + 20 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (Some("Planning, again".to_owned()), Some(T0 + 20 * STEP)),
        "a rename observed at the same instant didn't stand"
    );

    // A count arrives on a root row, which moves the count's clock and
    // says nothing about the name. A name observed before that row but
    // after the last answer still has to land, and it wouldn't if the two
    // shared a clock.
    fx.list(vec![root()], T0 + 30 * STEP, None);
    assert_eq!(
        sql_count(
            &fx.cache,
            "SELECT verified_ms FROM thread WHERE thread_id = 'forum'"
        ),
        T0 + 30 * STEP,
        "the fixture's root row didn't move the count's clock"
    );
    offer_summaries(
        &fx,
        vec![forum("Renamed meanwhile", None)],
        Vec::new(),
        T0 + 25 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (Some("Renamed meanwhile".to_owned()), Some(T0 + 25 * STEP)),
        "a count's clock refused a name, or a summary counting nothing couldn't move one"
    );
    offer_summaries(
        &fx,
        vec![forum(&weekly, Some(2))],
        Vec::new(),
        T0 + 22 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (Some("Renamed meanwhile".to_owned()), Some(T0 + 25 * STEP)),
        "an older page won after a summary counting nothing answered"
    );
}

#[tokio::test]
async fn an_unanswered_forum_thread_renamed_to_its_root_clears_without_counting_clocks() {
    // The clearing observation is counted at no replies with no name, which
    // is the record the writer used to filter out before it ever saw one.
    // It has to reach a record that stands, and the clock an ordinary
    // unanswered summary leaves mustn't inflate the channel's thread
    // totals, since that record isn't a thread yet.
    let fx = Fixture::new("cache-held-name-unanswered");
    let weekly = crate::system_threads::glossary_definition_title("2026-12-21");
    let rootless_weekly = crate::system_threads::glossary_definition_title("2026-12-28");
    offer_summaries(
        &fx,
        vec![
            forum_summary(
                "unanswered",
                &weekly,
                Some(threaded_root(
                    "unanswered-root",
                    "unanswered",
                    "ask here",
                    T0,
                    0,
                )),
                Some(0),
            ),
            // Discord withheld this one's root, so the name is all the
            // record has until a later read brings the root with it.
            forum_summary("rootless", &rootless_weekly, None, Some(0)),
            // An ordinary unanswered thread whose root explains its title:
            // no thread yet, and only a name clock should stand for it.
            forum_summary(
                "ordinary",
                "plan here",
                Some(threaded_root(
                    "ordinary-root",
                    "ordinary",
                    "plan here",
                    T0,
                    0,
                )),
                Some(0),
            ),
        ],
        Vec::new(),
        T0 + 10 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "ordinary"),
        (None, Some(T0 + 10 * STEP)),
        "a clearing summary left no clock where no record stood"
    );
    assert_eq!(
        fx.cache
            .thread_totals(&fx.chan, &Excluded::default())
            .served()
            .expect("served")
            .0,
        2,
        "the clock record counted beside the two named threads"
    );
    let view = classification_from_copy(&fx).await;
    assert!(view.is_system("unanswered") && view.is_system("rootless"));

    offer_summaries(
        &fx,
        vec![
            forum_summary(
                "unanswered",
                "ask here",
                Some(threaded_root(
                    "unanswered-root",
                    "unanswered",
                    "ask here",
                    T0,
                    0,
                )),
                Some(0),
            ),
            forum_summary(
                "rootless",
                "requests go here",
                Some(threaded_root(
                    "rootless-root",
                    "rootless",
                    "requests go here",
                    T0,
                    0,
                )),
                Some(0),
            ),
        ],
        Vec::new(),
        T0 + 14 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "unanswered"),
        (None, Some(T0 + 14 * STEP)),
        "an unanswered forum thread couldn't be renamed away"
    );
    assert_eq!(
        held_name_and_clock(&fx, "rootless"),
        (None, Some(T0 + 14 * STEP))
    );
    assert_eq!(
        fx.cache
            .thread(&fx.chan, "rootless")
            .served()
            .expect("served")
            .expect("the record stands")
            .root_id,
        Some(mid("rootless-root")),
        "the read that first brought the root didn't name it"
    );
    let view = classification_from_copy(&fx).await;
    assert!(
        !view.is_system("unanswered") && !view.is_system("rootless"),
        "a renamed unanswered thread stayed hidden without a store"
    );

    // And the older page that named both of them weekly, landing last.
    offer_summaries(
        &fx,
        vec![forum_summary(
            "unanswered",
            &weekly,
            Some(threaded_root(
                "unanswered-root",
                "unanswered",
                "ask here",
                T0,
                0,
            )),
            Some(0),
        )],
        Vec::new(),
        T0 + 11 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "unanswered"),
        (None, Some(T0 + 14 * STEP))
    );
    assert_eq!(
        held_name_and_clock(&fx, "ordinary"),
        (None, Some(T0 + 10 * STEP)),
        "the ordinary clock moved without an observation of its own"
    );
    assert_eq!(
        fx.cache
            .thread_totals(&fx.chan, &Excluded::default())
            .served()
            .expect("served")
            .0,
        0,
        "cleared unanswered threads went on counting"
    );
}

#[tokio::test]
async fn a_clearing_read_that_finds_no_record_still_leaves_its_clock() {
    // `#3470`, the delta-2 major. Two reads that began either side of a
    // rename are enough, and a fresh copy is the ordinary way to have no
    // record: the newer clearing read landed first and left nothing, so
    // the older page created the weekly name afterwards. Each shape gets a
    // copy of its own, since a shared one could pass through a clock an
    // earlier shape left.
    let weekly = crate::system_threads::glossary_definition_title("2026-12-21");
    let cleared = |replies| {
        forum_summary(
            "forum",
            "what does gate mean?",
            Some(threaded_root(
                "froot",
                "forum",
                "what does gate mean?",
                T0,
                0,
            )),
            replies,
        )
    };
    let stale = |replies| {
        forum_summary(
            "forum",
            &weekly,
            Some(threaded_root(
                "froot",
                "forum",
                "what does gate mean?",
                T0,
                0,
            )),
            replies,
        )
    };
    let totals = |fx: &Fixture| {
        fx.cache
            .thread_totals(&fx.chan, &Excluded::default())
            .served()
            .expect("served")
            .0
    };

    // Unanswered, the shape that left no clock at all. A blank title
    // beside it answers nothing and still creates nothing.
    let fx = Fixture::new("cache-clock-clear-first");
    offer_summaries(
        &fx,
        vec![
            cleared(Some(0)),
            forum_summary(
                "blank",
                "   ",
                Some(threaded_root("broot", "blank", "plan here", T0, 0)),
                Some(0),
            ),
        ],
        Vec::new(),
        T0 + 20 * STEP,
    );
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (None, Some(T0 + 20 * STEP)),
        "the clearing read left no clock"
    );
    assert!(
        fx.cache
            .thread(&fx.chan, "blank")
            .served()
            .expect("served")
            .is_none(),
        "silence about a name invented a record"
    );
    assert_eq!(totals(&fx), 0, "a clock inflated the totals");
    assert_eq!(
        fx.cache
            .thread_unlisted(&fx.chan, &Excluded::default())
            .served()
            .expect("served"),
        (0, 0),
        "a clock made the list say it was missing a thread"
    );
    let view = fx
        .cache
        .shadow_view(
            &fx.chan,
            &shadow::Query::Newest {
                scope: Scope::Main,
                limit: 10,
            },
            &Excluded::default(),
        )
        .served()
        .expect("served");
    assert!(!view.has_threads, "a clock said the channel has threads");
    offer_summaries(&fx, vec![stale(Some(0))], Vec::new(), T0 + 10 * STEP);
    assert_eq!(
        held_name_and_clock(&fx, "forum"),
        (None, Some(T0 + 20 * STEP)),
        "the older page created the weekly name"
    );
    assert!(!classification_from_copy(&fx).await.is_system("forum"));
    assert_eq!(totals(&fx), 0);

    // The reply-derived shape: the clearing read goes first, a reply the
    // copy holds derives the record without saying anything about the
    // name, and only then does the older weekly page land. The reply also
    // makes it a thread a count may describe, whatever count the clearing
    // read left behind, and a thread the list has to carry for the same
    // reason: before the clock record existed the reply-derived record
    // arrived with no count and listed, so a live reply beside a clearing
    // summary shouldn't leave the list disagreeing with its own total
    // while a refresh is scheduled, rate-limited or failing. A held reply
    // that names no root gets the same answer, which is why the rescue
    // stands in the reader's predicate rather than in the writer.
    for (tag, root) in [("named-root", Some(mid("froot"))), ("no-root", None)] {
        let fx = Fixture::new(&format!("cache-clock-reply-derived-{tag}"));
        offer_summaries(&fx, vec![cleared(Some(0))], Vec::new(), T0 + 20 * STEP);
        let mut answer = reply("f-1", "forum", "first answer", T0 + STEP);
        answer.thread.as_mut().expect("thread").root_message_id = root;
        fx.list_scope(
            Scope::Thread("forum".to_owned()),
            vec![answer],
            T0 + 21 * STEP,
            None,
        );
        assert_eq!(
            held_name_and_clock(&fx, "forum"),
            (None, Some(T0 + 20 * STEP)),
            "{tag}: a reply moved the name's clock"
        );
        assert_eq!(
            totals(&fx),
            1,
            "{tag}: a thread with a held reply didn't count"
        );
        let list = fx
            .cache
            .thread_list(&fx.chan, 10, &Excluded::default())
            .served()
            .expect("served");
        assert_eq!(
            list.threads
                .iter()
                .map(|(record, _)| record.thread_id.as_str())
                .collect::<Vec<_>>(),
            ["forum"],
            "{tag}: the thread counted without listing"
        );
        assert!(!list.has_more, "{tag}");
        assert_eq!(
            fx.cache
                .thread_unlisted(&fx.chan, &Excluded::default())
                .served()
                .expect("served"),
            (0, 0),
            "{tag}: the list said it was missing a thread it carries"
        );
        offer_summaries(&fx, vec![stale(Some(0))], Vec::new(), T0 + 10 * STEP);
        assert_eq!(
            held_name_and_clock(&fx, "forum"),
            (None, Some(T0 + 20 * STEP)),
            "{tag}: the older page won through a reply-derived record"
        );
        assert!(
            !classification_from_copy(&fx).await.is_system("forum"),
            "{tag}"
        );
    }

    // Answered and count-less twins already kept their clock, and they go
    // on counting as the threads they are.
    for (tag, replies) in [("answered", Some(2)), ("countless", None)] {
        let fx = Fixture::new(&format!("cache-clock-clear-{tag}"));
        offer_summaries(&fx, vec![cleared(replies)], Vec::new(), T0 + 20 * STEP);
        offer_summaries(&fx, vec![stale(replies)], Vec::new(), T0 + 10 * STEP);
        assert_eq!(
            held_name_and_clock(&fx, "forum"),
            (None, Some(T0 + 20 * STEP)),
            "{tag}"
        );
        assert!(
            !classification_from_copy(&fx).await.is_system("forum"),
            "{tag}"
        );
        assert_eq!(totals(&fx), 1, "{tag}");
    }
}

#[test]
fn absence_from_a_listing_of_another_scope_only_drops_that_membership() {
    let fx = Fixture::new("cache-membership");
    // A reply also sent to the channel: home is its thread, and it is listed in main too.
    let broadcast = reply("r1", "m1", "also in the channel", T0 + 2 * STEP);
    fx.offer(
        &fx.chan,
        Observation::Listing(Listing {
            scope: Scope::Main,
            rows: vec![
                Incoming::new(m(1), Scope::Main),
                Incoming::new(broadcast, Scope::Thread("m1".to_owned())),
                Incoming::new(m(5), Scope::Main),
            ],
            observed_ms: T0 + 100,
            proof: None,
        }),
    );
    assert_eq!(
        fx.cache
            .memberships(&fx.chan, &mid("r1"))
            .served()
            .expect("served"),
        vec![Scope::Main, Scope::Thread("m1".to_owned())]
    );
    fx.list(
        vec![m(1), m(5)],
        T0 + 200,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    assert!(content(&fx, "r1").is_some(), "not deleted");
    assert_eq!(
        fx.cache
            .memberships(&fx.chan, &mid("r1"))
            .served()
            .expect("served"),
        vec![Scope::Thread("m1".to_owned())]
    );
}

#[test]
fn a_deleted_root_with_replies_leaves_its_replies_in_their_thread() {
    let fx = Fixture::new("cache-root");
    let mut root = m(1);
    root.thread = Some(MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: "m1".to_owned(),
        root_message_id: Some(mid("m1")),
        is_root: true,
        broadcast: false,
        reply_count: Some(2),
        reply_count_exact: true,
        unread_count: None,
        unread_exact: false,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: None,
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    });
    fx.list(vec![root, m(5)], T0 + 100, None);
    fx.list_scope(
        Scope::Thread("m1".to_owned()),
        vec![
            reply("r1", "m1", "one", T0 + STEP + 1),
            reply("r2", "m1", "two", T0 + STEP + 2),
        ],
        T0 + 100,
        None,
    );
    // The provider now answers the root as a tombstone, which the client filters out.
    fx.list(
        vec![m(5)],
        T0 + 200,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    assert_eq!(content(&fx, "m1"), None);
    assert_eq!(fx.ids(&Scope::Thread("m1".to_owned())), ids(&["r1", "r2"]));
    assert!(fx
        .cache
        .thread(&fx.chan, "m1")
        .served()
        .expect("served")
        .is_some());
}

#[test]
fn a_complete_deltas_deletions_remove_ghosts_but_not_what_was_seen_after_it_started() {
    // A bridge supersedes a message's id; the ghost goes by the delta's deleted list.
    let fx = Fixture::new("cache-delta");
    fx.list_scope(Scope::Flat, vec![m(1), m(2)], T0 + 100, None);
    push(&fx, m(3), false, T0 + 300);
    fx.offer(
        &fx.chan,
        Observation::Deleted {
            ids: vec![mid("m1"), mid("m3"), mid("unknown")],
            observed_ms: T0 + 200,
        },
    );
    assert_eq!(content(&fx, "m1"), None, "the ghost is gone");
    assert!(content(&fx, "m2").is_some());
    assert!(
        content(&fx, "m3").is_some(),
        "set by a push after the delta's read started"
    );
    assert!(fx
        .cache
        .tombstoned(&fx.chan, &mid("unknown"))
        .served()
        .expect("served"));
    // ...and an exhaustive Flat listing that lacks a row removes it the same way.
    fx.list_scope(
        Scope::Flat,
        vec![m(3)],
        T0 + 400,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    assert_eq!(content(&fx, "m2"), None);
    // A thread list's record is kept; its count only moves with a newer read.
    fx.offer(
        &fx.chan,
        Observation::Threads {
            threads: vec![ThreadRecord {
                thread_id: "t9".to_owned(),
                root_id: Some(mid("m3")),
                reply_count: Some(4),
                reply_count_exact: true,
                last_activity_ms: T0 + 9,
                held_name: None,
                held_name_observed: false,
            }],
            observed_ms: T0 + 500,
        },
    );
    fx.offer(
        &fx.chan,
        Observation::Threads {
            threads: vec![ThreadRecord {
                thread_id: "t9".to_owned(),
                root_id: None,
                reply_count: Some(1),
                reply_count_exact: true,
                last_activity_ms: T0 + 5,
                held_name: None,
                held_name_observed: false,
            }],
            observed_ms: T0 + 450,
        },
    );
    let record = fx
        .cache
        .thread(&fx.chan, "t9")
        .served()
        .expect("served")
        .expect("kept");
    assert_eq!(
        record.reply_count,
        Some(4),
        "an older read does not lower it"
    );
    assert_eq!(record.root_id, Some(mid("m3")));
    assert_eq!(record.last_activity_ms, T0 + 9);
}

#[test]
fn a_pushed_snippet_never_overwrites_listing_text_and_a_later_listing_replaces_a_partial() {
    let fx = Fixture::new("cache-snippet");
    let full = Message {
        content: "The whole body of a long message about the release".to_owned(),
        ..m(1)
    };
    fx.list(vec![full.clone()], T0 + 100, None);
    let snippet = Message {
        content: "The whole body of a long…".to_owned(),
        ..m(1)
    };
    push(&fx, snippet, true, T0 + 200);
    assert_eq!(content(&fx, "m1"), Some(full.content.clone()));
    // A pushed create of an unknown id is held as partial...
    let unknown = Message {
        content: "The start of".to_owned(),
        ..m(2)
    };
    push(&fx, unknown, false, T0 + 300);
    assert!(held(&fx, "m2").expect("held").content_partial);
    // ...which a listing that started earlier leaves as it is: it may be of a version before an
    // edit the push brought...
    fx.list(vec![m(2)], T0 + 250, None);
    let kept = held(&fx, "m2").expect("held");
    assert!(kept.content_partial);
    assert_eq!(kept.message.content, "The start of");
    // ...and one that started later replaces.
    fx.list(vec![m(2)], T0 + 350, None);
    let replaced = held(&fx, "m2").expect("held");
    assert!(!replaced.content_partial);
    assert_eq!(replaced.message.content, m(2).content);
}

#[test]
fn a_copy_that_cannot_see_reactions_never_erases_held_ones() {
    let fx = Fixture::new("cache-reactions");
    let with = Message {
        reactions: Some(vec![Reaction {
            emoji: "👀".to_owned(),
            custom: false,
            custom_id: None,
            count: 2,
            owner_reacted: false,
        }]),
        ..m(1)
    };
    fx.list(vec![with.clone()], T0 + 100, None);
    push(&fx, m(1), true, T0 + 200);
    assert_eq!(
        held(&fx, "m1").expect("held").message.reactions,
        with.reactions
    );
    // Empty is an answer, and a newer read gives it.
    let none = Message {
        reactions: Some(Vec::new()),
        ..m(1)
    };
    fx.list(vec![none], T0 + 300, None);
    assert_eq!(
        held(&fx, "m1").expect("held").message.reactions,
        Some(Vec::new())
    );
}

#[test]
fn a_copy_that_named_no_mention_never_erases_names_a_read_found() {
    // `#318 slack-mention-names`. A live copy, or one from a path that resolves no names, keeps
    // the names a read found; a copy that names them anew replaces them.
    let fx = Fixture::new("cache-mention-names");
    let ada = |name: &str| {
        vec![crate::model::MentionName {
            id: "U0ADA0001".to_owned(),
            name: name.to_owned(),
        }]
    };
    let named = Message {
        content: "ask <@U0ADA0001>".to_owned(),
        mentions: ada("Ada Lovelace"),
        ..m(1)
    };
    fx.list(vec![named], T0, None);
    let unnamed = Message {
        content: "ask <@U0ADA0001>".to_owned(),
        ..m(1)
    };
    fx.list(vec![unnamed], T0 + 100, None);
    assert_eq!(
        held(&fx, "m1").expect("held").message.mentions,
        ada("Ada Lovelace")
    );
    let renamed = Message {
        content: "ask <@U0ADA0001>".to_owned(),
        mentions: ada("Ada King"),
        ..m(1)
    };
    fx.list(vec![renamed], T0 + 200, None);
    assert_eq!(
        held(&fx, "m1").expect("held").message.mentions,
        ada("Ada King")
    );
}

#[test]
fn an_edit_time_is_kept_and_only_ever_moves_later() {
    // `#320 slack-edited-mark`. A copy that cannot see edits never takes the mark away, and one read
    // before the last edit never moves it back.
    let fx = Fixture::new("cache-edited");
    let edited = |at: &str, content: &str| Message {
        content: content.to_owned(),
        edited_timestamp: Some(at.to_owned()),
        ..m(1)
    };
    fx.list(vec![m(1)], T0 + 100, None);
    assert_eq!(
        held(&fx, "m1").expect("held").message.edited_timestamp,
        None
    );
    fx.list(
        vec![edited("2026-10-14T10:05:00.000000Z", "fixed")],
        T0 + 200,
        None,
    );
    let first = held(&fx, "m1").expect("held").message;
    assert_eq!(first.content, "fixed");
    assert_eq!(
        first.edited_timestamp.as_deref(),
        Some("2026-10-14T10:05:00.000000Z")
    );
    // A live copy with the same words and no edit time.
    push(
        &fx,
        Message {
            content: "fixed".to_owned(),
            ..m(1)
        },
        true,
        T0 + 300,
    );
    assert_eq!(
        held(&fx, "m1")
            .expect("held")
            .message
            .edited_timestamp
            .as_deref(),
        Some("2026-10-14T10:05:00.000000Z"),
        "a copy that cannot see edits took the mark away"
    );
    // A later edit moves it on; an earlier one, read late, does not move it back.
    fx.list(
        vec![edited("2026-10-14T10:09:30.000100Z", "fixed twice")],
        T0 + 400,
        None,
    );
    fx.list(
        vec![edited("2026-10-14T10:05:00.000000Z", "fixed twice")],
        T0 + 500,
        None,
    );
    assert_eq!(
        held(&fx, "m1")
            .expect("held")
            .message
            .edited_timestamp
            .as_deref(),
        Some("2026-10-14T10:09:30.000100Z")
    );
}

#[test]
fn a_message_reads_back_exactly_as_the_client_produced_it_minus_derived_fields() {
    let fx = Fixture::new("cache-roundtrip");
    let mut original = reply("r9", "m1", "hello **there**", T0 + 7);
    original.reply_to = Some(mid("m1"));
    original.author_is_bot = true;
    original.edited_timestamp = Some("2026-10-14T10:05:00.000000Z".to_owned());
    original.reactions = Some(vec![Reaction {
        emoji: "party".to_owned(),
        custom: true,
        custom_id: Some("E1".to_owned()),
        count: 1,
        owner_reacted: true,
    }]);
    // `#318 slack-mention-names`: who a mention names comes back with the message.
    original.content = "hello **there** <@U0ADA0001>".to_owned();
    original.mentions = vec![crate::model::MentionName {
        id: "U0ADA0001".to_owned(),
        name: "Ada Lovelace".to_owned(),
    }];
    let mut decorated = original.clone();
    decorated.spoken_time = "09:51".to_owned();
    decorated.spoken_content = "hello there".to_owned();
    decorated.content_html = "<p>hello</p>".to_owned();
    decorated.noise = true;
    decorated.heading = Some(crate::model::Heading::default());
    fx.list_scope(Scope::Thread("m1".to_owned()), vec![decorated], T0, None);
    assert_eq!(held(&fx, "r9").expect("held").message, original);
}

#[test]
fn thread_records_need_replies_and_their_activity_only_moves_forward() {
    let fx = Fixture::new("cache-threads");
    let mut unanswered = m(1);
    unanswered.thread = Some(MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: "m1".to_owned(),
        root_message_id: Some(mid("m1")),
        is_root: true,
        broadcast: false,
        reply_count: Some(0),
        reply_count_exact: true,
        unread_count: None,
        unread_exact: false,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: None,
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    });
    fx.list(vec![unanswered], T0, None);
    assert_eq!(
        fx.cache.thread(&fx.chan, "m1").served().expect("served"),
        None
    );
    assert_eq!(
        sql_count(
            &fx.cache,
            "SELECT COUNT(*) FROM message WHERE thread_id IS NOT NULL"
        ),
        0,
        "an unanswered top-level message is not a thread"
    );
    fx.list_scope(
        Scope::Thread("m1".to_owned()),
        vec![reply("r2", "m1", "late reply", T0 + 5 * STEP)],
        T0 + 10,
        None,
    );
    fx.list_scope(
        Scope::Thread("m1".to_owned()),
        vec![reply("r1", "m1", "early reply", T0 + 2 * STEP)],
        T0 + 20,
        None,
    );
    let record = fx
        .cache
        .thread(&fx.chan, "m1")
        .served()
        .expect("served")
        .expect("a thread now");
    assert_eq!(record.last_activity_ms, T0 + 5 * STEP);
    fx.offer(
        &fx.chan,
        Observation::Threads {
            threads: vec![ThreadRecord {
                thread_id: "empty".to_owned(),
                root_id: None,
                reply_count: Some(0),
                reply_count_exact: true,
                last_activity_ms: T0,
                held_name: None,
                held_name_observed: false,
            }],
            observed_ms: T0 + 30,
        },
    );
    assert_eq!(
        fx.cache.thread(&fx.chan, "empty").served().expect("served"),
        None
    );
}

/// `#2919 thread-picker-pinned-paging`: the copy's pinned threads — explicit pins and
/// bang-bound defaults resolved against held roots and records, keyset-paged by activity.
#[test]
fn pinned_threads_resolve_explicit_and_bang_pins_from_the_copy() {
    let fx = Fixture::new("cache-pinned-threads");
    let root_of = |id: &str, content: &str, at: i64, replies: u64| {
        let mut root = message(id, "ada", content, at);
        root.thread = Some(MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: id.to_owned(),
            root_message_id: Some(mid(id)),
            is_root: true,
            broadcast: false,
            reply_count: Some(replies),
            reply_count_exact: true,
            unread_count: None,
            unread_exact: false,
            last_reply_at: None,
            last_reply_author: None,
            last_reply_author_id: None,
            last_reply_excerpt: None,
            participants: Vec::new(),
            participants_more: 0,
            pinned: None,
            root_done: None,
            replies_done: None,
            binding: None,
        });
        root
    };
    fx.list(
        vec![
            root_of("m1", "!@agent-one look at this", T0, 1),
            root_of("m2", "an ordinary thread", T0 + STEP, 1),
            root_of("m3", "a thread nobody answered", T0 + 3 * STEP, 0),
        ],
        T0 + 4 * STEP,
        None,
    );
    fx.list_scope(
        Scope::Thread("m1".to_owned()),
        vec![reply("r1", "m1", "on it", T0 + 5 * STEP)],
        T0 + 5 * STEP,
        None,
    );
    fx.list_scope(
        Scope::Thread("m2".to_owned()),
        vec![reply("r2", "m2", "done", T0 + 2 * STEP)],
        T0 + 5 * STEP,
        None,
    );
    let explicit = vec![
        ("m2".to_owned(), true, T0 + 9 * STEP),
        ("m3".to_owned(), true, T0 + 8 * STEP),
        ("ghost".to_owned(), true, T0 + 7 * STEP),
    ];
    let excluded = crate::classification::Excluded::default();
    let first = fx
        .cache
        .pinned_threads(&fx.chan, &explicit, &excluded, &excluded, 2, None)
        .served()
        .expect("served");
    assert!(first.complete, "the copy answered whole");
    assert_eq!(first.total, 4);
    assert!(first.has_more);
    assert_eq!(
        first
            .rows
            .iter()
            .map(|row| row.thread_id.as_str())
            .collect::<Vec<_>>(),
        vec!["ghost", "m1"],
        "newest activity first: the bare pin by its pin time, then the bang-bound thread"
    );
    assert!(first.rows[0].root.is_none() && first.rows[0].record.is_none());
    assert_eq!(first.rows[0].activity_ms, T0 + 7 * STEP);
    assert_eq!(first.rows[1].activity_ms, T0 + 5 * STEP);
    assert!(first.rows[1].root.is_some() && first.rows[1].record.is_some());
    let cursor = first.next_before.clone().expect("a cursor");
    let (ms, id) = cursor.split_once(':').expect("a keyset cursor");
    let second = fx
        .cache
        .pinned_threads(
            &fx.chan,
            &explicit,
            &excluded,
            &excluded,
            2,
            Some((ms.parse().expect("ms"), id)),
        )
        .served()
        .expect("served");
    assert_eq!(
        second
            .rows
            .iter()
            .map(|row| row.thread_id.as_str())
            .collect::<Vec<_>>(),
        vec!["m3", "m2"]
    );
    assert!(!second.has_more && second.next_before.is_none());
    // The zero-reply pin stands with its root.
    assert!(second.rows[0].root.is_some());
    assert_eq!(second.rows[0].activity_ms, T0 + 3 * STEP);

    // A recorded unpin takes the bang-bound default away; an excluded thread is left out.
    let mut unpinned = explicit.clone();
    unpinned.push(("m1".to_owned(), false, T0 + 10 * STEP));
    let excluded = crate::classification::Excluded {
        thread_ids: ["m2".to_owned()].into(),
        root_message_ids: Default::default(),
    };
    let rest = fx
        .cache
        .pinned_threads(&fx.chan, &unpinned, &excluded, &excluded, 10, None)
        .served()
        .expect("served");
    assert_eq!(rest.total, 2);
    assert_eq!(
        rest.rows
            .iter()
            .map(|row| row.thread_id.as_str())
            .collect::<Vec<_>>(),
        vec!["ghost", "m3"]
    );

    // `#3453`: shown, a system thread is in no excluded set, and it still gets no
    // bang default — while a pin the owner recorded for it stands, and `total`
    // counts what's listed either way because exclusion happens before paging.
    let no_bang = crate::classification::Excluded {
        thread_ids: ["m1".to_owned()].into(),
        root_message_ids: ["m1".to_owned()].into(),
    };
    let shown = fx
        .cache
        .pinned_threads(
            &fx.chan,
            &explicit,
            &crate::classification::Excluded::default(),
            &no_bang,
            10,
            None,
        )
        .served()
        .expect("served");
    assert_eq!(
        shown.total, 3,
        "the bang default went, the explicit pins stayed"
    );
    assert!(
        shown.rows.iter().all(|row| row.thread_id != "m1"),
        "a shown system root bound an agent"
    );
    let mut pinned_anyway = explicit.clone();
    pinned_anyway.push(("m1".to_owned(), true, T0 + 11 * STEP));
    let shown = fx
        .cache
        .pinned_threads(
            &fx.chan,
            &pinned_anyway,
            &crate::classification::Excluded::default(),
            &no_bang,
            10,
            None,
        )
        .served()
        .expect("served");
    assert_eq!(shown.total, 4, "the owner's own pin record still stands");
}

#[test]
fn unrouted_channels_old_rows_and_coverage_below_the_age_limit_are_never_written() {
    let fx = Fixture::with_limits(
        "cache-never",
        Limits {
            max_days: 1,
            ..Limits::default()
        },
    );
    let stranger = ChanKey::new("p", "C9");
    fx.offer(
        &stranger,
        Observation::Listing(Listing {
            scope: Scope::Main,
            rows: vec![Incoming::new(m(1), Scope::Main)],
            observed_ms: T0,
            proof: None,
        }),
    );
    assert_eq!(fx.cache.stats().ops_unrouted, 1);
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 0);
    // Local time is a week after the messages were written: older than the one-day limit.
    fx.clock.set(T0 + 7 * DAY_MS);
    fx.list(
        vec![m(1), m(2)],
        T0 + 7 * DAY_MS,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 0);
    assert_eq!(fx.cache.stats().rows_too_old, 2);
    assert!(
        intervals(&fx, &Scope::Main).is_empty(),
        "coverage below the cutoff"
    );
}

// ---- coverage ----------------------------------------------------------------------------------

#[test]
fn only_a_proof_stamps_and_an_empty_listing_stamps_nothing() {
    let fx = Fixture::new("cache-proof");
    fx.list(vec![m(1), m(2), m(3)], T0 + 100, None);
    assert!(
        intervals(&fx, &Scope::Main).is_empty(),
        "a short read is not a proof"
    );
    // A proof from the oldest row, not from the scope's start: the start is never inferred.
    fx.list(
        vec![m(1), m(2), m(3)],
        T0 + 300,
        Some(newest_proof(ListStart::At(T0 + STEP))),
    );
    let stamped = intervals(&fx, &Scope::Main);
    assert_eq!(stamped.len(), 1);
    assert_eq!(stamped[0].t0_ms, T0 + STEP);
    assert_eq!(
        stamped[0].t1_ms,
        T0 + 3 * STEP - SETTLE_MS,
        "below the band"
    );
    assert_eq!(stamped[0].listed_ms, T0 + 300);
    assert_eq!(stamped[0].full_ms, Some(T0 + 300));
    assert!(stamped[0].complete);
    // An empty page proves nothing, even with a proof, and even where nothing else would keep its
    // claim back: the head is far above it, so its span is settled.
    fx.list(
        vec![m(1), m(60)],
        T0 + 400,
        Some(newest_proof(ListStart::At(T0 + 60 * STEP))),
    );
    let before = intervals(&fx, &Scope::Main);
    let range = Proof {
        from: ListStart::At(T0 + 10 * STEP),
        until: ListEnd::Before(T0 + 20 * STEP),
        complete: true,
        full: true,
        source: Source::Range,
    };
    fx.list(Vec::new(), T0 + 500, Some(range));
    assert_eq!(
        intervals(&fx, &Scope::Main),
        before,
        "an empty page proves nothing"
    );
    // The same span with one row in it is a proof.
    fx.list(vec![m(15)], T0 + 600, Some(range));
    assert!(intervals(&fx, &Scope::Main)
        .iter()
        .any(|i| i.t0_ms == T0 + 10 * STEP && i.t1_ms == T0 + 20 * STEP));
    // A provider proof that the scope starts here stamps from its start (clamped to the age limit).
    fx.list(
        vec![m(1), m(2), m(3)],
        T0 + 700,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    let cutoff = Limits::default().cutoff_ms("C1", T0);
    assert_eq!(intervals(&fx, &Scope::Main)[0].t0_ms, cutoff);
}

#[test]
fn the_oldest_coverage_is_where_the_earliest_proof_starts_and_goes_with_its_channel() {
    let fx = Fixture::new("cache-oldest-covered");
    assert_eq!(fx.cache.oldest_covered().served().expect("served"), None);
    fx.list(vec![m(1), m(2), m(3)], T0 + 300, None);
    assert_eq!(
        fx.cache.oldest_covered().served().expect("served"),
        None,
        "rows without a proof cover nothing"
    );
    fx.list(
        vec![m(4), m(5), m(6)],
        T0 + 400,
        Some(newest_proof(ListStart::At(T0 + 4 * STEP))),
    );
    fx.list(
        vec![m(2), m(3)],
        T0 + 500,
        Some(Proof {
            from: ListStart::At(T0 + 2 * STEP),
            until: ListEnd::Before(T0 + 4 * STEP),
            complete: true,
            full: true,
            source: Source::Range,
        }),
    );
    assert_eq!(
        fx.cache.oldest_covered().served().expect("served"),
        Some(T0 + 2 * STEP)
    );
    fx.cache.erase_channels(std::slice::from_ref(&fx.chan));
    fx.settle();
    assert_eq!(fx.cache.oldest_covered().served().expect("served"), None);
}

#[test]
fn coverage_stays_out_of_the_unsettled_band_until_a_later_read_settles_it() {
    let fx = Fixture::new("cache-band");
    let proof = newest_proof(ListStart::At(T0 + STEP));
    fx.list(vec![m(1), m(2), m(3)], T0 + 1_000, Some(proof));
    let head = fx
        .cache
        .head(&fx.chan, &Scope::Main)
        .served()
        .expect("served")
        .expect("head");
    assert_eq!(
        head.band(),
        Some((T0 + 3 * STEP - SETTLE_MS, T0 + 3 * STEP))
    );
    // A row inside the band, listed late, is normal: inserted, no contradiction.
    let late = || message("late", "ada", "late", T0 + 3 * STEP - 30_000);
    fx.list(vec![m(1), m(2), late(), m(3)], T0 + 2_000, Some(proof));
    assert!(content(&fx, "late").is_some());
    assert_eq!(
        intervals(&fx, &Scope::Main).last().map(|i| i.t1_ms),
        Some(T0 + 3 * STEP - SETTLE_MS)
    );
    // Ten minutes (local) after the head was listed, a read of the newest end settles the band.
    fx.list(
        vec![m(1), m(2), late(), m(3)],
        T0 + 1_000 + SETTLE_AFTER_LOCAL_MS,
        Some(proof),
    );
    let head = fx
        .cache
        .head(&fx.chan, &Scope::Main)
        .served()
        .expect("served")
        .expect("head");
    assert_eq!(head.band(), None);
    assert_eq!(
        intervals(&fx, &Scope::Main).last().map(|i| i.t1_ms),
        Some(T0 + 3 * STEP + 1)
    );
}

#[test]
fn a_bounded_flat_page_never_deletes_a_reply_or_stamps_a_thread() {
    // Slack's "All" view: Main plus the replies of its threads, the newest fifty of each read upstream
    // (before `#603 server-side-search`, of at most ten threads a page; a page from then still bounds).
    let fx = Fixture::new("cache-flat");
    let roots: Vec<Message> = (0..11)
        .map(|i| {
            let mut root = m(i * 10);
            root.thread = Some(MessageThread {
                class: None,
                system: None,
                hue: None,
                display_name: None,
                summary: None,
                id: root.id.0.clone(),
                root_message_id: Some(root.id.clone()),
                is_root: true,
                broadcast: false,
                reply_count: Some(if i == 0 { 60 } else { 1 }),
                reply_count_exact: true,
                unread_count: None,
                unread_exact: false,
                last_reply_at: None,
                last_reply_author: None,
                last_reply_author_id: None,
                last_reply_excerpt: None,
                participants: Vec::new(),
                participants_more: 0,
                pinned: None,
                root_done: None,
                replies_done: None,
                binding: None,
            });
            root
        })
        .collect();
    let replies = |count: i64| -> Vec<Incoming> {
        (0..count)
            .map(|n| {
                Incoming::new(
                    reply(&format!("r{n}"), "m0", "reply", T0 + 1_000 + n),
                    Scope::Thread("m0".to_owned()),
                )
            })
            .collect()
    };
    let flat_page = |observed_ms: i64, roots: &[Message], replies: Vec<Incoming>| {
        // Roots are a Main listing with the main part's proof; replies are upserted only.
        fx.offer(
            &fx.chan,
            Observation::Listing(Listing {
                scope: Scope::Main,
                rows: roots
                    .iter()
                    .cloned()
                    .map(|r| Incoming::new(r, Scope::Main))
                    .collect(),
                observed_ms,
                proof: Some(newest_proof(ListStart::At(T0))),
            }),
        );
        fx.offer(
            &fx.chan,
            Observation::Rows {
                rows: replies,
                scope: None,
                observed_ms,
            },
        );
    };
    flat_page(T0 + 100, &roots, replies(60));
    assert_eq!(fx.ids(&Scope::Thread("m0".to_owned())).len(), 60);
    // The next page is bounded: ten threads, and fifty of the sixty replies.
    flat_page(T0 + 200, &roots[..10], replies(50));
    assert_eq!(
        fx.ids(&Scope::Thread("m0".to_owned())).len(),
        60,
        "no reply was deleted by a bounded page"
    );
    assert_eq!(
        sql_count(
            &fx.cache,
            "SELECT COUNT(*) FROM coverage WHERE scope_key <> 'main'"
        ),
        0
    );
    assert_eq!(
        sql_count(
            &fx.cache,
            "SELECT COUNT(*) FROM scope_head WHERE scope_key <> 'main'"
        ),
        0
    );
    assert_eq!(
        sql_count(
            &fx.cache,
            "SELECT COUNT(*) FROM tombstone WHERE message_id LIKE 'r%'"
        ),
        0
    );
}

// ---- the writer --------------------------------------------------------------------------------

#[test]
fn an_offer_too_big_for_the_queue_is_dropped_and_marks_the_channel_suspect() {
    let fx = Fixture::new("cache-drop");
    fx.list(vec![m(1)], T0 - 20, Some(newest_proof(ListStart::At(T0))));
    let huge = Message {
        content: "x".repeat(QUEUE_BYTES),
        ..m(1)
    };
    let stamp = fx.cache.stamp(&fx.chan);
    let offered = fx.cache.offer(
        fx.chan.clone(),
        stamp,
        Observation::Listing(Listing {
            scope: Scope::Main,
            rows: vec![Incoming::new(huge, Scope::Main)],
            observed_ms: T0,
            proof: None,
        }),
    );
    assert_eq!(offered, Offered::Dropped);
    assert_eq!(fx.cache.last_drop_ms(&fx.chan), Some(T0));
    assert!(fx.cache.is_suspect(&fx.chan), "m1 was seen before the drop");
    assert_eq!(fx.cache.stats().ops_dropped, 1);
    // A read of the newest end that started after the drop sees m1 and the head again.
    fx.list(vec![m(1)], T0 + 20, Some(newest_proof(ListStart::At(T0))));
    assert!(!fx.cache.is_suspect(&fx.chan));
}

/// Another connection holds the cache file's write lock until the returned sender is dropped or
/// sent to, as a full disk, an I/O error or an operator's own session would make every write fail.
pub(super) fn hold_write_lock(
    cache: &MessageCache,
) -> (mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let path = cache.path().to_owned();
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let locker = std::thread::spawn(move || {
        let connection = rusqlite::Connection::open(&path).expect("open");
        connection.execute_batch("BEGIN IMMEDIATE").expect("lock");
        locked_tx.send(()).expect("tell");
        let _ = release_rx.recv();
        connection.execute_batch("ROLLBACK").expect("unlock");
    });
    locked_rx.recv().expect("locked");
    (release_tx, locker)
}

/// Wait until `done` says so; the bound is only a hang backstop (#2637).
fn wait_for(what: &str, done: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !done() {
        assert!(started.elapsed() < fixtures::QUIESCE_BACKSTOP, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Writes that fail, past the writer's busy timeout, leave out what they carried as a full queue's
/// drop does. A drop whose own record cannot be written stays in memory and reaches the file once
/// it takes writes again; an edit whose write fails is a drop, in memory at once, and reaches the
/// file the same way. Each next start remembers them.
#[test]
fn a_write_that_fails_is_a_drop_and_the_file_records_it_once_it_takes_writes() {
    let dir = crate::testing::TempDir::new("cache-failed-write");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0 + 7 * STEP)));
    let edited = ChanKey::new("p", "C1");
    let marked = ChanKey::new("p", "C2");
    let open = || {
        let cache = fixtures::open(&dir, &clock, Limits::default());
        cache.retain_only(RouteSnapshot::new(
            [edited.clone(), marked.clone()],
            ["p".to_owned()],
        ));
        assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
        cache
    };
    {
        let cache = open();
        for chan in [&edited, &marked] {
            let stamp = cache.stamp(chan);
            cache.offer(
                chan.clone(),
                stamp,
                Observation::Listing(Listing {
                    scope: Scope::Main,
                    rows: (1..=6).map(|i| Incoming::new(m(i), Scope::Main)).collect(),
                    observed_ms: T0 + 7 * STEP,
                    proof: Some(newest_proof(ListStart::At(T0 + STEP))),
                }),
            );
        }
        assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
        assert!(!cache.is_suspect(&edited) && !cache.is_suspect(&marked));
        // A drop, whose record the file cannot take.
        let (release, locker) = hold_write_lock(&cache);
        clock.set(T0 + 7 * STEP + 10);
        let applied = cache.stats().ops_applied;
        cache.mark_suspect(&marked);
        wait_for("the drop record was tried", || {
            cache.stats().ops_applied > applied
        });
        release.send(()).expect("release");
        locker.join().expect("locker");
        assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
        assert!(cache.is_suspect(&marked));
    }
    {
        let cache = open();
        assert!(
            cache.is_suspect(&marked),
            "the next start forgot the drop whose record failed"
        );
        assert!(!cache.is_suspect(&edited));
        // An edit, whose write fails.
        let (release, locker) = hold_write_lock(&cache);
        clock.set(T0 + 7 * STEP + 20);
        let stamp = cache.stamp(&edited);
        cache.offer(
            edited.clone(),
            stamp,
            Observation::Push {
                push: Push::Upsert {
                    message: Box::new(Incoming::new(
                        Message {
                            content: "edited upstream".to_owned(),
                            ..m(2)
                        },
                        Scope::Main,
                    )),
                    update: true,
                    partial: false,
                },
                observed_ms: T0 + 7 * STEP + 20,
            },
        );
        wait_for("the write failed", || cache.stats().ops_failed > 0);
        assert_eq!(
            cache.last_drop_ms(&edited),
            Some(T0 + 7 * STEP + 20),
            "the failed write is a drop, in memory at once"
        );
        release.send(()).expect("release");
        locker.join().expect("locker");
        assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
        assert!(cache.is_suspect(&edited));
        let text = cache
            .message(&edited, &mid("m2"))
            .served()
            .expect("served")
            .expect("held")
            .message
            .content;
        assert_eq!(text, "body number 2", "the edit never reached the file");
    }
    let cache = open();
    assert!(
        cache.is_suspect(&edited),
        "the next start forgot the failed write"
    );
}

/// A drop whose record the file could not take is owed, and retried after a backoff of a second
/// or more. A process that stops before then (its cache handle dropped, as at a normal shutdown)
/// still writes it, in the writer's last turn, once the file takes writes: the next start doubts
/// the channel.
#[test]
fn a_drop_record_still_owed_is_written_as_the_writer_stops() {
    let dir = crate::testing::TempDir::new("cache-drop-at-stop");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0 + 7 * STEP)));
    let marked = ChanKey::new("p", "C2");
    let open = || {
        let cache = fixtures::open(&dir, &clock, Limits::default());
        cache.retain_only(RouteSnapshot::new([marked.clone()], ["p".to_owned()]));
        assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
        cache
    };
    {
        let cache = open();
        let stamp = cache.stamp(&marked);
        cache.offer(
            marked.clone(),
            stamp,
            Observation::Listing(Listing {
                scope: Scope::Main,
                rows: (1..=3).map(|i| Incoming::new(m(i), Scope::Main)).collect(),
                observed_ms: T0 + 7 * STEP,
                proof: Some(newest_proof(ListStart::At(T0 + STEP))),
            }),
        );
        assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
        let (release, locker) = hold_write_lock(&cache);
        clock.set(T0 + 7 * STEP + 10);
        // The drop's own record fails, and so does the step that writes it again; only then is
        // the file let go, and the step's next turn is a backoff away.
        let steps = cache.stats().steps;
        cache.mark_suspect(&marked);
        wait_for("the owed drop record was tried again, and failed", || {
            cache.stats().steps > steps
        });
        release.send(()).expect("release");
        locker.join().expect("locker");
        // Stopped at once, well inside the backoff: no retry has run.
    }
    let cache = open();
    assert!(
        cache.is_suspect(&marked),
        "the drop owed when the writer stopped was never written"
    );
}

#[test]
fn a_barrier_with_nothing_to_wait_for_leaves_the_flush_flag_down() {
    let fx = Fixture::new("cache-flush-flag");
    fx.list(vec![m(1)], T0, None);
    assert!(fx.cache.barrier_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(
        !fx.cache
            .shared
            .seq
            .flush
            .load(std::sync::atomic::Ordering::SeqCst),
        "a raised flag would cut the next batch short for no one"
    );
}

#[tokio::test]
async fn the_async_barrier_waits_for_what_was_offered_before_it() {
    let fx = Fixture::new("cache-barrier");
    let stamp = fx.cache.stamp(&fx.chan);
    let mut last = 0;
    for i in 0..50 {
        if let Offered::Queued(seq) = fx.cache.offer(
            fx.chan.clone(),
            stamp,
            Observation::Rows {
                rows: vec![Incoming::new(m(i), Scope::Main)],
                scope: None,
                observed_ms: T0,
            },
        ) {
            last = seq;
        }
    }
    assert!(fx.cache.barrier(fixtures::QUIESCE_BACKSTOP).await);
    assert!(fx.cache.applied_seq() >= last);
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 50);
}

#[test]
fn search_text_is_rebuilt_when_the_rendering_rules_change() {
    struct Labelled;
    impl SearchTextSource for Labelled {
        fn version(&self) -> String {
            "labelled-2".to_owned()
        }
        fn rendered(&self, _provider_key: &str, message: &Message) -> Rendered {
            Rendered {
                text: format!("{} widgets#123", message.content),
                hrefs: vec!["https://example.test/issue/123".to_owned()],
            }
        }
    }
    let fx = Fixture::new("cache-rebuild");
    fx.list((0..1_200).map(m).collect(), T0, None);
    let path = fx.path();
    let Fixture {
        cache, clock, dir, ..
    } = fx;
    drop(cache);
    let cache = MessageCache::open(CacheOptions {
        search_text: Arc::new(Labelled),
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        ..CacheOptions::new(&path)
    })
    .expect("reopen");
    cache.maintain(Maintenance::RebuildSearchText);
    assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(cache.search_text_current());
    let labelled = sql_count(
        &cache,
        &format!(
            "SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH '{}'",
            search::fts_query(&["widgets#123".to_owned()])
        ),
    );
    assert_eq!(labelled, 1_200);
    // `#604 server-side-search`: a rebuild that rewrote rows ends by building the index afresh,
    // and says so by clearing its note; the index then holds each row's new text once.
    assert_eq!(
        sql_count(
            &cache,
            "SELECT COUNT(*) FROM meta WHERE key = 'search_text_rebuild_changed'"
        ),
        0
    );
    let unique = sql_count(
        &cache,
        "SELECT COUNT(*) FROM message_fts WHERE search_text LIKE '%widgets#123%'",
    );
    assert_eq!(unique, 1_200);
    drop(dir);
}

#[test]
fn a_rebuild_that_fails_is_retried_rather_than_taken_as_done() {
    struct Relabelled;
    impl SearchTextSource for Relabelled {
        fn version(&self) -> String {
            "relabelled-3".to_owned()
        }
        fn rendered(&self, _provider_key: &str, message: &Message) -> Rendered {
            Rendered {
                text: format!("{} relabelled", message.content),
                hrefs: Vec::new(),
            }
        }
    }
    let fx = Fixture::new("cache-rebuild-retry");
    fx.list((0..50).map(m).collect(), T0, None);
    let path = fx.path();
    let Fixture {
        cache, clock, dir, ..
    } = fx;
    drop(cache);
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.execute_batch(
        "CREATE TRIGGER refuse_rebuild BEFORE UPDATE OF search_text ON message
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .expect("sabotage");
    let cache = MessageCache::open(CacheOptions {
        search_text: Arc::new(Relabelled),
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        ..CacheOptions::new(&path)
    })
    .expect("reopen");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !cache.search_text_current(),
        "a rebuild that failed was reported done"
    );
    raw.execute_batch("DROP TRIGGER refuse_rebuild")
        .expect("repair");
    drop(raw);
    assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(cache.search_text_current());
    assert_eq!(
        sql_count(
            &cache,
            &format!(
                "SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH '{}'",
                search::fts_query(&["relabelled".to_owned()])
            ),
        ),
        50
    );
    drop(dir);
}

// ---- erase -------------------------------------------------------------------------------------

#[test]
fn an_observation_queued_before_an_erase_is_dropped_when_it_arrives() {
    let fx = Fixture::new("cache-erase-queued");
    fx.list(vec![m(1)], T0, None);
    let stamp = fx.cache.stamp(&fx.chan);
    // Queue an observation, then erase, and let both reach the writer in that order.
    fx.cache.offer(
        fx.chan.clone(),
        stamp,
        Observation::Rows {
            rows: vec![Incoming::new(m(2), Scope::Main)],
            scope: None,
            observed_ms: T0,
        },
    );
    fx.cache.erase_channels(std::slice::from_ref(&fx.chan));
    fx.settle();
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 0);
    integrity(&fx);
}

#[test]
fn removing_a_channel_while_its_read_is_in_flight_leaves_nothing_afterwards() {
    let fx = Fixture::new("cache-erase-inflight");
    let other = ChanKey::new("p", "C2");
    // The read starts: its stamp is taken now.
    let stamp = fx.cache.stamp(&fx.chan);
    let other_stamp = fx.cache.stamp(&other);
    // The channel is removed while the read is running.
    fx.cache.erase_channels(std::slice::from_ref(&fx.chan));
    // The read lands.
    for (chan, stamp) in [(&fx.chan, stamp), (&other, other_stamp)] {
        fx.cache.offer(
            chan.clone(),
            stamp,
            Observation::Listing(Listing {
                scope: Scope::Main,
                rows: vec![Incoming::new(m(1), Scope::Main)],
                observed_ms: T0,
                proof: Some(newest_proof(ListStart::ScopeStart)),
            }),
        );
    }
    fx.settle();
    assert!(fx.ids(&Scope::Main).is_empty());
    assert!(intervals(&fx, &Scope::Main).is_empty());
    assert_eq!(fx.cache.stats().ops_stale, 1);
    assert_eq!(
        fx.cache
            .newest(&other, &Scope::Main, 10)
            .served()
            .expect("served")
            .len(),
        1,
        "another channel is untouched"
    );
}

#[test]
fn a_read_that_began_before_a_file_erase_never_returns_a_row_after_it() {
    let fx = Fixture::new("cache-erase-reader");
    fx.list(vec![m(1), m(2)], T0, None);
    let Fixture {
        cache, chan, dir, ..
    } = fx;
    let cache = Arc::new(cache);
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let reader = {
        let cache = Arc::clone(&cache);
        let chan = chan.clone();
        std::thread::spawn(move || {
            cache.read(Some(&chan), |c| {
                let _ = started_tx.send(());
                let _ = go_rx.recv_timeout(fixtures::QUIESCE_BACKSTOP);
                c.query_row("SELECT COUNT(*) FROM message", [], |r| r.get::<_, i64>(0))
            })
        })
    };
    started_rx
        .recv_timeout(fixtures::QUIESCE_BACKSTOP)
        .expect("the read began");
    let eraser = {
        let cache = Arc::clone(&cache);
        std::thread::spawn(move || cache.erase_file(true))
    };
    // Let the erase uninstall the file before the read runs its SQL.
    while cache.is_open() {
        std::thread::sleep(Duration::from_millis(1));
    }
    go_tx.send(()).expect("go");
    let answer = reader.join().expect("reader");
    assert_eq!(
        answer,
        Read::Moved,
        "rows read across an erase are never served"
    );
    let report = eraser.join().expect("eraser").expect("erased");
    assert!(report.reopened);
    assert_eq!(cache.counts().served().expect("counts").messages, 0);
    assert!(cache
        .newest(&chan, &Scope::Main, 10)
        .served()
        .expect("served")
        .is_empty());
    drop(dir);
}

#[test]
fn a_channel_being_erased_is_never_read_and_one_off_the_list_is_blocked() {
    let fx = Fixture::new("cache-erase-blocked");
    fx.list((0..200).map(m).collect(), T0, None);
    let other = ChanKey::new("p", "C2");
    fx.offer(
        &other,
        Observation::Rows {
            rows: vec![Incoming::new(m(1), Scope::Main)],
            scope: None,
            observed_ms: T0,
        },
    );
    // However the erase and this read interleave, the read never returns the erased rows.
    fx.cache.erase_channels(std::slice::from_ref(&fx.chan));
    match fx.cache.newest(&fx.chan, &Scope::Main, 1_000) {
        Read::Served(rows) => assert!(rows.is_empty(), "{} rows served", rows.len()),
        Read::Blocked | Read::Moved => {}
        other => panic!("{other:?}"),
    }
    fx.settle();
    assert!(fx.ids(&Scope::Main).is_empty());
    // A channel the route snapshot does not list is blocked, whatever the file holds.
    fx.cache
        .retain_only(RouteSnapshot::new([fx.chan.clone()], ["p".to_owned()]));
    assert_eq!(fx.cache.newest(&other, &Scope::Main, 10), Read::Blocked);
}

#[test]
fn a_file_erase_deletes_everything_and_stamps_from_before_it_are_stale() {
    let fx = Fixture::new("cache-erase-file");
    fx.list(vec![m(1)], T0, None);
    let old = fx.cache.stamp(&fx.chan);
    let report = fx.cache.erase_file(true).expect("erase");
    assert!(report.bytes > 0);
    // The route snapshot survives a file erase; the stamp from before it does not.
    fx.cache.offer(
        fx.chan.clone(),
        old,
        Observation::Rows {
            rows: vec![Incoming::new(m(2), Scope::Main)],
            scope: None,
            observed_ms: T0,
        },
    );
    fx.settle();
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 0);
    assert_eq!(fx.cache.stats().ops_stale, 1);
    // Turning it off leaves no file at all, and nothing to read.
    let off = fx.cache.erase_file(false).expect("off");
    assert!(!off.reopened);
    assert!(!fx.path().exists());
    assert_eq!(fx.cache.counts(), Read::Off);
    let after = fx.cache.offer(
        fx.chan.clone(),
        fx.cache.stamp(&fx.chan),
        Observation::Deleted {
            ids: Vec::new(),
            observed_ms: T0,
        },
    );
    assert_eq!(after, Offered::Off);
    assert!(!fx.cache.barrier_blocking(Duration::from_millis(10)));
}

#[test]
fn a_crash_between_the_pending_record_and_the_unlink_erases_at_the_next_start() {
    let fx = Fixture::new("cache-crash");
    fx.list(vec![m(1)], T0, None);
    let marker_file = fx.dir.path().join("store.sqlite3.message-cache.json");
    let path = fx.path();
    // The erase writes its pending record first...
    marker::write_pending(&marker_file, &path, T0).expect("pending");
    // ...and the process dies before the unlink.
    let Fixture { cache, dir, .. } = fx;
    drop(cache);
    assert!(path.exists());
    // The next start honours the record: erase, then clear.
    let sidecar = marker::load(&marker_file).expect("load");
    assert!(sidecar.erase_owed());
    let (erased, skipped) = marker::erase_registered_report(&sidecar, None, None);
    assert!(erased > 0);
    assert!(skipped.is_empty(), "{skipped:?}");
    for member in file::family(&path) {
        assert!(!member.exists(), "{} survived", member.display());
    }
    let cleared = marker::clear_pending(&marker_file, &path).expect("clear");
    assert!(!cleared.erase_owed());
    assert_eq!(cleared.paths, vec![path], "the registry survives the clear");
    drop(dir);
}

#[test]
fn an_erase_writes_the_pending_record_before_it_erases() {
    let fx = Fixture::new("cache-erase");
    fx.list(vec![m(1)], T0, None);
    let marker_file = fx.dir.path().join("store.sqlite3.message-cache.json");
    let written = marker::write_pending(&marker_file, &fx.path(), T0 + 5).expect("pending");
    assert!(written.erase_pending);
    assert_eq!(written.paths, vec![fx.path()]);
    let (erased, skipped) = marker::erase_registered_report(&written, None, Some(&fx.path()));
    assert_eq!(erased, 0, "the open file is spared for its handle to erase");
    assert!(skipped.is_empty());
    let report = fx.cache.erase_file(false).expect("the handle erases");
    assert!(report.bytes > 0);
    assert!(!fx.path().exists());
    let cleared = marker::clear_pending(&marker_file, &fx.path()).expect("clear");
    assert!(!cleared.erase_owed());
}

#[test]
fn a_channel_erase_cascades_everywhere_and_the_index_stays_intact() {
    let fx = Fixture::new("cache-cascade");
    let other = ChanKey::new("p", "C2");
    let mut root = m(1);
    root.thread = Some(MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: "m1".to_owned(),
        root_message_id: Some(mid("m1")),
        is_root: true,
        broadcast: false,
        reply_count: Some(1),
        reply_count_exact: true,
        unread_count: None,
        unread_exact: false,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: None,
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    });
    fx.list(
        vec![root, m(2), m(3)],
        T0,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    push_delete(&fx, "m2", T0 + 10);
    fx.offer(
        &other,
        Observation::Rows {
            rows: vec![Incoming::new(m(7), Scope::Main)],
            scope: None,
            observed_ms: T0,
        },
    );
    fx.cache.erase_channels(std::slice::from_ref(&fx.chan));
    fx.settle();
    for table in [
        "message",
        "tombstone",
        "coverage",
        "scope_head",
        "thread",
        "message_scope",
    ] {
        let left = sql_count(
            &fx.cache,
            &format!(
                "SELECT COUNT(*) FROM {table} WHERE chan NOT IN \
                 (SELECT chan FROM channel WHERE channel_id = 'C2')"
            ),
        );
        assert_eq!(left, 0, "{table} kept rows of the erased channel");
    }
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 1);
    integrity(&fx);
    // Erasing a channel that holds nothing costs nothing.
    let erased = fx.cache.stats().erased_channels;
    fx.cache
        .erase_channels(&[ChanKey::new("p", "nothing-here")]);
    fx.settle();
    assert_eq!(fx.cache.stats().erased_channels, erased);
}

#[test]
fn retain_only_sweeps_every_channel_and_provider_off_the_list() {
    let fx = Fixture::new("cache-retain");
    let other = ChanKey::new("p", "C2");
    fx.list(vec![m(1)], T0, None);
    fx.offer(
        &other,
        Observation::Rows {
            rows: vec![Incoming::new(m(2), Scope::Main)],
            scope: None,
            observed_ms: T0,
        },
    );
    fx.cache
        .retain_only(RouteSnapshot::new([other.clone()], ["p".to_owned()]));
    fx.settle();
    let held_for = |channel_id: &str| {
        sql_count(
            &fx.cache,
            &format!(
                "SELECT COUNT(*) FROM message m JOIN channel c ON c.chan = m.chan \
                 WHERE c.channel_id = '{channel_id}'"
            ),
        )
    };
    assert_eq!(held_for("C1"), 0, "swept");
    assert_eq!(fx.cache.newest(&fx.chan, &Scope::Main, 10), Read::Blocked);
    assert_eq!(
        fx.cache
            .newest(&other, &Scope::Main, 10)
            .served()
            .expect("served")
            .len(),
        1
    );
    // ...and a later offer for the swept channel is refused at the gate.
    fx.list(vec![m(3)], T0 + 1, None);
    assert_eq!(held_for("C1"), 0);
    assert_eq!(fx.cache.stats().ops_unrouted, 1);
    fx.cache.erase_provider("p");
    fx.settle();
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 0);
}

#[test]
fn a_snapshot_missing_a_provider_with_an_account_record_keeps_its_rows() {
    // `#1070 cache-account-mismatch-guard`: a snapshot that does not name a provider key at
    // all (a renamed key, a fake router pointed at a real file) must not sweep that provider's
    // rows out of the file while the file holds an account record for it. They stay, unserved,
    // until a later snapshot names the key again.
    let fx = Fixture::new("cache-retain-keeps-known-provider");
    fx.cache.set_account("p", "U1", None, None);
    fx.list(vec![m(1), m(2)], T0, None);
    fx.settle();
    assert_eq!(fx.cache.counts().served().expect("counts").messages, 2);

    let capture = crate::testing::LogCapture::start();
    fx.cache.retain_only(RouteSnapshot::new(
        [ChanKey::new("q", "D1")],
        ["q".to_owned()],
    ));
    fx.settle();
    assert_eq!(
        fx.cache.counts().served().expect("counts").messages,
        2,
        "a snapshot missing the provider key keeps every row"
    );
    assert!(fx
        .cache
        .account("p")
        .served()
        .flatten()
        .expect("the account record is kept too")
        .is("U1", None));
    assert_eq!(
        fx.cache.newest(&fx.chan, &Scope::Main, 10),
        Read::Blocked,
        "kept rows are not served while their provider is unnamed"
    );
    let logged = capture.text();
    assert!(
        logged.contains("does not name a provider") && logged.contains("provider=\"p\""),
        "a loud line names the kept provider and why: {logged}"
    );
    drop(capture);

    // Named again, the kept rows return to service: nothing was lost.
    fx.cache
        .retain_only(RouteSnapshot::new([fx.chan.clone()], ["p".to_owned()]));
    fx.settle();
    assert_eq!(fx.ids(&Scope::Main), ids(&["m1", "m2"]));

    // An account record alone does not protect a provider the snapshot names: ordinary
    // removal of a channel under the named key still sweeps exactly as before.
    fx.cache.retain_only(RouteSnapshot::new(
        [ChanKey::new("p", "C2")],
        ["p".to_owned()],
    ));
    fx.settle();
    assert_eq!(
        fx.cache.counts().served().expect("counts").messages,
        0,
        "a channel removed under its own provider key is still swept"
    );
}

// ---- access in doubt ---------------------------------------------------------------------------

/// Channel `C1` holding main rows `m1`..`m3`, `m1` the root of thread `m1` with replies `r1` and
/// `r2` listed with a proof, and `C2` holding `m10`.
fn with_a_thread(tag: &str) -> (Fixture, ChanKey, Scope) {
    let fx = Fixture::new(tag);
    let other = ChanKey::new("p", "C2");
    let mut root = m(1);
    root.thread = Some(MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: "m1".to_owned(),
        root_message_id: Some(mid("m1")),
        is_root: true,
        broadcast: false,
        reply_count: Some(2),
        reply_count_exact: true,
        unread_count: None,
        unread_exact: false,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: None,
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    });
    fx.list(
        vec![root.clone(), m(2), m(3)],
        T0 + 3 * STEP,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    let thread = Scope::Thread("m1".to_owned());
    fx.offer(
        &fx.chan,
        Observation::Listing(Listing {
            scope: thread.clone(),
            rows: vec![
                Incoming::new(root, Scope::Main),
                Incoming::new(reply("r1", "m1", "one", T0 + STEP + 1), thread.clone()),
                Incoming::new(reply("r2", "m1", "two", T0 + STEP + 2), thread.clone()),
            ],
            observed_ms: T0 + 3 * STEP,
            proof: Some(newest_proof(ListStart::ScopeStart)),
        }),
    );
    fx.offer(
        &other,
        Observation::Rows {
            rows: vec![Incoming::new(m(10), Scope::Main)],
            scope: None,
            observed_ms: T0,
        },
    );
    (fx, other, thread)
}

#[test]
fn a_blocked_channel_scope_or_provider_serves_nothing_until_unblocked_and_keeps_its_rows() {
    let (fx, other, thread) = with_a_thread("cache-blocks");
    let counts = fx.cache.counts().served().expect("counts");
    let served = |chan: &ChanKey, scope: &Scope| fx.cache.newest(chan, scope, 10) != Read::Blocked;

    fx.cache.block_channel(&fx.chan);
    assert_eq!(fx.cache.newest(&fx.chan, &Scope::Main, 10), Read::Blocked);
    assert_eq!(fx.cache.newest(&fx.chan, &thread, 10), Read::Blocked);
    assert_eq!(fx.cache.message(&fx.chan, &mid("m2")), Read::Blocked);
    assert_eq!(fx.cache.coverage(&fx.chan, &Scope::Main), Read::Blocked);
    assert!(served(&other, &Scope::Main), "another channel is served");
    // Observations are still applied: a read that succeeds is what lifts the doubt.
    fx.list(vec![m(4)], T0 + 4 * STEP, None);
    fx.cache.unblock(&fx.chan, None);
    assert_eq!(fx.ids(&Scope::Main), ids(&["m1", "m2", "m3", "m4"]));

    // One thread blocked: its scope, its record and its replies are not served; the channel's
    // main scope, and the root that lives there, are.
    fx.cache.block_scope(&fx.chan, &thread);
    assert_eq!(fx.cache.newest(&fx.chan, &thread, 10), Read::Blocked);
    assert_eq!(fx.cache.coverage(&fx.chan, &thread), Read::Blocked);
    assert_eq!(fx.cache.head(&fx.chan, &thread), Read::Blocked);
    assert_eq!(fx.cache.thread(&fx.chan, "m1"), Read::Blocked);
    assert_eq!(fx.cache.message(&fx.chan, &mid("r1")), Read::Blocked);
    assert_eq!(fx.cache.memberships(&fx.chan, &mid("m1")), Read::Blocked);
    assert!(served(&fx.chan, &Scope::Main));
    assert!(content(&fx, "m1").is_some(), "the root lives in main");
    fx.cache.unblock(&fx.chan, Some(&thread));
    assert_eq!(content(&fx, "r1").as_deref(), Some("one"));
    assert!(fx.cache.thread(&fx.chan, "m1").served().flatten().is_some());

    // A provider suspended: none of its channels is served.
    fx.cache.suspend_provider("p");
    assert_eq!(fx.cache.newest(&fx.chan, &Scope::Main, 10), Read::Blocked);
    assert_eq!(fx.cache.newest(&other, &Scope::Main, 10), Read::Blocked);
    fx.cache.resume_provider("p");
    assert!(served(&fx.chan, &Scope::Main) && served(&other, &Scope::Main));

    // Nothing was deleted by any of it.
    let after = fx.cache.counts().served().expect("counts");
    assert_eq!(after.messages, counts.messages + 1, "only m4 was added");
    assert_eq!(after.tombstones, counts.tombstones);
}

#[test]
fn erasing_a_thread_deletes_its_replies_as_deletions_and_leaves_the_rest_of_the_channel() {
    let (fx, other, thread) = with_a_thread("cache-erase-scope");
    let mut events = fx.cache.subscribe_events(64);
    fx.clock.set(T0 + 5 * STEP);
    fx.cache.erase_scope(&fx.chan, &thread);
    fx.settle();

    assert_eq!(content(&fx, "r1"), None);
    assert_eq!(content(&fx, "r2"), None);
    assert!(fx
        .cache
        .tombstoned(&fx.chan, &mid("r1"))
        .served()
        .expect("read"));
    assert_eq!(fx.ids(&thread), Vec::<String>::new());
    assert!(
        intervals(&fx, &thread).is_empty(),
        "no coverage claimed for it"
    );
    assert_eq!(fx.cache.head(&fx.chan, &thread), Read::Served(None));
    assert_eq!(fx.cache.thread(&fx.chan, "m1"), Read::Served(None));
    // The root lives in main, and main keeps everything it held, coverage included.
    assert_eq!(fx.ids(&Scope::Main), ids(&["m1", "m2", "m3"]));
    assert_eq!(
        fx.cache.memberships(&fx.chan, &mid("m1")),
        Read::Served(vec![Scope::Main])
    );
    assert_eq!(intervals(&fx, &Scope::Main).len(), 1);
    assert_eq!(
        fx.cache
            .newest(&other, &Scope::Main, 10)
            .served()
            .expect("served")
            .len(),
        1
    );
    // Each reply is told to the store as a deletion; nothing says the channel went.
    let mut told = drain(&mut events);
    told.sort_by_key(|event| format!("{event:?}"));
    assert_eq!(told, [orphan("C1", "r1", None), orphan("C1", "r2", None)]);

    // A read that started before the erase cannot bring a reply back; one after it can.
    fx.list_scope(
        thread.clone(),
        vec![reply("r1", "m1", "one", T0 + STEP + 1)],
        T0 + 4 * STEP,
        None,
    );
    assert_eq!(content(&fx, "r1"), None);
    fx.list_scope(
        thread,
        vec![reply("r1", "m1", "one", T0 + STEP + 1)],
        T0 + 6 * STEP,
        None,
    );
    assert_eq!(content(&fx, "r1").as_deref(), Some("one"));
}

#[test]
fn a_scope_erase_blocks_its_channel_until_applied_and_drops_fills_already_running() {
    let (fx, _other, thread) = with_a_thread("cache-erase-scope-race");
    let stamp = fx.cache.stamp(&fx.chan);
    let resume = fx.cache.pause_writer();
    fx.cache.erase_scope(&fx.chan, &thread);
    assert_eq!(fx.cache.newest(&fx.chan, &Scope::Main, 10), Read::Blocked);
    drop(resume);
    fx.settle();
    // A read of the thread that started before the erase lands after it: dropped.
    fx.cache.offer(
        fx.chan.clone(),
        stamp,
        Observation::Rows {
            rows: vec![Incoming::new(
                reply("r3", "m1", "three", T0 + STEP + 3),
                thread.clone(),
            )],
            scope: None,
            observed_ms: T0 + 6 * STEP,
        },
    );
    fx.settle();
    assert_eq!(content(&fx, "r3"), None);
    assert_eq!(fx.ids(&Scope::Main), ids(&["m1", "m2", "m3"]));
}

// ---- accounts ----------------------------------------------------------------------------------

#[test]
fn an_account_is_written_read_back_and_erased_with_its_provider() {
    let fx = Fixture::new("cache-account");
    assert_eq!(fx.cache.account("p"), Read::Served(None), "none yet");

    fx.clock.set(T0 + 5);
    assert!(fx.cache.set_account("p", "U1", Some("T1"), None).is_some());
    fx.settle();
    let written = fx.cache.account("p").served().flatten().expect("written");
    assert_eq!(
        written,
        Account {
            account_id: "U1".to_owned(),
            workspace_id: Some("T1".to_owned()),
            verified_ms: T0 + 5,
            credential_fingerprint: None,
        }
    );
    assert!(written.is("U1", Some("T1")));
    assert!(!written.is("U1", None), "the workspace must match too");
    assert!(!written.is("U2", Some("T1")));

    // Written again, it is updated in place: one row per provider.
    fx.cache.set_account("p", "U2", None, None);
    fx.settle();
    assert!(fx
        .cache
        .account("p")
        .served()
        .flatten()
        .expect("held")
        .is("U2", None));
    assert_eq!(sql_count(&fx.cache, "SELECT COUNT(*) FROM account"), 1);

    // A provider the route snapshot does not configure gets no account row.
    let unrouted = fx.cache.stats().ops_unrouted;
    fx.cache.set_account("q", "U9", None, None);
    fx.settle();
    assert_eq!(fx.cache.account("q"), Read::Served(None));
    assert_eq!(fx.cache.stats().ops_unrouted, unrouted + 1);

    // While an erase of the provider waits for the writer, its account is not read: the row
    // found would be the one being erased.
    let resume = fx.cache.pause_writer();
    fx.cache.erase_provider("p");
    assert_eq!(fx.cache.account("p"), Read::Blocked);
    drop(resume);
    fx.settle();
    assert_eq!(fx.cache.account("p"), Read::Served(None), "erased with it");

    // An erase then a write, in that order, leave the new account: one queue, applied in order.
    fx.cache.set_account("p", "U1", Some("T1"), None);
    let resume = fx.cache.pause_writer();
    fx.cache.erase_provider("p");
    fx.cache.set_account("p", "U3", Some("T1"), None);
    drop(resume);
    fx.settle();
    assert!(fx
        .cache
        .account("p")
        .served()
        .flatten()
        .expect("held")
        .is("U3", Some("T1")));

    // A file erase takes it, and the generation moves on.
    let generation = fx.cache.generation();
    fx.cache.erase_file(true).expect("reopened");
    assert_ne!(fx.cache.generation(), generation);
    assert_eq!(fx.cache.account("p"), Read::Served(None));
}

/// `#2962 vibe-talk-restart-reprove-serve-stale`: the credential fingerprint recorded
/// beside the account round-trips, is kept when a write carries none, is replaced
/// when one carries a new one, and is erased with its provider. It never shows in
/// the account's `Debug` output.
#[test]
fn an_accounts_credential_fingerprint_round_trips_and_is_erased_with_it() {
    let fx = Fixture::new("cache-fingerprint");
    assert!(fx
        .cache
        .set_account("p", "U1", Some("T1"), Some("v1:aabb:ccdd"))
        .is_some());
    fx.settle();
    let written = fx.cache.account("p").served().flatten().expect("written");
    assert_eq!(
        written.credential_fingerprint.as_deref(),
        Some("v1:aabb:ccdd")
    );
    assert!(
        !format!("{written:?}").contains("ccdd"),
        "the fingerprint showed in Debug output"
    );

    // A write carrying no fingerprint keeps the recorded one.
    fx.cache.set_account("p", "U1", Some("T1"), None);
    fx.settle();
    assert_eq!(
        fx.cache
            .account("p")
            .served()
            .flatten()
            .expect("held")
            .credential_fingerprint
            .as_deref(),
        Some("v1:aabb:ccdd"),
        "a fingerprint-less write dropped the recorded fingerprint"
    );

    // A write carrying a new one replaces it, atomically with the account.
    fx.cache
        .set_account("p", "U1", Some("T1"), Some("v1:1122:3344"));
    fx.settle();
    assert_eq!(
        fx.cache
            .account("p")
            .served()
            .flatten()
            .expect("held")
            .credential_fingerprint
            .as_deref(),
        Some("v1:1122:3344")
    );

    // Erased with its provider: a fresh account written after carries none.
    fx.cache.erase_provider("p");
    fx.settle();
    fx.cache.set_account("p", "U1", Some("T1"), None);
    fx.settle();
    assert_eq!(
        fx.cache
            .account("p")
            .served()
            .flatten()
            .expect("held")
            .credential_fingerprint,
        None,
        "the fingerprint survived its provider's erase"
    );
}

/// `#2962 vibe-talk-restart-reprove-serve-stale`: a file from before the fingerprint
/// column opens with no fingerprint recorded, and code that knows nothing of the
/// column still reads the account (the step is additive).
#[test]
fn a_file_from_before_the_fingerprint_column_opens_with_none_recorded() {
    let fx = Fixture::new("cache-fingerprint-migrate");
    fx.cache.set_account("p", "U1", Some("T1"), None);
    fx.settle();
    let path = fx.path();
    drop(fx.cache);
    // The old query, naming only the columns schema 6 knew, still reads the account.
    let connection = rusqlite::Connection::open(&path).expect("open");
    use rusqlite::OptionalExtension as _;
    let old: Option<(String, Option<String>, i64)> = connection
        .query_row(
            "SELECT account_id, workspace_id, verified_ms FROM account WHERE provider_key = 'p'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .expect("old query");
    assert!(old.is_some(), "the pre-2962 query lost the account");
    drop(connection);
    let cache = fixtures::open(&fx.dir, &fx.clock, Limits::default());
    let account = cache.account("p").served().flatten().expect("held");
    assert_eq!(account.credential_fingerprint, None);
    assert!(account.is("U1", Some("T1")));
}

// ---- bounds and maintenance --------------------------------------------------------------------

#[test]
fn eviction_converges_below_the_size_limit_in_a_bounded_number_of_chunks() {
    let fx = Fixture::with_limits(
        "cache-evict",
        Limits {
            max_bytes: 4 * 1024 * 1024 * 1024,
            ..Limits::default()
        },
    );
    let body = "lorem ipsum dolor sit amet ".repeat(40);
    let rows = 12_000_i64;
    for chunk in 0..(rows / 500) {
        fx.list(
            (chunk * 500..(chunk + 1) * 500)
                .map(|i| {
                    message(
                        &format!("m{i}"),
                        "ada",
                        &format!("{body} {i}"),
                        T0 + i * 1_000,
                    )
                })
                .collect(),
            T0,
            Some(Proof {
                from: ListStart::At(T0 + chunk * 500 * 1_000),
                until: ListEnd::Before(T0 + (chunk + 1) * 500 * 1_000),
                complete: true,
                full: true,
                source: Source::Walk,
            }),
        );
    }
    let path = fx.path();
    let Fixture {
        cache,
        clock,
        dir,
        chan,
    } = fx;
    drop(cache);
    let full = file::bytes_on_disk(&path);
    let limit: u64 = 16 * 1024 * 1024;
    assert!(full > limit * 2, "the fill must be over the limit: {full}");
    let cache = fixtures::open(
        &dir,
        &clock,
        Limits {
            max_bytes: limit,
            ..Limits::default()
        },
    );
    let mut events = cache.subscribe_events(64);
    cache.maintain(Maintenance::Bounds);
    assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    let stats = cache.stats();
    assert!(
        events.try_recv().is_err(),
        "rows the cache evicts say nothing about their messages"
    );
    assert!(
        cache.bytes_on_disk() <= limit,
        "{} > {limit}",
        cache.bytes_on_disk()
    );
    // Bounded: every chunk deletes at least one row and at most a thousand, and the rounds that
    // measure, delete and compact stop at a handful, so the chunks are bounded by the rows.
    let rows = u64::try_from(rows).unwrap_or(0);
    assert!(stats.evicted_rows > 0);
    assert!(stats.evicted_rows < rows, "evicted everything: {stats:?}");
    assert!(
        stats.eviction_chunks <= stats.evicted_rows,
        "{} chunks for {} rows",
        stats.eviction_chunks,
        stats.evicted_rows
    );
    assert!(stats.eviction_chunks >= stats.evicted_rows / u64::try_from(DELETE_CHUNK).unwrap_or(1));
    assert!(stats.compactions >= 1, "eviction compacts the index");
    // Coverage never claims what eviction removed.
    let oldest: i64 = cache
        .read(None, |c| {
            c.query_row("SELECT MIN(created_ms) FROM message", [], |r| r.get(0))
        })
        .served()
        .expect("served");
    cache.retain_only(RouteSnapshot::new([chan.clone()], ["p".to_owned()]));
    assert!(cache.barrier_blocking(fixtures::QUIESCE_BACKSTOP));
    let stamped = cache
        .coverage(&chan, &Scope::Main)
        .served()
        .expect("served");
    assert!(!stamped.is_empty());
    assert!(
        stamped.iter().all(|i| i.t0_ms > oldest - 1_000),
        "{stamped:?} vs {oldest}"
    );
}

#[test]
fn the_hourly_pass_expires_old_rows_unrevalidated_rows_and_old_tombstones() {
    let fx = Fixture::with_limits(
        "cache-hourly",
        Limits {
            max_days: 30,
            channel_days: [("C2".to_owned(), 1)].into_iter().collect(),
            ..Limits::default()
        },
    );
    let other = ChanKey::new("p", "C2");
    // Revalidated: an exhaustive, edit-aware listing covers m1..m3.
    fx.list(
        vec![m(1), m(2), m(3)],
        T0,
        Some(newest_proof(ListStart::At(T0))),
    );
    // Never revalidated: a row only seen once, without a proof.
    fx.list_scope(Scope::Flat, vec![m(20)], T0, None);
    fx.offer(
        &other,
        Observation::Rows {
            rows: vec![Incoming::new(m(30), Scope::Main)],
            scope: None,
            observed_ms: T0,
        },
    );
    let mut events = fx.cache.subscribe_events(64);
    push_delete(&fx, "m3", T0 + 1);
    // Two days on: the one-day channel's row has aged out; nothing else has.
    fx.clock.set(T0 + 2 * DAY_MS);
    fx.cache.maintain(Maintenance::Hourly);
    fx.settle();
    assert!(fx
        .cache
        .newest(&other, &Scope::Main, 10)
        .served()
        .expect("served")
        .is_empty());
    assert!(content(&fx, "m20").is_some());
    assert_eq!(fx.cache.counts().served().expect("counts").tombstones, 1);
    // Eight days on: what nothing revalidated within a week is gone, and so is the tombstone.
    fx.clock.set(T0 + 8 * DAY_MS);
    fx.cache.maintain(Maintenance::Hourly);
    fx.settle();
    assert_eq!(content(&fx, "m20"), None, "never revalidated");
    assert_eq!(
        content(&fx, "m1"),
        None,
        "its covering read is more than a week old"
    );
    assert_eq!(fx.cache.counts().served().expect("counts").tombstones, 0);
    assert_eq!(fx.cache.stats().integrity_failures, 0);
    // The deletion was the message's own; the rows the age limit and the week took say nothing
    // about theirs.
    assert_eq!(
        drain(&mut events),
        [orphan("C1", "m3", None)],
        "only the deletion is told to the store"
    );
}

#[test]
fn revalidation_within_the_week_keeps_rows() {
    let fx = Fixture::new("cache-revalidate");
    fx.list(vec![m(1), m(2)], T0, Some(newest_proof(ListStart::At(T0))));
    fx.clock.set(T0 + 6 * DAY_MS);
    fx.list(
        vec![m(1), m(2)],
        T0 + 6 * DAY_MS,
        Some(newest_proof(ListStart::At(T0))),
    );
    fx.clock.set(T0 + 8 * DAY_MS);
    fx.cache.maintain(Maintenance::Hourly);
    fx.settle();
    assert_eq!(fx.ids(&Scope::Main), ids(&["m1", "m2"]));
}

/// The week takes the rows of a stretch nothing re-read within it, and the claim over that stretch
/// goes in the same pass: a claim that every message of the stretch is held, kept over rows it has
/// just deleted, would have a page served without them. The head goes too, with the rows of its
/// band.
#[test]
fn revalidation_never_leaves_a_claim_or_a_head_over_rows_it_deleted() {
    let fx = Fixture::new("cache-revalidate-claims");
    fx.list(
        vec![m(1), m(2), m(3), m(4), m(5), m(6)],
        T0 + 6 * STEP + 1_000,
        Some(newest_proof(ListStart::At(T0 + STEP))),
    );
    assert!(
        !intervals(&fx, &Scope::Main).is_empty(),
        "a claim was stamped"
    );
    let now = T0 + 8 * DAY_MS;
    fx.clock.set(now);
    fx.cache.maintain(Maintenance::Hourly);
    fx.settle();
    assert_eq!(content(&fx, "m2"), None, "the week took the row");
    assert_eq!(intervals(&fx, &Scope::Main), Vec::new(), "nor its claim");
    assert_eq!(
        fx.cache
            .head(&fx.chan, &Scope::Main)
            .served()
            .expect("served"),
        None,
        "nor the head whose band it held"
    );
    let ask = shadow::Ask::Page {
        since_ms: T0 + STEP,
        until_ms: Some(T0 + 4 * STEP),
        limit: 20,
    };
    let query = shadow::query(&ask, observe::Shape::DiscordNative, false).expect("a query");
    let view = fx
        .cache
        .shadow_view(&fx.chan, &query, &Excluded::default())
        .served()
        .expect("served");
    let facts = shadow::Facts {
        asked_ms: now + 1,
        live_fed: false,
        fed_since_ms: None,
        dropped_ms: None,
        barrier: true,
        feed: shadow::Feed::AdditionsOnly,
    };
    assert_eq!(
        shadow::decide(&ask, &view, &facts),
        shadow::Decision::Miss(shadow::Miss::Gap),
        "a page of {} rows served from a claim whose rows are gone",
        view.rows.len()
    );
}

/// A claim re-read within the week survives the pass with its rows, and one that was not goes,
/// though rows under it were seen since by a push: a claim is weakened, never invented.
#[test]
fn revalidation_keeps_a_claim_read_within_the_week_and_drops_one_that_was_not() {
    let fx = Fixture::new("cache-revalidate-some");
    fx.list(
        vec![m(1), m(2), m(3)],
        T0 + 3 * STEP + 1_000,
        Some(newest_proof(ListStart::At(T0 + STEP))),
    );
    // Six days on, the newer end is read again, and a push says m1 is there as it is.
    let later = T0 + 6 * DAY_MS;
    fx.clock.set(later);
    fx.list(
        vec![m(3), m(4), m(5), m(6)],
        later,
        Some(newest_proof(ListStart::At(T0 + 3 * STEP))),
    );
    push(&fx, m(1), true, later);
    fx.clock.set(T0 + 8 * DAY_MS);
    fx.cache.maintain(Maintenance::Hourly);
    fx.settle();
    assert_eq!(
        content(&fx, "m2"),
        None,
        "nothing re-read m2 within the week"
    );
    assert!(content(&fx, "m1").is_some(), "the push saw m1 within it");
    let claims = intervals(&fx, &Scope::Main);
    assert!(
        claims.iter().all(|claim| claim.t0_ms >= T0 + 3 * STEP),
        "only the stretch read within the week is still claimed: {claims:?}"
    );
    assert!(
        coverage::covers(&claims, T0 + 3 * STEP, T0 + 5 * STEP).is_some(),
        "{claims:?}"
    );
}

/// Twenty rows read at once; an hour later (a message edited upstream meanwhile, on a feed that
/// carries no edits) a read of the newest two. The head is fresh again, but a window of twenty
/// rests on the claim from an hour before, and is not served as fresh.
#[test]
fn a_short_newest_read_never_makes_an_older_claim_fresh() {
    let fx = Fixture::new("cache-short-fresh");
    let first = T0 + 20 * STEP + 1_000;
    fx.clock.set(first);
    fx.list(
        (1..=20).map(m).collect(),
        first,
        Some(newest_proof(ListStart::At(T0 + STEP))),
    );
    let later = first + 3_600_000;
    fx.clock.set(later);
    fx.list(
        vec![m(19), m(20)],
        later,
        Some(newest_proof(ListStart::At(T0 + 19 * STEP))),
    );
    let decide = |limit: usize| {
        let ask = shadow::Ask::Window {
            consumer: shadow::Consumer::Digest,
            limit,
        };
        let query = shadow::query(&ask, observe::Shape::DiscordNative, false).expect("a query");
        let view = fx
            .cache
            .shadow_view(&fx.chan, &query, &Excluded::default())
            .served()
            .expect("served");
        let facts = shadow::Facts {
            asked_ms: later + 5_000,
            live_fed: false,
            fed_since_ms: None,
            dropped_ms: None,
            barrier: true,
            feed: shadow::Feed::AdditionsOnly,
        };
        shadow::decide(&ask, &view, &facts)
    };
    assert_eq!(
        decide(20),
        shadow::Decision::Miss(shadow::Miss::StaleHead),
        "twenty rows served as fresh, the oldest last read an hour before"
    );
    assert_eq!(decide(2), shadow::Decision::Serve, "the two re-read are");
}

// ---- the unsettled band ------------------------------------------------------------------------

/// Every read of a scope's newest end that is the latest yet records its time and where its listing
/// began, and vouches for the rows of the band it listed: their memberships of the scope record its
/// start, and their times move up to it. A row of the band it did not list keeps its older vouch
/// and time; a read that began earlier and lands late moves neither the head nor either, and
/// vouches for nothing, whatever newer row it carries.
#[test]
fn only_the_latest_read_of_the_newest_end_vouches_for_the_band() {
    let fx = Fixture::new("cache-band-vouch");
    let proof = Some(newest_proof(ListStart::At(T0 + STEP)));
    // Written thirty seconds before m6: inside the band of any head at m6.
    let posted = message("b1", "ada", "posted and deleted", T0 + 6 * STEP - 30_000);
    let rows = || (1..=6).map(m).collect::<Vec<_>>();
    let first = T0 + 7 * STEP;
    let mut with_b1 = rows();
    with_b1.push(posted.clone());
    fx.list(with_b1, first, proof);
    // A minute later b1 is gone, and the latest read lists the channel without it.
    let second = first + 60_000;
    fx.list(rows(), second, proof);
    let head = fx
        .cache
        .head(&fx.chan, &Scope::Main)
        .served()
        .expect("served")
        .expect("a head");
    let observed = |id: &str| held(&fx, id).expect("held").observed_ms;
    assert!(
        held(&fx, "b1").is_some(),
        "inside the band an absence proves nothing yet"
    );
    assert_eq!(observed("b1"), first, "not vouched for by the latest read");
    assert_eq!(observed("m6"), second, "vouched for by the latest read");
    assert_eq!(
        observed("m3"),
        first,
        "below the band a claim holds it, and nothing moved"
    );
    // A read that began before the second one, carrying a newer message and b1, lands now.
    let mut late = rows();
    late.push(posted);
    late.push(m(7));
    fx.list(late, first + 30_000, proof);
    assert_eq!(
        fx.cache
            .head(&fx.chan, &Scope::Main)
            .served()
            .expect("served"),
        Some(head),
        "the late read moved the head"
    );
    assert_eq!(observed("b1"), first);
    assert_eq!(observed("m7"), first + 30_000);
    // What a newest page of five would be answered with holds m7 and b1: neither is vouched for.
    let ask = shadow::Ask::Timeline {
        view: crate::threads::TimelineView::Main,
        thread: None,
        limit: 5,
    };
    let query = shadow::query(&ask, observe::Shape::DiscordNative, false).expect("a query");
    let view = fx
        .cache
        .shadow_view(&fx.chan, &query, &Excluded::default())
        .served()
        .expect("served");
    assert_eq!(view.head_checked_ms, Some(second));
    assert_eq!(view.head_checked_from_ms, Some(T0 + STEP));
    let vouched = |id: &str| {
        view.rows
            .iter()
            .find(|row| row.message.id.as_str() == id)
            .expect("read")
            .vouched_ms
    };
    assert_eq!(
        (vouched("b1"), vouched("m6"), vouched("m7")),
        (Some(first), Some(second), None)
    );
    let facts = shadow::Facts {
        asked_ms: second + 1_000,
        live_fed: false,
        fed_since_ms: None,
        dropped_ms: None,
        barrier: true,
        feed: shadow::Feed::AdditionsOnly,
    };
    assert_eq!(
        shadow::decide(&ask, &view, &facts),
        shadow::Decision::Miss(shadow::Miss::Gap)
    );
}

// ---- what the store's summaries must follow -----------------------------------------------------

fn drain(events: &mut tokio::sync::mpsc::Receiver<WriterEvent>) -> Vec<WriterEvent> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

fn orphan(channel: &str, message: &str, live: Option<&str>) -> WriterEvent {
    WriterEvent::SummaryOrphan {
        channel_id: ChannelId(channel.to_owned()),
        message_id: mid(message),
        live_hash: live.map(crate::summarize::content_hash),
    }
}

fn erased(channel: &str) -> WriterEvent {
    WriterEvent::ChannelErased {
        channel_id: ChannelId(channel.to_owned()),
    }
}

#[test]
fn a_deletion_and_newer_text_are_told_to_the_store_and_nothing_else_is() {
    let fx = Fixture::new("cache-events");
    let mut events = fx.cache.subscribe_events(64);
    fx.list(
        vec![m(1), m(2), m(3), m(4)],
        T0 + DAY_MS,
        Some(newest_proof(ListStart::At(T0))),
    );
    assert_eq!(
        drain(&mut events),
        [],
        "a read of what the cache did not hold"
    );

    // An edit pushed later: the text it says now.
    let edited = Message {
        content: "body number 2, edited".to_owned(),
        ..m(2)
    };
    push(&fx, edited.clone(), true, T0 + DAY_MS + 1);
    // The same text again, and a snippet of a read's text: nothing changes, nothing is told.
    push(&fx, m(3), true, T0 + DAY_MS + 2);
    let cut = Message {
        content: "body…".to_owned(),
        ..m(4)
    };
    push(&fx, cut, true, T0 + DAY_MS + 3);
    // Deletions: of a row held, and of one never held.
    push_delete(&fx, "m1", T0 + DAY_MS + 4);
    push_delete(&fx, "m99", T0 + DAY_MS + 5);
    assert_eq!(
        drain(&mut events),
        [
            orphan("C1", "m2", Some("body number 2, edited")),
            orphan("C1", "m1", None),
            orphan("C1", "m99", None),
        ]
    );

    // A later exhaustive read that lacks m3: gone upstream, and told so. It carries m2 as edited,
    // which tells nothing new.
    fx.clock.set(T0 + 2 * DAY_MS);
    fx.list(
        vec![edited, m(4), m(40)],
        T0 + 2 * DAY_MS,
        Some(newest_proof(ListStart::At(T0))),
    );
    assert_eq!(drain(&mut events), [orphan("C1", "m3", None)]);
    let stats = fx.cache.stats();
    assert_eq!((stats.orphans_sent, stats.orphans_dropped), (4, 0));
}

#[test]
fn an_erased_channel_is_told_once_and_a_channel_the_file_never_named_is_not() {
    let fx = Fixture::new("cache-events-erase");
    let mut events = fx.cache.subscribe_events(64);
    let other = ChanKey::new("p", "C2");
    fx.list(vec![m(1)], T0, None);
    // Coverage, and no rows: still a channel the file names.
    fx.offer(
        &other,
        Observation::Listing(Listing {
            scope: Scope::Main,
            rows: Vec::new(),
            observed_ms: T0,
            proof: None,
        }),
    );
    fx.offer(
        &other,
        Observation::Deleted {
            ids: vec![mid("m50")],
            observed_ms: T0,
        },
    );
    assert_eq!(drain(&mut events), [orphan("C2", "m50", None)]);
    fx.cache.retain_only(RouteSnapshot::new(
        [ChanKey::new("p", "C3")],
        ["p".to_owned()],
    ));
    fx.settle();
    let mut told = drain(&mut events);
    told.sort_by_key(|event| format!("{event:?}"));
    assert_eq!(told, [erased("C1"), erased("C2")]);
    fx.cache
        .erase_channels(&[ChanKey::new("p", "C3"), fx.chan.clone()]);
    fx.settle();
    assert_eq!(
        drain(&mut events),
        [],
        "nothing left to erase, and nothing told"
    );
}

#[test]
fn a_full_queue_drops_events_and_counts_them_and_a_file_erase_tells_nothing() {
    let fx = Fixture::new("cache-events-full");
    let mut events = fx.cache.subscribe_events(1);
    fx.list(
        vec![m(1), m(2), m(3)],
        T0,
        Some(newest_proof(ListStart::At(T0))),
    );
    push_delete(&fx, "m1", T0 + 1);
    push_delete(&fx, "m2", T0 + 2);
    let stats = fx.cache.stats();
    assert_eq!((stats.orphans_sent, stats.orphans_dropped), (1, 1));
    assert_eq!(drain(&mut events), [orphan("C1", "m1", None)]);
    fx.cache.erase_file(true).expect("erased and reopened");
    fx.settle();
    assert_eq!(
        drain(&mut events),
        [],
        "erasing the file says nothing about any message"
    );
}

// ---- search (#521 server-side-search) ----------------------------------------------------------

#[test]
fn a_cache_search_matches_with_the_shared_language_and_says_how_far_back_it_looked() {
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::new("cache-search");
    let first = T0 + 10 * STEP + 1_000;
    fx.clock.set(first);
    let mut rows: Vec<Message> = (1..=6).map(m).collect();
    rows[1].content = "Meet at the Café".to_owned();
    rows[4].content = "the handoff is written".to_owned();
    fx.list(rows, first, Some(newest_proof(ListStart::At(T0 + STEP))));
    fx.list_scope(
        Scope::Thread("m3".to_owned()),
        vec![reply("r1", "m3", "a cafe reply", T0 + 3 * STEP + 500)],
        first,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    let head = fx
        .cache
        .head(&fx.chan, &Scope::Main)
        .served()
        .expect("served")
        .expect("a head");
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let search = |query: &str, view: SearchView, limit: usize, budget: usize| {
        let query = crate::search_query::parse(query);
        let request = SearchRequest {
            query: &query,
            view,
            from_ms: i64::MIN,
            below_ms: i64::MAX,
            limit,
            budget,
            day_start_ms: &day,
            pinned_ids: &std::collections::HashSet::new(),
            manual_labels: &std::collections::HashMap::new(),
            excluded: &Excluded::default(),
            transcripts: &Excluded::default(),
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
    };
    let hit_ids = |hits: &[CachedMessage]| -> Vec<String> {
        hits.iter().map(|h| h.message.id.0.clone()).collect()
    };

    // Accents and infixes, newest first, every row tested, and the horizon down to the claim.
    let whole = search("cafe OR andoff", SearchView::Main, 10, 100);
    assert_eq!(hit_ids(&whole.hits), ids(&["m5", "m2"]));
    assert_eq!((whole.examined, whole.resume_below_ms), (6, None));
    let horizon = whole.horizon.expect("a horizon");
    assert_eq!(
        (horizon.from_ms, horizon.to_ms),
        (T0 + STEP, head.settled_top())
    );
    assert!(!horizon.at_age_limit);
    assert_eq!(
        whole.searched_back_to_ms(i64::MIN, i64::MAX),
        Some(T0 + STEP)
    );

    // All brings the replies the cache holds; Main does not; in:thread picks them out.
    assert_eq!(
        hit_ids(&search("cafe", SearchView::All, 10, 100).hits),
        ids(&["r1", "m2"])
    );
    assert_eq!(
        hit_ids(&search("cafe", SearchView::Main, 10, 100).hits),
        ids(&["m2"])
    );
    assert_eq!(
        hit_ids(&search("cafe in:thread", SearchView::All, 10, 100).hits),
        ids(&["r1"])
    );

    // A budget or a limit stops it, and it says where to go on and how far it can vouch.
    let budgeted = search("cafe OR andoff", SearchView::Main, 10, 3);
    assert_eq!(hit_ids(&budgeted.hits), ids(&["m5"]));
    assert_eq!(budgeted.resume_below_ms, Some(T0 + 4 * STEP));
    assert_eq!(
        budgeted.searched_back_to_ms(i64::MIN, i64::MAX),
        Some(T0 + 4 * STEP)
    );
    let limited = search("cafe OR andoff", SearchView::Main, 1, 100);
    assert_eq!(
        (limited.examined, limited.resume_below_ms),
        (2, Some(T0 + 5 * STEP))
    );
    // Nothing tested vouches for nothing, and a search starting below the horizon says nothing.
    for zero in [
        search("cafe", SearchView::Main, 0, 100),
        search("cafe", SearchView::Main, 10, 0),
    ] {
        assert!(zero.hits.is_empty());
        assert_eq!(zero.resume_below_ms, Some(i64::MAX));
        assert_eq!(zero.searched_back_to_ms(i64::MIN, i64::MAX), None);
    }
    assert_eq!(whole.searched_back_to_ms(i64::MIN, T0 + STEP), None);

    // No search vouches for nothing.
    let empty = search("  ", SearchView::Main, 10, 100);
    assert!(empty.hits.is_empty());
    assert_eq!(empty.searched_back_to_ms(i64::MIN, i64::MAX), None);
}

#[test]
fn a_search_finds_a_reply_observed_before_a_channel_drop_and_flags_it_stale() {
    // `#1533 vibe-talk-record-completeness`, test case 1 in miniature: the owner's reply
    // "I'd also like collapsable sections..." (thread of "TODO: Discuss mode feedback") was
    // held whole, then a later channel-wide drop (an offer left out, naming no row) made
    // search withhold it as "thread in doubt" forever, because thread scopes are re-read
    // only when opened. Fixed instants only: the fixture clock never reads the wall clock.
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::new("cache-search-stale");
    let first = T0 + 10 * STEP + 1_000;
    fx.clock.set(first);
    let mut rows: Vec<Message> = (1..=3).map(m).collect();
    rows[2].content = "TODO: Discuss mode feedback".to_owned();
    fx.list(rows, first, Some(newest_proof(ListStart::At(T0 + STEP))));
    fx.list_scope(
        Scope::Thread("m3".to_owned()),
        vec![reply(
            "r1",
            "m3",
            "collapsable sections inside the summary",
            T0 + 3 * STEP + 500,
        )],
        first,
        Some(newest_proof(ListStart::ScopeStart)),
    );
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let query = crate::search_query::parse("collapsable");
    let request = SearchRequest {
        query: &query,
        view: SearchView::All,
        from_ms: i64::MIN,
        below_ms: i64::MAX,
        limit: 10,
        budget: 100,
        day_start_ms: &day,
        pinned_ids: &std::collections::HashSet::new(),
        manual_labels: &std::collections::HashMap::new(),
        excluded: &Excluded::default(),
        transcripts: &Excluded::default(),
    };
    let clean = fx
        .cache
        .search(&fx.chan, &request)
        .served()
        .expect("served");
    assert_eq!(clean.hits.len(), 1, "held before any drop");
    assert_eq!(
        (clean.stale, clean.withheld, clean.dropped_ms),
        (0, 0, None)
    );

    // A channel-wide drop after the reply was seen: the reply is found, flagged stale with
    // the drop's time — never hidden, and never shown as vouched-for either.
    fx.clock.set(first + STEP);
    fx.cache.mark_suspect_reason(&fx.chan, "queue_or_budget");
    assert!(fx.cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert_eq!(
        fx.cache.last_drop_reason(&fx.chan),
        Some("queue_or_budget"),
        "the mark names its cause"
    );
    let flagged = fx
        .cache
        .search(&fx.chan, &request)
        .served()
        .expect("served");
    assert_eq!(
        flagged.hits.len(),
        1,
        "the owner's reply is still found: {flagged:?}"
    );
    assert_eq!(flagged.hits[0].message.id.0, "r1");
    assert_eq!(flagged.stale, 1);
    assert_eq!(flagged.dropped_ms, Some(first + STEP));
    assert_eq!(flagged.withheld, 0);

    // A thread whose access is truly in doubt is still withheld, drop or no drop.
    fx.cache
        .block_scope(&fx.chan, &Scope::Thread("m3".to_owned()));
    let doubted = fx
        .cache
        .search(&fx.chan, &request)
        .served()
        .expect("served");
    assert!(doubted.hits.is_empty(), "{doubted:?}");
    assert_eq!(doubted.withheld, 1);
    fx.cache
        .unblock(&fx.chan, Some(&Scope::Thread("m3".to_owned())));
}

#[test]
fn a_cache_search_takes_rare_terms_from_the_index_once_every_text_is_folded() {
    // `#604 server-side-search`: the folded column and the LIKE path over the trigram index.
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::new("cache-search-index");
    let first = T0 + 400 * STEP;
    fx.clock.set(first);
    let mut rows: Vec<Message> = (1..=300).map(m).collect();
    rows[10].content = "Meet the ZEBRAcrossing at the Café".to_owned();
    rows[200].content = "zebracrossing again".to_owned();
    rows[50].content = "Η ΟΔΟΣ of the kingfisher, see C:\\path\\to\\nest".to_owned();
    // Longer than the column keeps: "quokka" lies past the cap.
    rows[120].content = format!("{} quokka", "filler ".repeat(1_400));
    fx.list(rows, first, Some(newest_proof(ListStart::At(T0 + STEP))));
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let search = |query: &str| {
        let query = crate::search_query::parse(query);
        let request = SearchRequest {
            query: &query,
            view: SearchView::Main,
            from_ms: i64::MIN,
            below_ms: i64::MAX,
            limit: 50,
            budget: 1_000,
            day_start_ms: &day,
            pinned_ids: &std::collections::HashSet::new(),
            manual_labels: &std::collections::HashMap::new(),
            excluded: &Excluded::default(),
            transcripts: &Excluded::default(),
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
    };
    let hit_ids = |hits: &[CachedMessage]| -> Vec<String> {
        hits.iter().map(|h| h.message.id.0.clone()).collect()
    };
    fx.cache.maintain(Maintenance::RebuildSearchText);
    assert!(fx.cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(fx.cache.search_text_current());
    let folded = sql_count(
        &fx.cache,
        "SELECT COUNT(*) FROM message WHERE search_text = 'ada meet the zebracrossing at the cafe'",
    );
    assert_eq!(
        folded, 1,
        "the column is the folded haystack, raw content left out"
    );

    // Rare terms: the index offers the candidates, and only those are tested.
    let rare = search("ZEBRACROSSING");
    assert!(rare.indexed);
    assert_eq!(hit_ids(&rare.hits), ids(&["m201", "m11"]));
    assert_eq!((rare.examined, rare.resume_below_ms), (2, None));
    assert_eq!(
        rare.searched_back_to_ms(i64::MIN, i64::MAX),
        Some(T0 + STEP),
        "every row vouched for"
    );
    let both = search("cafe zebra -again");
    assert!(both.indexed, "a word and a minus: the word drives");
    assert_eq!(hit_ids(&both.hits), ids(&["m11"]));

    // What the index cannot drive scans, with the same answers.
    let common = search("body");
    assert!(!common.indexed, "a term in most rows");
    assert_eq!(
        (common.hits.len(), common.examined),
        (50, 50),
        "stopped at its limit"
    );
    let short = search("ca zebracrossing");
    assert!(short.indexed, "the short term is left to the match");
    assert_eq!(hit_ids(&short.hits), ids(&["m11"]));
    let either = search("zebracrossing OR nothinglikeit");
    assert!(!either.indexed, "no term every match must hold");
    assert_eq!(hit_ids(&either.hits), ids(&["m201", "m11"]));
    let wild = search("zebra%");
    assert!(!wild.indexed, "a LIKE wildcard in the term");
    assert!(wild.hits.is_empty());

    // Greek with its final sigma, a phrase with a space, a backslash, several terms at once.
    for query in [
        "οδος",
        "\"the kingfisher\"",
        "path\\to",
        "kingfisher οδοσ \"c:\\path\"",
    ] {
        let found = search(query);
        assert!(found.indexed, "{query}: not driven by the index");
        assert_eq!(hit_ids(&found.hits), ids(&["m51"]), "{query}");
    }
    // A term past the cap is found by neither path, and the index path says a row may hide one.
    let capped = search("quokka");
    assert!(capped.indexed && capped.hits.is_empty());
    assert_eq!(
        capped.capped, 1,
        "the capped row in the stretch is counted, though never tested"
    );
}

#[test]
fn a_dated_cache_search_never_reads_a_row_outside_its_window_on_either_path() {
    // `#2425 vibe-talk-search-date-filter`: the query's dates bound the rows in SQL, so a row
    // outside `[from_ms, below_ms)` is neither read nor tested nor counted in `examined`, on the
    // index path and on the scan alike, and a search that reaches the window's floor says so.
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::new("cache-search-window");
    let first = T0 + 400 * STEP;
    fx.clock.set(first);
    let mut rows: Vec<Message> = (1..=300).map(m).collect();
    rows[10].content = "the zebracrossing, long ago".to_owned();
    rows[200].content = "zebracrossing again, lately".to_owned();
    fx.list(rows, first, Some(newest_proof(ListStart::At(T0 + STEP))));
    fx.cache.maintain(Maintenance::RebuildSearchText);
    assert!(fx.cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(fx.cache.search_text_current());
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let at = |i: i64| T0 + i * STEP;
    let search = |query: &str, from_ms: i64, below_ms: i64, budget: usize| {
        let query = crate::search_query::parse(query);
        let request = SearchRequest {
            query: &query,
            view: SearchView::Main,
            from_ms,
            below_ms,
            limit: 500,
            budget,
            day_start_ms: &day,
            pinned_ids: &std::collections::HashSet::new(),
            manual_labels: &std::collections::HashMap::new(),
            excluded: &Excluded::default(),
            transcripts: &Excluded::default(),
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
    };
    let hit_ids = |hits: &[CachedMessage]| -> Vec<String> {
        hits.iter().map(|h| h.message.id.0.clone()).collect()
    };

    // The index path: the old zebra row is never a candidate, so it is never tested.
    let rare = search("zebracrossing", at(100), i64::MAX, 1_000);
    assert!(rare.indexed);
    assert_eq!(hit_ids(&rare.hits), ids(&["m201"]));
    assert_eq!((rare.examined, rare.resume_below_ms), (1, None));
    assert_eq!(
        rare.searched_back_to_ms(at(100), i64::MAX),
        Some(at(100)),
        "it vouches for its window, never below it"
    );

    // The scan: only the window's rows are read, newest first, and it stops at the floor.
    let recent = search("body", at(291), i64::MAX, 1_000);
    assert!(!recent.indexed);
    assert_eq!(recent.examined, 10, "m291..m300 and nothing older");
    assert_eq!(recent.hits.len(), 10);
    assert_eq!(
        recent.resume_below_ms, None,
        "the window's floor is the end"
    );
    let closed = search("body", at(100), at(110), 1_000);
    assert_eq!(closed.examined, 10, "m100..m109");
    assert_eq!(
        hit_ids(&closed.hits).first().map(String::as_str),
        Some("m109")
    );
    assert_eq!(
        hit_ids(&closed.hits).last().map(String::as_str),
        Some("m100")
    );

    // The budget is spent inside the window: a small one stops there, and the next search,
    // below where it stopped, goes on inside the same window.
    let budgeted = search("body", at(100), i64::MAX, 50);
    assert_eq!(budgeted.examined, 50);
    let resume = budgeted.resume_below_ms.expect("more inside the window");
    assert_eq!(resume, at(251));
    let rest = search("body", at(100), resume, 1_000);
    assert_eq!(rest.examined, 151, "m100..m250: the window, never past it");
    assert_eq!(rest.resume_below_ms, None);

    // An empty window reads nothing at all.
    let empty = search("body", at(110), at(100), 1_000);
    assert!(empty.hits.is_empty());
    assert_eq!((empty.examined, empty.resume_below_ms), (0, None));
}

#[test]
fn a_cache_search_for_label_pinned_reads_the_pin_set_alone() {
    // `#1853`: `label:pinned` matches the caller's pin set, never a hashtag:
    // m3's text says #pinned (reserved, no label) and m2 is pinned with no
    // hashtag at all; only m2 may hit, and -label:pinned must exclude it.
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::new("cache-search-label-pinned");
    let first = T0 + 100 * STEP;
    fx.clock.set(first);
    let mut rows: Vec<Message> = (1..=5).map(m).collect();
    rows[2].content = "kept for later #pinned".to_owned();
    rows[3].content = "about #kvm".to_owned();
    fx.list(rows, first, Some(newest_proof(ListStart::At(T0 + STEP))));
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let pins: std::collections::HashSet<String> = ["m2".to_owned()].into_iter().collect();
    let search = |query: &str| {
        let query = crate::search_query::parse(query);
        let request = SearchRequest {
            query: &query,
            view: SearchView::Main,
            from_ms: i64::MIN,
            below_ms: i64::MAX,
            limit: 50,
            budget: 1_000,
            day_start_ms: &day,
            pinned_ids: &pins,
            manual_labels: &std::collections::HashMap::new(),
            excluded: &Excluded::default(),
            transcripts: &Excluded::default(),
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
    };
    let hit_ids = |hits: &[CachedMessage]| -> Vec<String> {
        hits.iter().map(|h| h.message.id.0.clone()).collect()
    };
    assert_eq!(hit_ids(&search("label:pinned").hits), ids(&["m2"]));
    assert_eq!(
        hit_ids(&search("-label:pinned").hits),
        ids(&["m5", "m4", "m3", "m1"])
    );
    assert_eq!(hit_ids(&search("label:kvm").hits), ids(&["m4"]));
}

#[test]
fn a_cache_search_horizon_stops_at_the_age_limit() {
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::with_limits(
        "cache-search-age",
        Limits {
            max_days: 1,
            ..Limits::default()
        },
    );
    let first = T0 + 10 * STEP + 1_000;
    fx.clock.set(first);
    fx.list(
        (1..=6).map(m).collect(),
        first,
        Some(newest_proof(ListStart::At(T0 + STEP))),
    );
    let query = crate::search_query::parse("body");
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let horizon_at = |now: i64| {
        fx.clock.set(now);
        let request = SearchRequest {
            query: &query,
            view: SearchView::Main,
            from_ms: i64::MIN,
            below_ms: i64::MAX,
            limit: 100,
            budget: 100,
            day_start_ms: &day,
            pinned_ids: &std::collections::HashSet::new(),
            manual_labels: &std::collections::HashMap::new(),
            excluded: &Excluded::default(),
            transcripts: &Excluded::default(),
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
            .horizon
    };
    // A day after the third message the claim still starts at T0 + STEP, but rows older than a
    // day may be gone, so the horizon is the age limit.
    let horizon = horizon_at(T0 + 3 * STEP + DAY_MS).expect("a horizon");
    assert!(horizon.at_age_limit);
    assert_eq!(horizon.from_ms, T0 + 3 * STEP);
    // Once the limit passes the head's settled top, nothing held is vouched for.
    assert_eq!(horizon_at(T0 + 8 * STEP + DAY_MS), None);
}

#[test]
fn a_cache_search_stops_only_on_a_whole_millisecond() {
    use super::search::{SearchRequest, SearchView};
    // A provider that stamps whole seconds gives many rows one millisecond. A search stopped by
    // its limit or its budget among them must test them all, or a continuation below that
    // millisecond would skip the rest and still vouch for them.
    let fx = Fixture::new("cache-search-ties");
    let first = T0 + 10 * STEP + 1_000;
    fx.clock.set(first);
    let at = T0 + 3 * STEP;
    let rows = vec![
        message("a", "ada", "match one", at),
        message("b", "ada", "match two", at),
        message("c", "ada", "match three", at),
        message("d", "ada", "match older", T0 + 2 * STEP),
    ];
    fx.list(rows, first, Some(newest_proof(ListStart::At(T0 + STEP))));
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let query = crate::search_query::parse("match");
    let run = |below_ms: i64, limit: usize, budget: usize| {
        let request = SearchRequest {
            query: &query,
            view: SearchView::Main,
            from_ms: i64::MIN,
            below_ms,
            limit,
            budget,
            day_start_ms: &day,
            pinned_ids: &std::collections::HashSet::new(),
            manual_labels: &std::collections::HashMap::new(),
            excluded: &Excluded::default(),
            transcripts: &Excluded::default(),
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
    };
    for (limit, budget) in [(1, 100), (100, 1)] {
        let first_page = run(i64::MAX, limit, budget);
        assert_eq!(first_page.hits.len(), 3, "limit {limit}, budget {budget}");
        assert_eq!(first_page.resume_below_ms, Some(at));
        let second = run(at, limit, budget);
        let ids: Vec<String> = second.hits.iter().map(|h| h.message.id.0.clone()).collect();
        assert_eq!(ids, vec!["d".to_owned()], "limit {limit}, budget {budget}");
        assert_eq!(second.resume_below_ms, None);
    }
}

#[tokio::test]
async fn a_classed_search_spends_its_budget_and_slots_only_on_what_it_hands_out() {
    // `#3468`, on both search paths. Nothing here hands the search a class
    // it didn't earn: the copy holds a weekly title, a trace whose whole
    // rows carry its class beside a renamed root, and threadless roots of
    // both kinds, and `classification_from_copy` derives every set the
    // request binds. The definition answers stand newest, so a filter
    // after either the budget or the limit would show immediately.
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::new("cache-search-classed");
    let at = |n: i64| T0 + n * 1_000;
    fx.clock.set(at(800));
    let class = carried_class("liaison");
    let reply_in = |id: &str, thread: &str, root: &str, content: &str, when: i64| {
        let mut row = reply(id, thread, content, when);
        row.thread.as_mut().expect("thread").root_message_id = Some(mid(root));
        row
    };
    let mut rows: Vec<Message> = (1..=600_i64)
        .map(|n| message(&format!("f{n}"), "ada", &format!("body number {n}"), at(n)))
        .collect();
    rows.extend([
        message("o1", "ada", "quokkacrossing one", at(700)),
        message("o2", "ada", "quokkacrossing two", at(701)),
        classed(
            threaded_root("trace-root", "trace", "liaison's day, renamed", at(702), 3),
            class.clone(),
        ),
        threaded_root(
            "blocked-root",
            "blocked",
            "ordinary blocked root",
            at(706),
            1,
        ),
        threaded_root(
            "weekly-root",
            "weekly",
            &crate::system_threads::glossary_definition_title("2026-12-21"),
            at(709),
            4,
        ),
        // Threadless roots of both kinds, newest of all: no thread column,
        // no record, and only their own titles to class them by.
        message(
            "weekly-bare",
            "vibe-talk",
            &crate::system_threads::glossary_definition_title("2026-12-28"),
            at(714),
        ),
        message(
            "trace-bare",
            "liaison",
            "coordx main session trace, 2026-12-25 ET",
            at(715),
        ),
    ]);
    fx.list(rows, at(800), Some(newest_proof(ListStart::At(at(1)))));
    fx.list_scope(
        Scope::Thread("trace".to_owned()),
        (703..=705_i64)
            .map(|n| {
                classed(
                    reply_in(
                        &format!("trace-{n}"),
                        "trace",
                        "trace-root",
                        &format!("quokkacrossing entry {n}"),
                        at(n),
                    ),
                    class.clone(),
                )
            })
            .collect(),
        at(800),
        Some(newest_proof(ListStart::ScopeStart)),
    );
    fx.list_scope(
        Scope::Thread("blocked".to_owned()),
        vec![reply_in(
            "blocked-reply",
            "blocked",
            "blocked-root",
            "quokkacrossing in doubt",
            at(707),
        )],
        at(800),
        Some(newest_proof(ListStart::ScopeStart)),
    );
    let mut answers: Vec<Message> = (710..=712_i64)
        .map(|n| {
            reply_in(
                &format!("answer-{n}"),
                "weekly",
                "weekly-root",
                &format!("quokkacrossing answer {n}"),
                at(n),
            )
        })
        .collect();
    // Past the index text's cap, and newest in the weekly thread, so a
    // shown search may have missed it and a hidden one mayn't claim it.
    answers.push(reply_in(
        "answer-capped",
        "weekly",
        "weekly-root",
        &format!("{} quokkacrossing", "filler ".repeat(1_400)),
        at(713),
    ));
    fx.list_scope(
        Scope::Thread("weekly".to_owned()),
        answers,
        at(800),
        Some(newest_proof(ListStart::ScopeStart)),
    );
    fx.offer(
        &fx.chan,
        Observation::Push {
            push: Push::Upsert {
                message: Box::new(Incoming::new(
                    message("partial-hit", "ada", "quokkacrossing snippet", at(708)),
                    Scope::Main,
                )),
                update: false,
                partial: true,
            },
            observed_ms: at(800),
        },
    );
    fx.cache
        .block_scope(&fx.chan, &Scope::Thread("blocked".to_owned()));
    fx.cache.maintain(Maintenance::RebuildSearchText);
    assert!(fx.cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(fx.cache.search_text_current());

    let view = classification_from_copy(&fx).await;
    assert!(
        view.is_system("weekly"),
        "the copy didn't class the weekly thread"
    );
    assert!(
        view.is_transcript("trace"),
        "the copy didn't class the trace"
    );
    assert!(
        view.excluded_system(false).contains_root("weekly-bare"),
        "the threadless weekly root isn't in the hidden set"
    );
    assert!(
        view.transcript_rows().contains_root("trace-bare"),
        "the threadless trace root isn't in the transcript set"
    );
    let hidden = view.excluded_system(false);
    let shown = view.excluded_system(true);
    let transcripts = view.transcript_rows();
    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let search = |query: &str, limit: usize, budget: usize, excluded: &Excluded| {
        let query = crate::search_query::parse(query);
        let request = SearchRequest {
            query: &query,
            view: SearchView::All,
            from_ms: i64::MIN,
            below_ms: i64::MAX,
            limit,
            budget,
            day_start_ms: &day,
            pinned_ids: &std::collections::HashSet::new(),
            manual_labels: &std::collections::HashMap::new(),
            excluded,
            transcripts: &transcripts,
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
    };
    let hit_ids = |hits: &[CachedMessage]| -> Vec<String> {
        hits.iter().map(|h| h.message.id.0.clone()).collect()
    };

    // The index path. Hidden, the limit fills with ordinary hits below
    // every classed and withheld match, and the traces take their own two.
    let found = search("quokkacrossing", 2, 100, &hidden);
    assert!(found.indexed, "the rare term didn't take the index");
    assert_eq!(hit_ids(&found.hits), ids(&["o2", "o1"]));
    assert_eq!(
        hit_ids(&found.transcript_hits),
        ids(&["trace-705", "trace-704"])
    );
    assert_eq!(
        (found.examined, found.withheld, found.capped),
        (7, 2, 0),
        "a hidden candidate was tested, a withheld match took a slot, or \
         the capped answer counted as a hit the answer may have missed"
    );
    // Shown, the answers stand where they stand and take the slots, so the
    // stretch stops before any trace and the capped answer counts.
    let found = search("quokkacrossing", 2, 100, &shown);
    assert!(found.indexed);
    assert_eq!(hit_ids(&found.hits), ids(&["answer-712", "answer-711"]));
    assert!(found.transcript_hits.is_empty(), "{found:?}");
    assert_eq!((found.examined, found.withheld, found.capped), (2, 0, 1));
    assert_eq!(found.resume_below_ms, Some(at(711)));
    // The budget is rows the answer may hand out, on the index too: three
    // candidates reach past the whole weekly thread.
    let found = search("quokkacrossing", 10, 3, &hidden);
    assert!(found.indexed);
    assert_eq!((found.examined, found.withheld), (3, 2));
    assert_eq!(hit_ids(&found.transcript_hits), ids(&["trace-705"]));
    assert_eq!(found.resume_below_ms, Some(at(705)));

    // The scan answers the same way, threadless trace root tested and all.
    let found = search("quokkacrossing OR nothinglikeit", 2, 1_000, &hidden);
    assert!(!found.indexed, "an OR has no term every match must hold");
    assert_eq!(hit_ids(&found.hits), ids(&["o2", "o1"]));
    assert_eq!(
        hit_ids(&found.transcript_hits),
        ids(&["trace-705", "trace-704"])
    );
    assert_eq!(found.withheld, 2);
    let found = search("quokkacrossing OR nothinglikeit", 10, 3, &hidden);
    assert!(!found.indexed);
    assert_eq!(
        found.resume_below_ms,
        Some(at(707)),
        "three scanned rows didn't reach past the weekly thread to the blocked reply"
    );

    // The threadless roots, by the titles that classed them. A hidden
    // weekly root isn't even a candidate, and a trace root nobody can
    // place from its own copy still rides in the bucket.
    let found = search("glossary", 10, 100, &hidden);
    assert!(found.hits.is_empty() && found.examined == 0, "{found:?}");
    let found = search("glossary", 10, 100, &shown);
    assert_eq!(hit_ids(&found.hits), ids(&["weekly-bare", "weekly-root"]));
    let found = search("session", 10, 100, &hidden);
    assert!(found.hits.is_empty(), "{found:?}");
    assert_eq!(hit_ids(&found.transcript_hits), ids(&["trace-bare"]));
}

// ---- around reads: `#2426 vibe-talk-sparse-loading-program`, slice A ---------------------------

/// A snowflake id written at `ms`, the `k`th of its millisecond: its time is `ms` exactly, and its
/// number orders it among the others of that millisecond.
fn snowflake(ms: i64, k: u64) -> String {
    let base: u64 = MessageId::at_time_ms(ms).0.parse().expect("a number");
    (base + k).to_string()
}

/// An around read's rows, by id.
fn around_ids(
    fx: &Fixture,
    scope: Option<Scope>,
    id: &str,
    (below, above): (usize, usize),
) -> Vec<String> {
    fx.cache
        .shadow_view(
            &fx.chan,
            &shadow::Query::Around {
                scope,
                id: id.to_owned(),
                below,
                above,
            },
            &Excluded::default(),
        )
        .served()
        .expect("served")
        .rows
        .into_iter()
        .map(|row| row.message.id.0)
        .collect()
}

#[test]
fn an_around_read_splits_a_shared_millisecond_by_the_scopes_own_order() {
    // Four messages share instant b: one with no number (first of its millisecond, as the sort
    // puts a missing number), and three snowflakes listed out of order. Around each message, for
    // every count each way, the read is exactly the window of the scope's newest order around it:
    // no row on both sides of the target, none on neither.
    let fx = Fixture::new("cache-around-ties");
    let (a, b, c) = (T0 + STEP, T0 + 2 * STEP, T0 + 3 * STEP);
    fx.list(
        vec![
            message(&snowflake(c, 1), "ada", "c", c),
            message(&snowflake(b, 3), "ada", "b3", b),
            message("named", "ada", "b0", b),
            message(&snowflake(b, 1), "ada", "b1", b),
            message(&snowflake(a, 1), "ada", "a", a),
            message(&snowflake(b, 2), "ada", "b2", b),
        ],
        T0 + 1_000,
        Some(newest_proof(ListStart::At(a))),
    );
    let order = fx.ids(&Scope::Main);
    assert_eq!(
        order,
        [
            snowflake(a, 1),
            "named".to_owned(),
            snowflake(b, 1),
            snowflake(b, 2),
            snowflake(b, 3),
            snowflake(c, 1),
        ],
        "the order newest() and below() page by"
    );
    for (at, target) in order.iter().enumerate() {
        for below in 0..=6 {
            for above in 0..=6 {
                let window = &order[at.saturating_sub(below)..(at + above + 1).min(order.len())];
                assert_eq!(
                    around_ids(&fx, Some(Scope::Main), target, (below, above)),
                    window,
                    "around {target}, {below} below and {above} above"
                );
            }
        }
    }
}

#[test]
fn an_around_read_places_its_neighbours_by_the_scope_it_names() {
    // Main holds m1..m3; Flat holds them and a reply between m2 and m3. The reply is Flat's
    // neighbour of m2 and not Main's, and Main does not hold the reply at all.
    let fx = Fixture::new("cache-around-scopes");
    let reply_at = T0 + 2 * STEP + 1_000;
    let answer = reply("r1", "m2", "a reply", reply_at);
    fx.list(vec![m(1), m(2), m(3)], T0 + 1_000, None);
    fx.list_scope(
        Scope::Flat,
        vec![m(1), m(2), answer, m(3)],
        T0 + 1_000,
        None,
    );
    assert_eq!(
        around_ids(&fx, Some(Scope::Main), "m2", (5, 5)),
        ids(&["m1", "m2", "m3"])
    );
    assert_eq!(
        around_ids(&fx, Some(Scope::Flat), "m2", (5, 5)),
        ids(&["m1", "m2", "r1", "m3"])
    );
    assert_eq!(
        around_ids(&fx, Some(Scope::Flat), "r1", (1, 1)),
        ids(&["m2", "r1", "m3"])
    );
    assert!(
        around_ids(&fx, Some(Scope::Main), "r1", (5, 5)).is_empty(),
        "Main holds no reply"
    );
    assert!(around_ids(&fx, Some(Scope::Main), "absent", (5, 5)).is_empty());
    // No scope: the message alone, wherever it is at home.
    assert_eq!(around_ids(&fx, None, "r1", (5, 5)), ids(&["r1"]));
    assert!(around_ids(&fx, None, "absent", (5, 5)).is_empty());
    // A blocked scope is not read.
    fx.cache.block_scope(&fx.chan, &Scope::Main);
    let query = shadow::Query::Around {
        scope: Some(Scope::Main),
        id: "m2".to_owned(),
        below: 5,
        above: 5,
    };
    assert_eq!(
        fx.cache.shadow_view(&fx.chan, &query, &Excluded::default()),
        Read::Blocked
    );
    fx.cache.unblock(&fx.chan, Some(&Scope::Main));
}

#[test]
fn a_coverage_hole_on_either_side_of_an_around_read_truncates_that_side() {
    // m1..m5 proven by a range read, m8..m12 by a newest read: no claim holds m5..m8, where a
    // message could stand upstream. Around m9 the older side stops at m8; around m4 the newer side
    // stops at m5. Read and proven as the sink does it.
    let fx = Fixture::new("cache-around-hole");
    fx.list(
        vec![m(8), m(9), m(10), m(11), m(12)],
        T0 + 1_000,
        Some(newest_proof(ListStart::At(T0 + 8 * STEP))),
    );
    fx.list(
        vec![m(1), m(2), m(3), m(4), m(5)],
        T0 + 1_000,
        Some(Proof {
            from: ListStart::At(T0 + STEP),
            until: ListEnd::Before(T0 + 5 * STEP + 1),
            complete: true,
            full: true,
            source: Source::Range,
        }),
    );
    let served = |id: &str, (below, above): (usize, usize)| {
        let view = fx
            .cache
            .shadow_view(
                &fx.chan,
                &shadow::Query::Around {
                    scope: Some(Scope::Main),
                    id: id.to_owned(),
                    below: below + 1,
                    above: above + 1,
                },
                &Excluded::default(),
            )
            .served()
            .expect("served");
        let at = view
            .rows
            .iter()
            .position(|row| row.message.id.as_str() == id)
            .expect("held");
        let mut older = view.rows[..at].to_vec();
        let mut newer = view.rows[at + 1..].to_vec();
        let more_older = older.len() > below;
        if more_older {
            older.remove(0);
        }
        let more_newer = newer.len() > above;
        newer.truncate(above);
        let proof = around::around(
            &view.coverage,
            view.head.as_ref(),
            None,
            &view.rows[at],
            (&older, below, more_older),
            (&newer, more_newer),
        );
        let ids: Vec<String> = older[proof.older_from..]
            .iter()
            .chain(std::iter::once(&view.rows[at]))
            .chain(&newer[..proof.newer_to])
            .map(|row| row.message.id.0.clone())
            .collect();
        (ids, proof.more_below, proof.more_above)
    };
    assert_eq!(
        served("m9", (4, 1)),
        (ids(&["m8", "m9", "m10"]), true, true),
        "the older side stops above the hole"
    );
    assert_eq!(
        served("m4", (2, 4)),
        (ids(&["m2", "m3", "m4", "m5"]), true, true),
        "the newer side stops below the hole"
    );
}

#[test]
fn around_replies_prove_a_threads_newest_replies_or_say_they_cannot() {
    // Thread `t`, rooted at m1, five replies a step apart, listed by a read of the thread from its
    // root; thread `u` holds a reply no listing stands behind.
    let fx = Fixture::new("cache-around-replies");
    let root_at = T0 + STEP;
    let replies: Vec<Message> = (1..=5)
        .map(|n| reply(&format!("t{n}"), "t", "a reply", root_at + n * STEP))
        .collect();
    let mut listed = vec![message("t", "ada", "root", root_at)];
    listed.extend(replies);
    fx.list_scope(
        Scope::Thread("t".to_owned()),
        listed,
        T0 + 1_000,
        Some(newest_proof(ListStart::At(root_at))),
    );
    fx.list_scope(
        Scope::Thread("u".to_owned()),
        vec![reply("u1", "u", "a reply", root_at + STEP)],
        T0 + 1_000,
        None,
    );
    let ask = |thread: &str, counts: Option<u64>, limit: usize| {
        fx.cache
            .around_replies(&fx.chan, thread, (&mid(thread), root_at, counts), limit)
            .served()
            .expect("served")
    };
    let ids_of = |found: AroundReplies| -> Vec<String> {
        match found {
            AroundReplies::Proven(rows) => rows.into_iter().map(|row| row.message.id.0).collect(),
            other => panic!("not proven: {other:?}"),
        }
    };
    assert_eq!(
        ids_of(ask("t", Some(5), 20)),
        ids(&["t1", "t2", "t3", "t4", "t5"])
    );
    assert_eq!(
        ids_of(ask("t", Some(5), 3)),
        ids(&["t3", "t4", "t5"]),
        "a longer thread: its newest, proven from the oldest of them"
    );
    assert_eq!(ask("u", Some(1), 20), AroundReplies::Unproven, "no listing");
    assert_eq!(
        ask("v", None, 20),
        AroundReplies::None,
        "nothing held or counted"
    );
    assert_eq!(
        ask("v", Some(2), 20),
        AroundReplies::Unproven,
        "counted, none held"
    );
    // A reply a push brought, newer than the thread's last read: the thread is no longer proven.
    fx.offer(
        &fx.chan,
        Observation::Push {
            push: Push::Upsert {
                message: Box::new(Incoming::new(
                    reply("t6", "t", "pushed", root_at + 6 * STEP),
                    Scope::Thread("t".to_owned()),
                )),
                update: false,
                partial: false,
            },
            observed_ms: T0 + 2_000,
        },
    );
    assert_eq!(ask("t", Some(6), 20), AroundReplies::Unproven);
}

#[test]
fn a_close_waits_for_a_held_inner_handle_and_the_reopen_sees_the_owed_drop() {
    let dir = crate::testing::TempDir::new("cache-close-held-inner");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0 + 7 * STEP)));
    let marked = ChanKey::new("p", "C2");
    let cache = fixtures::open(&dir, &clock, Limits::default());
    cache.retain_only(RouteSnapshot::new([marked.clone()], ["p".to_owned()]));
    assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    let stamp = cache.stamp(&marked);
    cache.offer(
        marked.clone(),
        stamp,
        Observation::Listing(Listing {
            scope: Scope::Main,
            rows: (1..=3).map(|i| Incoming::new(m(i), Scope::Main)).collect(),
            observed_ms: T0 + 7 * STEP,
            proof: Some(newest_proof(ListStart::At(T0 + STEP))),
        }),
    );
    assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    let (release, locker) = hold_write_lock(&cache);
    clock.set(T0 + 7 * STEP + 10);
    let steps = cache.stats().steps;
    cache.mark_suspect(&marked);
    wait_for("the owed drop record was tried again, and failed", || {
        cache.stats().steps > steps
    });
    release.send(()).expect("release");
    locker.join().expect("locker");
    // A handle on the writer, held across the close by another thread until told to let go.
    let held = cache.current().expect("a writer handle");
    let (let_go, let_go_rx) = mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _ = let_go_rx.recv();
        drop(held);
    });
    let (closed_tx, closed_rx) = mpsc::channel();
    let closer = std::thread::spawn(move || {
        let result = cache.close();
        let _ = closed_tx.send(result);
    });
    let_go.send(()).expect("let go");
    closed_rx
        .recv()
        .expect("the close finished")
        .expect("the cache closes");
    closer.join().expect("closer");
    holder.join().expect("holder");
    let cache = fixtures::open(&dir, &clock, Limits::default());
    cache.retain_only(RouteSnapshot::new([marked.clone()], ["p".to_owned()]));
    assert!(cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(
        cache.is_suspect(&marked),
        "the drop owed when the writer stopped was never written"
    );
}

#[test]
fn a_restart_after_close_never_sees_the_file_locked() {
    let dir = crate::testing::TempDir::new("cache-close-restart");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let cache = Arc::new(fixtures::open(&dir, &clock, Limits::default()));
    let round = Arc::clone(&cache);
    cache.close().expect("the cache closes");
    assert!(!round.is_open(), "a closed cache serves nothing");
    // The reopen meets no lock, though `round` still holds the old cache.
    let _reopened = fixtures::open(&dir, &clock, Limits::default());
    drop(round);
}

#[test]
fn a_close_past_its_backstop_names_the_held_handle_and_then_closes() {
    let dir = crate::testing::TempDir::new("cache-close-backstop");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let cache = fixtures::open(&dir, &clock, Limits::default());
    let held = cache.current().expect("a writer handle");
    let error = cache
        .close_within(Duration::from_millis(50))
        .expect_err("a held handle outlives the backstop");
    assert!(
        error.to_string().contains("1 handle(s)"),
        "the backstop names the holders: {error}"
    );
    // A failed close holds the lock: no reopen slips in beside the running writer.
    let refused = MessageCache::open(CacheOptions::new(
        dir.path().join("cache").join("c.sqlite3"),
    ));
    assert!(matches!(refused, Err(CacheError::Locked(_))), "{refused:?}");
    drop(held);
    cache
        .close()
        .expect("the cache closes once the handle goes");
    let _reopened = fixtures::open(&dir, &clock, Limits::default());
}

#[tokio::test]
async fn the_label_budget_is_spent_on_rows_a_reader_may_see() {
    // `#3467`. The scan's budget is rows it may count, so the exclusion
    // has to stand in the SQL before `LIMIT`: filtering afterwards would
    // let a busy weekly thread spend the whole budget on traffic nobody
    // sees, and an ordinary label would vanish from the browse exactly
    // when the channel was busiest. Two rows are enough to tell those
    // apart, since the newest ordinary row and one definition answer
    // fill a budget of two between them. Every row gets its own
    // millisecond, because a scan always ends on a whole one.
    let fx = Fixture::new("cache-label-budget");
    let title = crate::system_threads::glossary_definition_title("2026-12-21");
    fx.list(
        vec![
            message("old", "ada", "ordinary work #old", T0),
            threaded_root("weekly", "weekly", &title, T0 + 1_000, 3),
            message("new", "ada", "newer work #new", T0 + 5_000),
        ],
        T0 + 10_000,
        None,
    );
    fx.list_scope(
        Scope::Thread("weekly".to_owned()),
        (0..3_i64)
            .map(|n| {
                reply(
                    &format!("answer-{n}"),
                    "weekly",
                    "Definition answer #sys",
                    T0 + 2_000 + n * 1_000,
                )
            })
            .collect(),
        T0 + 10_000,
        None,
    );
    assert_eq!(
        sql_count(&fx.cache, "SELECT COUNT(*) FROM message"),
        6,
        "the copy doesn't hold the thread, so nothing below proves a filter"
    );
    // The exclusion comes from the copy, as the resolver derives it. A
    // set built here would only prove the SQL agrees with the fixture.
    let view = classification_from_copy(&fx).await;
    assert!(view.is_system("weekly"), "the copy didn't class the title");

    let tally = fx
        .cache
        .label_counts(
            &fx.chan,
            super::search::SearchView::All,
            2,
            &std::collections::HashMap::new(),
            &view.excluded_system(false),
        )
        .served()
        .expect("served");
    assert_eq!(
        tally.hashtags,
        [("new".to_owned(), 1), ("old".to_owned(), 1)]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>(),
        "infrastructure spent the budget, or counted beside it: {tally:?}"
    );
    assert!(tally.plain.is_empty(), "{tally:?}");
}

#[tokio::test]
async fn a_blocked_forum_thread_keeps_its_name_so_search_still_classes_its_root() {
    // `#3468`: a forum weekly thread whose scope falls into doubt, where
    // the held name is the only system evidence. The root's own text holds
    // a rare term and isn't the weekly title, so no title candidate can
    // class it. Serving a blocked thread's root as a Main row is
    // deliberate — a root's home is Main whatever thread its record names,
    // and search withholds only a non-root in a blocked thread — while a
    // trace root in Main still classes its thread through the class it
    // carries. A held name didn't follow that rule: the evidence dropped
    // the whole record where the thread's scope was blocked, join
    // included, so a doubt standing on a weekly thread put its root back
    // into unasked search unmarked, on the index and the scan alike.
    use super::search::{SearchRequest, SearchView};
    let fx = Fixture::new("cache-blocked-forum-root-search");
    fx.clock.set(T0 + 4 * STEP);

    // Filler enough that three rows saying the term are rare in the
    // channel, so the plain query takes the index and the OR below can
    // still force the scan. Nothing carries a proof, so no listing can
    // tombstone a row another read brought.
    let mut rows: Vec<Message> = (1..=600_i64)
        .map(|n| {
            message(
                &format!("f{n}"),
                "ada",
                &format!("body number {n}"),
                T0 + n * 1_000,
            )
        })
        .collect();
    rows.push(message(
        "ordinary",
        "ada",
        "quokkaforumroot in ordinary work",
        T0 + 3 * STEP,
    ));
    fx.list(rows, T0 + 4 * STEP, None);

    // A real Discord thread list through `observe::timeline`, the weekly
    // title standing as the thread's held name, and a root that asks the
    // question in its own words.
    offer_summaries(
        &fx,
        vec![forum_summary(
            "forum",
            &crate::system_threads::glossary_definition_title("2026-12-21"),
            Some(threaded_root(
                "forum-root",
                "forum",
                "quokkaforumroot requests for this week go here.",
                T0,
                1,
            )),
            Some(1),
        )],
        Vec::new(),
        T0 + 5 * STEP,
    );
    let mut answer = reply(
        "forum-answer",
        "forum",
        "quokkaforumroot, defined at some length",
        T0 + 2 * STEP,
    );
    answer.thread.as_mut().expect("thread").root_message_id = Some(mid("forum-root"));
    fx.list_scope(
        Scope::Thread("forum".to_owned()),
        vec![answer],
        T0 + 6 * STEP,
        None,
    );
    fx.cache.maintain(Maintenance::RebuildSearchText);
    assert!(fx.cache.quiesce_blocking(fixtures::QUIESCE_BACKSTOP));
    assert!(fx.cache.search_text_current());

    let day = |d: crate::search_query::Day| d.start_ms_at_offset(0);
    let search = |query: &str, excluded: &Excluded, transcripts: &Excluded| {
        let query = crate::search_query::parse(query);
        let request = SearchRequest {
            query: &query,
            view: SearchView::All,
            from_ms: i64::MIN,
            below_ms: i64::MAX,
            limit: 10,
            budget: 1_000,
            day_start_ms: &day,
            pinned_ids: &std::collections::HashSet::new(),
            manual_labels: &std::collections::HashMap::new(),
            excluded,
            transcripts,
        };
        fx.cache
            .search(&fx.chan, &request)
            .served()
            .expect("served")
    };
    let hit_ids = |hits: &[CachedMessage]| -> Vec<String> {
        hits.iter().map(|h| h.message.id.0.clone()).collect()
    };

    // Control, before the doubt: the held name classes the thread from
    // the copy alone and hidden search hands back ordinary work only.
    // Without this half, an empty answer below could mean the fixture
    // never classed anything in the first place.
    let view = classification_from_copy(&fx).await;
    let hidden = view.excluded_system(false);
    let control = search("quokkaforumroot", &hidden, &view.transcript_rows());
    assert!(
        view.is_system("forum") && hidden.contains_thread("forum"),
        "the copy didn't class the forum thread before the block"
    );
    assert!(control.indexed, "the rare term didn't take the index");
    assert_eq!(hit_ids(&control.hits), ids(&["ordinary"]));
    assert_eq!((control.examined, control.withheld), (1, 0));

    // The thread's scope falls into doubt, and the view is derived again
    // from the copy as a resolver would derive it now.
    fx.cache
        .block_scope(&fx.chan, &Scope::Thread("forum".to_owned()));
    let view = classification_from_copy(&fx).await;
    let hidden = view.excluded_system(false);
    assert!(
        view.is_system("forum")
            && hidden.contains_thread("forum")
            && hidden.contains_root("forum-root"),
        "a doubted thread lost the name or the join that classes its Main root"
    );
    // The targeted reads live egress asks keep the record too, while the
    // serving reads below still refuse the scope.
    assert_eq!(
        fx.cache
            .held_name_records(&fx.chan, Some("forum"))
            .served()
            .expect("served")
            .len(),
        1
    );
    assert_eq!(
        fx.cache
            .thread_by_root(&fx.chan, &mid("forum-root"))
            .served()
            .expect("served")
            .expect("a record")
            .thread_id,
        "forum"
    );
    assert!(fx
        .cache
        .thread_joins(&fx.chan, &[], &[mid("forum-root")])
        .served()
        .expect("served")
        .contains(&("forum".to_owned(), mid("forum-root"))));
    assert!(
        fx.cache
            .thread_facts(&fx.chan, &["forum".to_owned()])
            .served()
            .expect("served")
            .is_empty(),
        "the name unblocked the replies a summary counts from"
    );

    let transcripts = view.transcript_rows();
    let indexed = search("quokkaforumroot", &hidden, &transcripts);
    let scanned = search("quokkaforumroot OR nothinglikeit", &hidden, &transcripts);
    assert!(indexed.indexed, "the rare term didn't take the index");
    assert!(!scanned.indexed, "an OR has no term every match must hold");
    for (label, found) in [("index", &indexed), ("scan", &scanned)] {
        assert_eq!(
            hit_ids(&found.hits),
            ids(&["ordinary"]),
            "the {label} handed a hidden weekly forum root back while its thread was in doubt"
        );
        assert!(found.transcript_hits.is_empty(), "{label}: {found:?}");
    }

    // Shown, the root stands where it stands and carries its mark, while
    // the reply in doubt stays withheld on both paths: the name classes,
    // and it doesn't unblock. The copy's rows are unstamped, as the cache
    // holds them, so the view that filtered them stamps them here the way
    // the server's search does.
    let shown = view.excluded_system(true);
    let indexed = search("quokkaforumroot", &shown, &transcripts);
    let scanned = search("quokkaforumroot OR nothinglikeit", &shown, &transcripts);
    for (label, found) in [("index", indexed), ("scan", scanned)] {
        assert_eq!(
            hit_ids(&found.hits),
            ids(&["ordinary", "forum-root"]),
            "{label}: a shown root didn't stand, or the blocked reply did"
        );
        assert_eq!(found.withheld, 1, "{label}: the blocked reply");
        let mut hits: Vec<Message> = found.hits.into_iter().map(|hit| hit.message).collect();
        view.stamp_messages(&mut hits);
        assert_eq!(hits[0].system, None, "{label}: ordinary work was marked");
        assert_eq!(
            hits[1]
                .system
                .as_ref()
                .map(|system| (system.kind.as_str(), system.source.as_str())),
            Some((
                crate::system_threads::GLOSSARY_DEFINITIONS,
                crate::system_threads::SOURCE_TITLE
            )),
            "{label}: the shown root came back unmarked"
        );
    }
}
