//! The cache file's schema, its pragmas, the capability check, and how a file is recognised as
//! ours.
//!
//! # Settings made once, and settings made on every open
//!
//! `application_id`, `auto_vacuum` and `journal_mode = WAL` live in the file and are set once, at
//! creation, before the first table. Everything else in [`PER_OPEN`] belongs to a CONNECTION and
//! is forgotten when it closes, so it is set on every open of every connection, writer and readers
//! alike. `secure_delete` matters most: the bundled SQLite is not built with it on, so without
//! this, deletes stop zeroing pages after the first restart.
//!
//! # Migrations are additive
//!
//! `user_version` counts the steps applied. A step adds tables, columns or indexes; an index
//! change is a rebuild from the content table, which needs no refetch. The file is rebuilt only
//! when `meta.schema_compat` says this code cannot use it: a refill takes days on a provider that
//! returns twenty rows a call.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _};

/// `application_id`: the bytes `vtMC` at offset 68 of the file header.
pub const APPLICATION_ID: i32 = 0x7674_4d43;
/// The header bytes [`APPLICATION_ID`] is stored as.
pub const APPLICATION_ID_BYTES: [u8; 4] = *b"vtMC";
/// The oldest linked SQLite the cache will run on: FTS5 `secure-delete` arrived in 3.42.
pub const MIN_SQLITE_VERSION: i32 = 3_042_000;

/// Connection settings made on every open, in this order.
pub const PER_OPEN: &[(&str, &str)] = &[
    ("secure_delete", "ON"),
    ("synchronous", "NORMAL"),
    ("journal_size_limit", "4194304"),
    ("busy_timeout", "2000"),
    ("temp_store", "MEMORY"),
    ("foreign_keys", "ON"),
];

/// One migration step: its SQL, and the oldest code schema that can still use a file once it is
/// applied (equal to the step's own number for an additive step that older code may ignore... and
/// raised by an incompatible one).
#[derive(Clone, Copy, Debug)]
pub struct Step {
    /// The statements, run in one transaction with the version stamp.
    pub sql: &'static str,
    /// The `meta.schema_compat` the file carries once this step is applied.
    pub compat: i64,
}

/// Cache schema 1.
const V1: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL) STRICT;

CREATE TABLE account (
    provider_key TEXT PRIMARY KEY NOT NULL,
    account_id   TEXT NOT NULL,
    workspace_id TEXT,
    verified_ms  INTEGER NOT NULL
) STRICT;

CREATE TABLE channel (
    chan         INTEGER PRIMARY KEY,
    provider_key TEXT NOT NULL,
    channel_id   TEXT NOT NULL,
    UNIQUE (provider_key, channel_id)
) STRICT;

CREATE TABLE message (
    row_id          INTEGER PRIMARY KEY,
    chan            INTEGER NOT NULL REFERENCES channel (chan) ON DELETE CASCADE,
    message_id      TEXT    NOT NULL,
    numeric_id      INTEGER,
    created_ms      INTEGER NOT NULL,
    edited_ms       INTEGER,
    observed_ms     INTEGER NOT NULL,
    home_scope      TEXT    NOT NULL CHECK (home_scope IN ('main', 'flat', 'thread')),
    thread_id       TEXT,
    is_root         INTEGER NOT NULL DEFAULT 0 CHECK (is_root IN (0, 1)),
    reply_to        TEXT,
    author_id       TEXT    NOT NULL,
    author          TEXT    NOT NULL,
    author_is_bot   INTEGER NOT NULL CHECK (author_is_bot IN (0, 1)),
    content         TEXT    NOT NULL,
    content_hash    TEXT    NOT NULL,
    content_partial INTEGER NOT NULL DEFAULT 0 CHECK (content_partial IN (0, 1)),
    search_text     TEXT    NOT NULL,
    extra           TEXT    NOT NULL DEFAULT '{}',
    UNIQUE (chan, message_id)
) STRICT;
CREATE INDEX message_by_time   ON message (chan, created_ms, numeric_id);
CREATE INDEX message_by_thread ON message (chan, thread_id, created_ms) WHERE thread_id IS NOT NULL;
CREATE INDEX message_by_age    ON message (created_ms);

CREATE TABLE tombstone (
    chan       INTEGER NOT NULL REFERENCES channel (chan) ON DELETE CASCADE,
    message_id TEXT    NOT NULL,
    created_ms INTEGER NOT NULL,
    deleted_ms INTEGER NOT NULL,
    PRIMARY KEY (chan, message_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX tombstone_by_age ON tombstone (deleted_ms);

CREATE TABLE message_scope (
    chan       INTEGER NOT NULL,
    scope_key  TEXT    NOT NULL,
    created_ms INTEGER NOT NULL,
    row_id     INTEGER NOT NULL REFERENCES message (row_id) ON DELETE CASCADE,
    PRIMARY KEY (chan, scope_key, created_ms, row_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX message_scope_by_row ON message_scope (row_id);

CREATE TABLE coverage (
    chan      INTEGER NOT NULL REFERENCES channel (chan) ON DELETE CASCADE,
    scope_key TEXT    NOT NULL,
    t0_ms     INTEGER NOT NULL,
    t1_ms     INTEGER NOT NULL,
    listed_ms INTEGER NOT NULL,
    full_ms   INTEGER,
    complete  INTEGER NOT NULL CHECK (complete IN (0, 1)),
    source    TEXT    NOT NULL CHECK (source IN ('read', 'poll', 'walk', 'range', 'refresh')),
    PRIMARY KEY (chan, scope_key, t0_ms),
    CHECK (t0_ms < t1_ms),
    CHECK (full_ms IS NULL OR full_ms <= listed_ms)
) STRICT;

CREATE TABLE scope_head (
    chan              INTEGER NOT NULL REFERENCES channel (chan) ON DELETE CASCADE,
    scope_key         TEXT    NOT NULL,
    head_ms           INTEGER NOT NULL,
    unsettled_from_ms INTEGER NOT NULL,
    head_listed_ms    INTEGER NOT NULL,
    PRIMARY KEY (chan, scope_key)
) STRICT;

CREATE TABLE thread (
    chan              INTEGER NOT NULL REFERENCES channel (chan) ON DELETE CASCADE,
    thread_id         TEXT    NOT NULL,
    root_id           TEXT,
    reply_count       INTEGER,
    reply_count_exact INTEGER NOT NULL DEFAULT 0 CHECK (reply_count_exact IN (0, 1)),
    last_activity_ms  INTEGER NOT NULL,
    verified_ms       INTEGER NOT NULL,
    PRIMARY KEY (chan, thread_id)
) STRICT;
CREATE INDEX thread_by_activity ON thread (chan, last_activity_ms);

CREATE VIRTUAL TABLE message_fts USING fts5(
    search_text, content = 'message', content_rowid = 'row_id', tokenize = 'trigram', detail = full
);
INSERT INTO message_fts (message_fts, rank) VALUES ('secure-delete', 1);
CREATE VIRTUAL TABLE message_fts_vocab USING fts5vocab(message_fts, row);
CREATE TRIGGER message_fts_ai AFTER INSERT ON message BEGIN
    INSERT INTO message_fts (rowid, search_text) VALUES (new.row_id, new.search_text);
END;
CREATE TRIGGER message_fts_ad AFTER DELETE ON message BEGIN
    INSERT INTO message_fts (message_fts, rowid, search_text) VALUES ('delete', old.row_id, old.search_text);
END;
CREATE TRIGGER message_fts_au AFTER UPDATE OF search_text ON message BEGIN
    INSERT INTO message_fts (message_fts, rowid, search_text) VALUES ('delete', old.row_id, old.search_text);
    INSERT INTO message_fts (rowid, search_text) VALUES (new.row_id, new.search_text);
END;
";

/// Cache schema 2: what an offer left out leaves in doubt, kept in the file so that a restart
/// does not forget it.
///
/// - `channel.dropped_ms`: the latest local time an offer for the channel was dropped (the queue
///   was full, or its provider's account was not checked against the file). A row observed no
///   later is not vouched for until a read that began after it has seen the row again.
/// - `scope_head.checked_ms`: when the latest read of the scope's newest end that the file
///   records began. A head checked no later than the channel's `dropped_ms` is not trusted: the
///   dropped offer may have been a creation. `NULL` reads as `head_listed_ms`.
///
/// Its compat is 2: code of schema 1 would ignore both, and vouch for what was left out.
const V2: &str = "
ALTER TABLE channel ADD COLUMN dropped_ms INTEGER;
ALTER TABLE scope_head ADD COLUMN checked_ms INTEGER;
";

/// Cache schema 3: what the latest read of a scope's newest end listed, which is all that holds the
/// rows of its unsettled band.
///
/// - `scope_head.checked_from_ms`: where that read's listing began (its proof's start, provider
///   time): it listed every message it saw from there up. `NULL` (a head written before this step)
///   reaches nothing, so no row of the band is vouched for until the next such read.
/// - `message_scope.vouched_ms`: when the latest read of the scope's newest end to list the row
///   while it lay at or above the head's settled top began. A row of the band is vouched for only
///   when this is that scope's `checked_ms`: a sighting of any other kind (a push, a post, a read
///   by id, another scope's listing) says the row exists, never that nothing beside it is missing.
///
/// Its compat is 3: code of schema 2 would vouch for a band row seen by anything after that read.
const V3: &str = "
ALTER TABLE scope_head ADD COLUMN checked_from_ms INTEGER;
ALTER TABLE message_scope ADD COLUMN vouched_ms INTEGER;
";

/// Cache schema 4: where the full-history walk of each channel stands, so that a restart resumes
/// it rather than starting again from the newest page (`#595 cache-full-history`).
///
/// - `backfill.cursor`: the provider's own continuation the walk reads next; `NULL` once the walk
///   has reached the channel's beginning.
/// - `backfill.below_ms`: provider time of the oldest message the walk has proven so far.
/// - `cycle_started_ms`, `cycle_pages`, `cycle_gaps`: when the walk now under way began (local
///   time), how many of the channel's pages it has read, and how many of its reads proved nothing
///   or were given up (a page from an older copy or with a notice, a thread that kept failing, a
///   continuation that did not move): a walk with any reaches the beginning without making the
///   channel complete.
/// - `complete_ms`, `complete_started_ms`, `complete_pages`: when the latest walk that reached the
///   channel's beginning ended and began (local time), and how many pages it read; `NULL` before
///   any has.
///
/// Its compat is 3: code of schema 3 ignores the table, and an erase of a channel there takes its
/// row with it, by its foreign key.
const V4: &str = "
CREATE TABLE backfill (
    chan                INTEGER PRIMARY KEY REFERENCES channel (chan) ON DELETE CASCADE,
    cursor              TEXT,
    below_ms            INTEGER NOT NULL,
    cycle_started_ms    INTEGER NOT NULL,
    cycle_pages         INTEGER NOT NULL,
    cycle_gaps          INTEGER NOT NULL DEFAULT 0,
    complete_ms         INTEGER,
    complete_started_ms INTEGER,
    complete_pages      INTEGER,
    updated_ms          INTEGER NOT NULL
) STRICT;
";

/// `#602 history-settings-and-limits`. The full-text index keeps no positions: `detail = none`.
///
/// Measured on 20,000 messages shaped like the live store's (`tests/cache_bench.rs`,
/// `measure_layout_and_compression_options`), the trigram index with positions was 4,386 bytes a
/// message, more than half the file and more than twice the text it indexes; without them it is
/// 601, and the file 48 % smaller, at the same search speed. Every search matches its candidates
/// again in Rust, and the index is asked for the rows holding every trigram of a term
/// ([`super::search::fts_query`]), which needs no positions. Rebuilt from `message.search_text`
/// with no refetch. Older code still uses the file (it asks the index nothing at run time), so the
/// compat stays.
const V5: &str = "
DROP TRIGGER message_fts_ai;
DROP TRIGGER message_fts_ad;
DROP TRIGGER message_fts_au;
DROP TABLE message_fts_vocab;
DROP TABLE message_fts;
CREATE VIRTUAL TABLE message_fts USING fts5(
    search_text, content = 'message', content_rowid = 'row_id', tokenize = 'trigram', detail = none
);
INSERT INTO message_fts (message_fts, rank) VALUES ('secure-delete', 1);
INSERT INTO message_fts (message_fts) VALUES ('rebuild');
CREATE VIRTUAL TABLE message_fts_vocab USING fts5vocab(message_fts, row);
CREATE TRIGGER message_fts_ai AFTER INSERT ON message BEGIN
    INSERT INTO message_fts (rowid, search_text) VALUES (new.row_id, new.search_text);
END;
CREATE TRIGGER message_fts_ad AFTER DELETE ON message BEGIN
    INSERT INTO message_fts (message_fts, rowid, search_text) VALUES ('delete', old.row_id, old.search_text);
END;
CREATE TRIGGER message_fts_au AFTER UPDATE OF search_text ON message BEGIN
    INSERT INTO message_fts (message_fts, rowid, search_text) VALUES ('delete', old.row_id, old.search_text);
    INSERT INTO message_fts (rowid, search_text) VALUES (new.row_id, new.search_text);
END;
";

/// Cache schema 6: when the full-history walk last proved a page, kept apart from when its
/// record was last written (`#2855`).
///
/// - `backfill.last_progress_ms`: local time the walk last proved a page or thread page;
///   `0` when none is recorded, as on a row written before this step.
///
/// Its compat is 3: code of schema 5 ignores the column, and its frontier writes leave it
/// standing (an additive column with a default).
const V6: &str = "
ALTER TABLE backfill ADD COLUMN last_progress_ms INTEGER NOT NULL DEFAULT 0;
";

/// Cache schema 7: the account's credential fingerprint (`#2962
/// vibe-talk-restart-reprove-serve-stale`).
///
/// - `account.credential_fingerprint`: a salted HMAC of everything the provider's identity
///   answer depends on, recorded when the account was verified, so a later start can prove
///   same-account without the network and serve dated answers while re-proving. `NULL` when
///   none is recorded: a file from before this step, or a provider offering none.
///
/// Its compat is 3: code of schema 6 ignores the column, and its account writes name their
/// columns and leave it standing (an additive nullable column).
const V7: &str = "
ALTER TABLE account ADD COLUMN credential_fingerprint TEXT;
";

/// Cache schema 8: a thread's held name, and the two joins a NULL
/// `thread_id` needs (`#3470 vibe-talk-system-messages`).
///
/// - `thread.held_name`: the name a provider holds separately for the thread
///   — a Discord forum thread's, standing apart from its first message —
///   where the root couldn't explain it as a derived title
///   (`crate::system_threads::held_name_of_summary`). The copy didn't keep
///   it before, so without a store a forum weekly thread classed only on the
///   provider read that carried its summary, and layout never caught up.
///   `NULL` where no provider read gave one at this step, which is every
///   Slack thread and every record a reply derived; schema 9's clock is
///   what later tells a name a rename cleared from one nobody ever asked
///   about.
/// - `thread_by_root`: the thread record naming a root, so a row with a NULL
///   `thread_id` contributes the thread its record names without a scan of
///   the channel's records for every such row.
/// - `message_by_extra_thread`: the thread an unanswered root names in its
///   `extra`, for the rows whose column is NULL. Layout's counts ask for the
///   excluded threads' NULL rows by this, rather than reading every
///   top-level row's `extra` on a channel that hides anything.
///
/// Its compat is 3: code of schema 7 ignores the column, its thread writes
/// name their columns and leave a held name standing, and SQLite maintains
/// both indexes for whatever writes the file.
const V8: &str = "
ALTER TABLE thread ADD COLUMN held_name TEXT;
CREATE INDEX thread_by_root ON thread (chan, root_id) WHERE root_id IS NOT NULL;
CREATE INDEX message_by_extra_thread
    ON message (chan, json_extract(extra, '$.thread.id')) WHERE thread_id IS NULL;
";

/// Cache schema 9: the transcript classes the copy's rows carry, and a
/// freshness clock of the held name's own (`#3470
/// vibe-talk-system-messages`).
///
/// - `message_by_transcript_class`: a partial expression index over the
///   whole rows whose `extra` carries a transcript class, keyed by the
///   channel and the thread that row names there, and carrying the class,
///   the row's home, its thread column and the root it names. The class
///   has ridden in `extra.thread.class` since Slack first formed one from
///   trace metadata, but nothing indexed it, so the resolver couldn't ask
///   for it without reading every row's `extra` on every resolve. A trace
///   nobody had recorded yet therefore classed only on a read that met
///   one of its rows, after that read's counts, its thread list's limit
///   and All's notice had already been made without it — and without a
///   store it never healed, because layout holds no rows to be taught by
///   and nothing remembered a decision between reads. The thread id comes
///   from `extra` rather than the column, since an unanswered trace root
///   hasn't got a column, and the root stands in the index because that
///   root has no thread record to join through either. Ordinary rows
///   aren't in it at all, and a push snippet isn't either: a text no read
///   has proven whole shouldn't class its thread anywhere else in this
///   design, and it shouldn't here.
/// - `thread.held_name_ms`: local time the read that last answered the
///   held-name question began, or `NULL` where no read has answered it.
///   Names couldn't share `verified_ms` with the reply count. That clock
///   moves whenever a count arrives, so a root row advances it without
///   saying anything about the name, and a name-bearing summary counting
///   nothing doesn't move it at all — either way a page observed earlier
///   but landing later could put a weekly name straight back onto a
///   thread somebody had renamed. The step backfills it from
///   `verified_ms` where a name stands, so a page that began before this
///   deploy can't clear one on its first landing; a record with no name
///   starts with no clock, because nothing here knows whether a read
///   proved that or never asked.
///
/// Its compat is 3, and the index is the better half of that story: code of
/// schema 8 ignores the column and leaves the clock standing, while SQLite
/// maintains the index for whatever writes the file, so a trace written
/// during a downgrade is still there to be found. A writer-maintained
/// transcript table would have missed exactly those rows, and it would
/// have needed a record for an unanswered root that doesn't have one. The
/// cost is the other side of the same choice. Classed rows pay to maintain
/// the index, a resolve visits each classed index entry rather than each
/// classed thread, and the predicate evaluates `json_extract` on every row
/// instead of only the NULL-column ones schema 8 asked about, so a
/// malformed `extra` now fails this step into a rebuild. The writer only
/// ever serialises its own `Extra`, which makes that corruption rather
/// than a provider shape, and rebuilding a cache is already the answer to
/// corruption.
const V9: &str = "
ALTER TABLE thread ADD COLUMN held_name_ms INTEGER;
UPDATE thread SET held_name_ms = verified_ms WHERE held_name IS NOT NULL;
CREATE INDEX message_by_transcript_class
    ON message (chan, json_extract(extra, '$.thread.id'),
                json_extract(extra, '$.thread.class'), home_scope, thread_id,
                (CASE WHEN is_root = 1 THEN message_id
                      ELSE json_extract(extra, '$.thread.root_message_id') END))
    WHERE json_extract(extra, '$.thread.class') IS NOT NULL AND content_partial = 0;
";

/// Every step this code knows, in order. Step `n` (from 1) brings a file to `user_version = n`.
pub const STEPS: &[Step] = &[
    Step { sql: V1, compat: 1 },
    Step { sql: V2, compat: 2 },
    Step { sql: V3, compat: 3 },
    Step { sql: V4, compat: 3 },
    Step { sql: V5, compat: 3 },
    Step { sql: V6, compat: 3 },
    Step { sql: V7, compat: 3 },
    Step { sql: V8, compat: 3 },
    Step { sql: V9, compat: 3 },
];

/// Why a file cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The file belongs to something else. It is left exactly as it is.
    Foreign(String),
    /// The file is ours but this code cannot use it: rebuild it.
    Rebuild(String),
    /// SQLite failed in a way that says nothing about the file.
    Sqlite(String),
}

/// What the first bytes of a file say about whose it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Header {
    /// Empty: a file this code pre-created and never got further with.
    Empty,
    /// A SQLite file whose header carries [`APPLICATION_ID_BYTES`].
    Ours,
    /// A SQLite file with no application id: ours only if it holds no schema either.
    Unmarked,
    /// Anything else.
    Foreign,
}

/// Read the header of the file at `path`. Works on a corrupt database, because it does not ask
/// SQLite.
///
/// # Errors
///
/// When the file cannot be read.
pub fn read_header(path: &Path) -> std::io::Result<Header> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut bytes = [0_u8; 100];
    let mut filled = 0;
    while filled < bytes.len() {
        match file.read(&mut bytes[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(classify_header(&bytes[..filled]))
}

/// [`read_header`] on bytes already read.
#[must_use]
pub fn classify_header(bytes: &[u8]) -> Header {
    if bytes.is_empty() {
        return Header::Empty;
    }
    if bytes.len() < 100 || &bytes[..16] != b"SQLite format 3\0" {
        return Header::Foreign;
    }
    match &bytes[68..72] {
        id if id == APPLICATION_ID_BYTES => Header::Ours,
        [0, 0, 0, 0] => Header::Unmarked,
        _ => Header::Foreign,
    }
}

/// Apply [`PER_OPEN`] to a connection.
///
/// # Errors
///
/// When SQLite refuses one.
pub fn apply_per_open(connection: &Connection) -> rusqlite::Result<()> {
    for (name, value) in PER_OPEN {
        // `busy_timeout` and `journal_size_limit` answer with a row; the rest answer nothing.
        // Reading through `pragma_update_and_check` would refuse the silent ones, so issue each
        // as a query and drain whatever comes back.
        let mut statement = connection.prepare(&format!("PRAGMA {name} = {value}"))?;
        let mut rows = statement.query([])?;
        while rows.next()?.is_some() {}
    }
    Ok(())
}

/// The value of one pragma, as text, for the per-open assertion.
///
/// # Errors
///
/// When SQLite refuses the query.
pub fn pragma_text(connection: &Connection, name: &str) -> rusqlite::Result<String> {
    connection.query_row(&format!("PRAGMA {name}"), [], |row| {
        let value: rusqlite::types::Value = row.get(0)?;
        Ok(match value {
            rusqlite::types::Value::Integer(i) => i.to_string(),
            rusqlite::types::Value::Text(t) => t,
            other => format!("{other:?}"),
        })
    })
}

/// The linked SQLite can do everything the cache needs: a recent enough version, FTS5, the
/// trigram tokenizer, and FTS5 `secure-delete`. Checked at every open, in a private in-memory
/// database, because a build that stopped bundling SQLite would lose them silently.
///
/// # Errors
///
/// A sentence saying what is missing.
pub fn capability_check() -> Result<(), String> {
    let connection = Connection::open_in_memory().map_err(|e| format!("no SQLite: {e}"))?;
    let version: i32 = connection
        .query_row("SELECT sqlite_version()", [], |row| row.get::<_, String>(0))
        .map(|text| version_number(&text))
        .map_err(|e| format!("cannot read the SQLite version: {e}"))?;
    if version < MIN_SQLITE_VERSION {
        return Err(format!(
            "the linked SQLite is {version}; the message cache needs 3.42 or newer"
        ));
    }
    connection
        .execute_batch(
            "CREATE VIRTUAL TABLE temp.capability USING fts5(x, tokenize = 'trigram', detail = full);
             INSERT INTO temp.capability (capability, rank) VALUES ('secure-delete', 1);
             INSERT INTO temp.capability (x) VALUES ('capability check');
             DELETE FROM temp.capability;
             DROP TABLE temp.capability;",
        )
        .map_err(|e| {
            format!(
                "the linked SQLite lacks FTS5, its trigram tokenizer or secure-delete ({})",
                e.sqlite_error_code()
                    .map_or_else(|| "unknown".to_owned(), |c| format!("{c:?}"))
            )
        })
}

/// `3.53.2` as `3053002`, the form `SQLITE_VERSION_NUMBER` uses.
fn version_number(text: &str) -> i32 {
    let mut parts = text.split('.').map(|p| p.parse::<i32>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    major * 1_000_000 + minor * 1_000 + patch
}

/// Whether the database has any schema at all.
fn has_schema(connection: &Connection) -> rusqlite::Result<bool> {
    connection
        .query_row("SELECT 1 FROM sqlite_schema LIMIT 1", [], |_| Ok(()))
        .optional()
        .map(|found| found.is_some())
}

/// Prepare a freshly opened writer connection: recognise the file, make the creation-time
/// settings on a new one, apply [`PER_OPEN`], and bring the schema up to date with `steps`.
///
/// # Errors
///
/// [`Refusal::Foreign`] for a file that is not ours, [`Refusal::Rebuild`] for one of ours this code
/// cannot use, [`Refusal::Sqlite`] otherwise.
/// Prepare a fresh in-memory database for the writer (`#2846
/// serve-off-upstream-first`): a shared-cache memory database has no file header
/// to classify and no WAL to journal into, so it takes the fresh path with a
/// memory journal. The schema steps are the file's own.
///
/// # Errors
///
/// [`Refusal::Sqlite`] when a pragma or the journal mode is refused.
pub fn prepare_memory(connection: &Connection, steps: &[Step]) -> Result<(), Refusal> {
    let sqlite = |e: rusqlite::Error| Refusal::Sqlite(sqlite_code(&e));
    connection
        .pragma_update(None, "auto_vacuum", "INCREMENTAL")
        .map_err(sqlite)?;
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .map_err(sqlite)?;
    let mode: String = connection
        .query_row("PRAGMA journal_mode = MEMORY", [], |row| row.get(0))
        .map_err(sqlite)?;
    if !mode.eq_ignore_ascii_case("memory") {
        return Err(Refusal::Sqlite(format!("journal mode stayed {mode}")));
    }
    connection
        .pragma_update(None, "synchronous", "OFF")
        .map_err(sqlite)?;
    apply_per_open(connection).map_err(sqlite)?;
    migrate(connection, steps)
}

/// Prepare the writer's connection for the file `header` classifies:
/// initialize a fresh file, migrate one of ours, refuse a foreign one.
/// # Errors
/// [`Refusal`] saying which of those failed.
pub fn prepare_writer(
    connection: &Connection,
    header: Header,
    steps: &[Step],
) -> Result<(), Refusal> {
    let sqlite = |e: rusqlite::Error| Refusal::Sqlite(sqlite_code(&e));
    let unreadable =
        |e: rusqlite::Error| Refusal::Rebuild(format!("unreadable: {}", sqlite_code(&e)));
    match header {
        Header::Foreign => {
            return Err(Refusal::Foreign(
                "the file is not a message cache this server made".to_owned(),
            ))
        }
        Header::Unmarked => {
            if has_schema(connection).map_err(sqlite)? {
                return Err(Refusal::Foreign(
                    "the file is a SQLite database that holds something else".to_owned(),
                ));
            }
        }
        Header::Empty | Header::Ours => {}
    }
    let fresh = header != Header::Ours || !has_schema(connection).map_err(unreadable)?;
    if fresh {
        // Before the first table, and `auto_vacuum` before anything writes the header: once the
        // first page exists its vacuum mode is fixed, so a half-created file that already has
        // one is vacuumed (empty, so instantly) to take the new mode.
        let started = header != Header::Empty;
        if started {
            let _: String = connection
                .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
                .map_err(sqlite)?;
        }
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .map_err(sqlite)?;
        if started {
            connection.execute_batch("VACUUM").map_err(sqlite)?;
        }
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(sqlite)?;
    }
    let mode: String = connection
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(sqlite)?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Refusal::Sqlite(format!("journal mode stayed {mode}")));
    }
    apply_per_open(connection).map_err(sqlite)?;
    migrate(connection, steps)
}

/// Bring the schema up to `steps.len()`, one transaction per step, or refuse the file.
///
/// # Errors
///
/// [`Refusal::Rebuild`] when the file is from code whose changes this code cannot use, or a step
/// fails on it.
pub fn migrate(connection: &Connection, steps: &[Step]) -> Result<(), Refusal> {
    let unreadable =
        |e: rusqlite::Error| Refusal::Rebuild(format!("unreadable: {}", sqlite_code(&e)));
    let applied: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(unreadable)?;
    let known = i64::try_from(steps.len()).unwrap_or(i64::MAX);
    if applied > known {
        // A newer build's file. Its additive steps are harmless to ignore; its compat says so.
        let compat = schema_compat(connection).map_err(unreadable)?;
        return if compat.is_some_and(|c| c <= known) {
            Ok(())
        } else {
            Err(Refusal::Rebuild(format!(
                "schema {applied} needs code schema {} or newer; this is {known}",
                compat.map_or_else(|| "unknown".to_owned(), |c| c.to_string())
            )))
        };
    }
    let start = usize::try_from(applied).unwrap_or(0);
    for (index, step) in steps.iter().enumerate().skip(start) {
        let failed = |e: rusqlite::Error| {
            Refusal::Rebuild(format!(
                "migration {} failed: {}",
                index + 1,
                sqlite_code(&e)
            ))
        };
        let version = i64::try_from(index + 1).unwrap_or(i64::MAX);
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(failed)?;
        let result = (|| {
            connection.execute_batch(step.sql)?;
            connection.execute(
                "INSERT INTO meta (key, value) VALUES ('schema_compat', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [step.compat.to_string()],
            )?;
            if index == 0 {
                connection.execute(
                    "INSERT INTO meta (key, value) VALUES ('created_ms', ?1)
                     ON CONFLICT (key) DO NOTHING",
                    [crate::cache::wall_ms().to_string()],
                )?;
            }
            connection.pragma_update(None, "user_version", version)
        })();
        match result {
            Ok(()) => connection.execute_batch("COMMIT").map_err(failed)?,
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK");
                return Err(failed(error));
            }
        }
    }
    Ok(())
}

fn schema_compat(connection: &Connection) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_compat'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map(|value| value.and_then(|v| v.parse().ok()))
}

/// A SQLite error as its result code only. FTS errors quote the query and constraint errors can
/// quote values, so the message itself is never logged or returned from this module.
#[must_use]
pub fn sqlite_code(error: &rusqlite::Error) -> String {
    match error.sqlite_error_code() {
        Some(code) => format!("sqlite {code:?}"),
        None => match error {
            rusqlite::Error::QueryReturnedNoRows => "no rows".to_owned(),
            rusqlite::Error::InvalidColumnType(..)
            | rusqlite::Error::FromSqlConversionFailure(..) => "unexpected column type".to_owned(),
            _ => "sqlite error".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_linked_sqlite_has_fts5_trigram_and_secure_delete() {
        // `build.rs` honours a `LIBSQLITE3_FLAGS` override, and a move away from the bundled
        // build would silently lose these. This is the unit test that says so.
        capability_check().expect("the bundled SQLite must carry everything the cache needs");
        assert!(version_number("3.53.2") > MIN_SQLITE_VERSION);
        assert_eq!(version_number("3.42.0"), MIN_SQLITE_VERSION);
    }

    #[test]
    fn headers_are_told_apart_without_asking_sqlite() {
        assert_eq!(classify_header(&[]), Header::Empty);
        assert_eq!(classify_header(b"hello"), Header::Foreign);
        let mut page = [0_u8; 100];
        page[..16].copy_from_slice(b"SQLite format 3\0");
        assert_eq!(classify_header(&page), Header::Unmarked);
        page[68..72].copy_from_slice(&APPLICATION_ID_BYTES);
        assert_eq!(classify_header(&page), Header::Ours);
        page[68..72].copy_from_slice(b"else");
        assert_eq!(classify_header(&page), Header::Foreign);
        assert_eq!(APPLICATION_ID.to_be_bytes(), APPLICATION_ID_BYTES);
    }

    #[test]
    fn every_table_is_strict() {
        let connection = Connection::open_in_memory().expect("memory");
        for step in STEPS {
            connection.execute_batch(step.sql).expect("schema");
        }
        let mut statement = connection
            .prepare("SELECT name, strict FROM pragma_table_list WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'message_fts%'")
            .expect("list");
        let tables: Vec<(String, i64)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(tables.len(), 10, "{tables:?}");
        for (name, strict) in tables {
            assert_eq!(strict, 1, "{name} is not STRICT");
        }
    }

    #[test]
    fn v6_frontier_file_opens_under_deployed_reader_b6a3a233() {
        assert_eq!(STEPS[5].compat, 3);
        let connection = Connection::open_in_memory().expect("memory");
        for step in &STEPS[..5] {
            connection.execute_batch(step.sql).expect("schema 5");
        }
        connection
            .execute(
                "INSERT INTO channel (provider_key, channel_id) VALUES ('slack', 'C1')",
                [],
            )
            .expect("channel");
        let chan_id: i64 = connection
            .query_row("SELECT chan FROM channel", [], |row| row.get(0))
            .expect("chan");
        // The deployed (schema 5) frontier write: ten named columns, `chan` included.
        let deployed_insert = "INSERT INTO backfill (chan, cursor, below_ms, cycle_started_ms,
                                   cycle_pages, cycle_gaps, complete_ms, complete_started_ms,
                                   complete_pages, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?10, ?6, ?7, ?8, ?9)
             ON CONFLICT (chan) DO UPDATE SET
                cursor = excluded.cursor, below_ms = excluded.below_ms,
                cycle_started_ms = excluded.cycle_started_ms, cycle_pages = excluded.cycle_pages,
                cycle_gaps = excluded.cycle_gaps,
                complete_ms = excluded.complete_ms,
                complete_started_ms = excluded.complete_started_ms,
                complete_pages = excluded.complete_pages, updated_ms = excluded.updated_ms";
        connection
            .execute(
                deployed_insert,
                rusqlite::params![
                    chan_id,
                    Some("c1"),
                    1_000_i64,
                    2_000_i64,
                    3_i64,
                    None::<i64>,
                    None::<i64>,
                    None::<i64>,
                    5_000_i64,
                    1_i64
                ],
            )
            .expect("deployed frontier write");
        connection.execute_batch(V6).expect("schema 6");
        let chan = super::super::ChanKey::new("slack", "C1");
        let frontier = super::super::reader::frontier(&connection, &chan)
            .expect("read")
            .expect("frontier");
        assert_eq!(frontier.updated_ms, 5_000);
        assert_eq!(frontier.last_progress_ms, 0);
        assert_eq!(frontier.effective_progress_ms(), frontier.updated_ms);
        // The new progress note: an update only, never an insert.
        connection
            .execute(
                "UPDATE backfill SET last_progress_ms = MAX(last_progress_ms, ?1) WHERE chan = ?2",
                rusqlite::params![9_000_i64, chan_id],
            )
            .expect("progress note");
        // The deployed reader's nine columns still read the position as written.
        type DeployedRow = (
            Option<String>,
            i64,
            i64,
            i64,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            i64,
            i64,
        );
        let deployed: DeployedRow = connection
            .query_row(
                "SELECT cursor, below_ms, cycle_started_ms, cycle_pages, complete_ms,
                        complete_started_ms, complete_pages, updated_ms, cycle_gaps
                 FROM backfill WHERE chan = ?1",
                [chan_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                    ))
                },
            )
            .expect("deployed frontier read");
        assert_eq!(
            deployed,
            (
                Some("c1".to_owned()),
                1_000,
                2_000,
                3,
                None,
                None,
                None,
                5_000,
                1
            )
        );
        // A deployed write on the schema 6 file moves the position and leaves the
        // progress it does not know standing.
        connection
            .execute(
                deployed_insert,
                rusqlite::params![
                    chan_id,
                    Some("c2"),
                    900_i64,
                    2_000_i64,
                    4_i64,
                    None::<i64>,
                    None::<i64>,
                    None::<i64>,
                    6_000_i64,
                    1_i64
                ],
            )
            .expect("deployed frontier rewrite");
        let frontier = super::super::reader::frontier(&connection, &chan)
            .expect("read")
            .expect("frontier");
        assert_eq!(frontier.cursor.as_deref(), Some("c2"));
        assert_eq!(frontier.below_ms, 900);
        assert_eq!(frontier.cycle_pages, 4);
        assert_eq!(frontier.updated_ms, 6_000);
        assert_eq!(frontier.last_progress_ms, 9_000);
        assert_eq!(frontier.effective_progress_ms(), 9_000);
    }
    #[test]
    fn v8_held_name_file_opens_under_the_deployed_thread_write() {
        // `#3470`: an additive column and two indexes, so code of schema 7
        // still uses the file and its thread write leaves a held name
        // standing rather than erasing what it doesn't know about.
        assert_eq!(STEPS[7].compat, 3);
        let connection = Connection::open_in_memory().expect("memory");
        for step in &STEPS[..7] {
            connection.execute_batch(step.sql).expect("schema 7");
        }
        connection
            .execute(
                "INSERT INTO channel (provider_key, channel_id) VALUES ('discord', 'C1')",
                [],
            )
            .expect("channel");
        let chan: i64 = connection
            .query_row("SELECT chan FROM channel", [], |row| row.get(0))
            .expect("chan");
        connection
            .execute(
                "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact,
                                     last_activity_ms, verified_ms)
                 VALUES (?1, 'forum', 'forum-root', 2, 0, 1000, 2000)",
                [chan],
            )
            .expect("a record from before the step");
        connection.execute_batch(V8).expect("schema 8");
        let name = |connection: &Connection| {
            connection
                .query_row("SELECT held_name FROM thread", [], |row| {
                    row.get::<_, Option<String>>(0)
                })
                .expect("held name")
        };
        assert_eq!(name(&connection), None);
        let indexes: Vec<String> = connection
            .prepare(
                "SELECT name FROM sqlite_schema WHERE type = 'index'
                   AND name IN ('thread_by_root', 'message_by_extra_thread') ORDER BY name",
            )
            .expect("prepare")
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("indexes");
        assert_eq!(indexes, ["message_by_extra_thread", "thread_by_root"]);
        connection
            .execute("UPDATE thread SET held_name = 'Weekly planning'", [])
            .expect("a provider read kept the name");
        // The deployed (schema 7) thread write: seven named columns, `chan`
        // included, coalescing nothing it doesn't know about.
        connection
            .execute(
                "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact,
                                     last_activity_ms, verified_ms)
                 VALUES (?1, 'forum', 'forum-root', 3, 0, 3000, 4000)
                 ON CONFLICT (chan, thread_id) DO UPDATE SET
                    root_id = COALESCE(excluded.root_id, thread.root_id),
                    reply_count = excluded.reply_count,
                    reply_count_exact = excluded.reply_count_exact,
                    last_activity_ms = MAX(thread.last_activity_ms, excluded.last_activity_ms),
                    verified_ms = MAX(thread.verified_ms, excluded.verified_ms)",
                [chan],
            )
            .expect("the deployed thread write");
        assert_eq!(name(&connection).as_deref(), Some("Weekly planning"));
    }
    #[test]
    fn v9_indexes_carried_classes_and_a_downgrade_leaves_both_halves_standing() {
        // `#3470`: an additive column and a partial expression index, so
        // code of schema 8 still uses the file. The index is the half worth
        // proving rather than assuming, because SQLite maintaining it for
        // whatever writes the file is the whole reason this isn't a
        // writer-maintained transcript table: a trace written during a
        // downgrade has to still be there when the newer code comes back.
        assert_eq!(STEPS[8].compat, 3);
        let connection = Connection::open_in_memory().expect("memory");
        for step in &STEPS[..8] {
            connection.execute_batch(step.sql).expect("schema 8");
        }
        connection
            .execute(
                "INSERT INTO channel (provider_key, channel_id) VALUES ('slack', 'C1')",
                [],
            )
            .expect("channel");
        let chan: i64 = connection
            .query_row("SELECT chan FROM channel", [], |row| row.get(0))
            .expect("chan");
        connection
            .execute_batch(&format!(
                "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact,
                                     last_activity_ms, verified_ms, held_name)
                 VALUES ({chan}, 'forum', 'forum-root', 2, 0, 1000, 2000, 'Weekly planning'),
                        ({chan}, 'ordinary', 'ordinary-root', 1, 0, 1000, 3000, NULL);"
            ))
            .expect("records from before the step");
        let row = |connection: &Connection, id: &str, partial: i64, extra: &str| {
            connection
                .execute(
                    "INSERT INTO message (chan, message_id, created_ms, observed_ms, home_scope,
                                          thread_id, is_root, author_id, author, author_is_bot,
                                          content, content_hash, content_partial, search_text, extra)
                     VALUES (?1, ?2, 1000, 1000, 'main', NULL, 1, 'U1', 'ada', 0,
                             'a renamed day', 'hash', ?3, 'ada a renamed day', ?4)",
                    rusqlite::params![chan, id, partial, extra],
                )
                .expect("a row");
        };
        let extra = |thread: &str| {
            format!(
                "{{\"thread\":{{\"id\":\"{thread}\",\"class\":{{\"agent\":\"liaison\",\
                 \"day\":\"2026-12-25\",\"source\":\"metadata\"}}}}}}"
            )
        };
        row(&connection, "trace-root", 0, &extra("trace"));
        row(&connection, "snippet-root", 1, &extra("snippet"));
        row(&connection, "ordinary-root", 0, "{}");

        connection.execute_batch(V9).expect("schema 9");
        connection
            .execute_batch(
                "INSERT INTO meta (key, value) VALUES ('schema_compat', '3')
                   ON CONFLICT (key) DO UPDATE SET value = excluded.value;
                 PRAGMA user_version = 9;",
            )
            .expect("the stamps the step's transaction writes");
        // The backfill: a name that stands takes the count's clock, so a
        // page that began before this deploy can't clear one on its first
        // landing, while a record with no name starts with no clock at all.
        let clocks: Vec<(String, Option<i64>)> = connection
            .prepare("SELECT thread_id, held_name_ms FROM thread ORDER BY thread_id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("clocks");
        assert_eq!(
            clocks,
            [
                ("forum".to_owned(), Some(2000)),
                ("ordinary".to_owned(), None)
            ]
        );
        // The evidence query as the reader writes it, partial predicate and
        // all: without that predicate the planner scans the table, which is
        // the cost this step exists to avoid.
        let plan: Vec<String> = connection
            .prepare(
                "EXPLAIN QUERY PLAN SELECT DISTINCT json_extract(extra, '$.thread.id'),
                        json_extract(extra, '$.thread.class'), home_scope, thread_id,
                        (CASE WHEN is_root = 1 THEN message_id
                              ELSE json_extract(extra, '$.thread.root_message_id') END)
                 FROM message
                 WHERE chan = ?1 AND json_extract(extra, '$.thread.class') IS NOT NULL
                   AND content_partial = 0
                   AND typeof(json_extract(extra, '$.thread.id')) = 'text'
                   AND json_extract(extra, '$.thread.id') <> ''",
            )
            .expect("prepare")
            .query_map([chan], |row| row.get::<_, String>(3))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("plan");
        assert!(
            plan.iter()
                .any(|line| line.contains("message_by_transcript_class")),
            "the evidence read doesn't use the index: {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| line.starts_with("SCAN message")),
            "the evidence read scans the channel: {plan:?}"
        );
        let key = super::super::ChanKey::new("slack", "C1");
        let carried = |connection: &Connection| {
            super::super::reader::classification_evidence(connection, &key, &[])
                .expect("evidence")
                .transcripts
                .into_iter()
                .map(|(carried, _)| carried.thread_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            carried(&connection),
            ["trace"],
            "a snippet taught, or the trace in the file before the step stayed invisible"
        );

        // Code knowing eight steps opens this file, and its thread write —
        // eight named columns, `chan` included, coalescing the name as
        // schema 8 did — leaves the clock it doesn't know about standing.
        migrate(&connection, &STEPS[..8]).expect("a schema 9 file under schema 8 code");
        connection
            .execute(
                "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact,
                                     last_activity_ms, verified_ms, held_name)
                 VALUES (?1, 'forum', 'forum-root', 3, 0, 3000, 4000, 'Weekly planning')
                 ON CONFLICT (chan, thread_id) DO UPDATE SET
                    root_id = COALESCE(excluded.root_id, thread.root_id),
                    held_name = COALESCE(excluded.held_name, thread.held_name),
                    reply_count = excluded.reply_count,
                    reply_count_exact = excluded.reply_count_exact,
                    last_activity_ms = MAX(thread.last_activity_ms, excluded.last_activity_ms),
                    verified_ms = MAX(thread.verified_ms, excluded.verified_ms)",
                [chan],
            )
            .expect("the schema 8 thread write");
        let (name, clock): (Option<String>, Option<i64>) = connection
            .query_row(
                "SELECT held_name, held_name_ms FROM thread WHERE thread_id = 'forum'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the record");
        assert_eq!(name.as_deref(), Some("Weekly planning"));
        assert_eq!(clock, Some(2000), "a downgrade erased the name's clock");

        // A trace that same older code writes, knowing nothing of the
        // index. SQLite maintained it, so the evidence finds the trace
        // without any backfill on the way back.
        row(&connection, "later-root", 0, &extra("later"));
        assert_eq!(
            carried(&connection),
            ["later", "trace"],
            "a trace written during a downgrade wasn't indexed"
        );
    }
}
