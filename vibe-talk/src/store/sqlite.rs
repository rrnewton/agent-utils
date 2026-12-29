//! The shipped [`StateStore`]: one SQLite file, hand-written SQL, an explicit migration ladder.
//!
//! # Why SQLite and not a file format
//!
//! The thing a store has to survive is a power cut in the middle of a write. Append-only text
//! gets that half right — a torn append costs the last line — but it gets *deletion* wrong, and
//! this store deletes constantly: retention prunes on every append, and the operator's purge has
//! to be atomic or it is not a purge. SQLite gives a transaction, so a prune either happened or
//! did not, and gives it for one dependency.
//!
//! # Why not an ORM
//!
//! Four tables and about a dozen statements. An ORM would be bought with a large dependency tree
//! and paid for in indirection at every call site, and the portability it sells is already sold
//! by [`StateStore`] itself — the seam that lets a hosted backend replace this file lives one
//! level up, where it belongs.
//!
//! # Migrations
//!
//! [`MIGRATIONS`] is an append-only list, and SQLite's `user_version` pragma records how far a
//! given file has been taken. Opening an older file applies the missing steps in order; opening a
//! file from a *newer* server is refused rather than guessed at, because a schema this code does
//! not know is not a schema it can safely write to.
//!
//! # Blocking
//!
//! `rusqlite` is a blocking API. Every statement here runs inside [`tokio::task::spawn_blocking`]
//! so a slow disk cannot stall the executor that is also serving HTTP.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use async_trait::async_trait;
use rusqlite::{Connection, OptionalExtension as _};

use super::{
    now_ms, Bookmark, BookmarkAnchor, BookmarkChange, BookmarkPlace, CachedSummary, ChannelAlias,
    ConversationId, ConversationSummary, Dismissal, HistoryMode, HistoryModeSetting, Pin,
    PinChange, PinSnapshot, Pins, ReadMark, RecordedTurn, Retention, Speaker, StateStore,
    StoreError, SummaryKey, ThreadPinChange, ThreadPinRecord, ThreadPins, ToolJournalEntry,
    TranscriptCursor, TranscriptPage, Turn, UpstreamClearAttempt, UpstreamClearMode,
    UpstreamClearResult, UpstreamClearSetting, MAX_PINS_PER_CHANNEL, MAX_TRANSCRIPT_PAGE,
    MAX_TURN_CHARS,
};
use crate::model::{ChannelId, MessageId, UserId};
use crate::voice_agent::{EditedPrompt, OwnerPrompt};

/// The schema, one step per released shape. **Append only** — editing a landed entry would leave
/// every existing file believing it has a schema it does not have.
pub const MIGRATIONS: &[&str] = &[
    // v1 — transcripts, and this server's own read marks.
    "
    CREATE TABLE conversations (
        id            TEXT    PRIMARY KEY NOT NULL,
        started_at_ms INTEGER NOT NULL,
        last_at_ms    INTEGER NOT NULL,
        preview       TEXT    NOT NULL
    ) STRICT;

    CREATE TABLE turns (
        conversation_id TEXT    NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
        seq             INTEGER NOT NULL,
        speaker         TEXT    NOT NULL,
        text            TEXT    NOT NULL,
        at_ms           INTEGER NOT NULL,
        PRIMARY KEY (conversation_id, seq)
    ) STRICT;

    CREATE TABLE read_marks (
        channel_id           TEXT    PRIMARY KEY NOT NULL,
        last_read_message_id TEXT    NOT NULL,
        last_read_numeric    INTEGER NOT NULL,
        marked_at_ms         INTEGER NOT NULL
    ) STRICT;
    ",
    // v2 — cached summaries. `#49 cached-summaries`. Added as a SECOND step rather than folded
    // into v1 on purpose: the migration ladder is only real if it has been walked, and this is
    // the first file in the wild that will be upgraded rather than created.
    //
    // `version` is first in the primary key so the startup sweep — DELETE everything not under
    // the current policy — is one indexed range rather than a table scan.
    "
    CREATE TABLE summaries (
        version      TEXT    NOT NULL,
        channel_id   TEXT    NOT NULL,
        message_id   TEXT    NOT NULL,
        content_hash TEXT    NOT NULL,
        summary      TEXT    NOT NULL,
        made_at_ms   INTEGER NOT NULL,
        PRIMARY KEY (version, channel_id, message_id, content_hash)
    ) STRICT;
    ",
    // v3 — the per-message inbox overlay. `#50 todo-view`.
    //
    // This is the table `#61 unread-status` decided is OURS: Discord shares no read state with a
    // bot, so "I have dealt with this one" exists nowhere else and is authored here. It holds NO
    // message text — two snowflakes and an instant — which is why it is the one table in this
    // file that the age bound does not reach: an age limit would put a message the owner cleared
    // last month back in front of him for no reason he could see.
    //
    // `numeric` is the snowflake as an integer, so "everything through this message" is one
    // indexed range rather than a comparison this code would have to do in Rust over every row.
    // A snowflake that will not parse is refused at the door and never reaches this table.
    "
    CREATE TABLE dismissals (
        channel_id   TEXT    NOT NULL,
        message_id   TEXT    NOT NULL,
        numeric      INTEGER NOT NULL,
        at_ms        INTEGER NOT NULL,
        PRIMARY KEY (channel_id, message_id)
    ) STRICT;

    CREATE INDEX dismissals_by_position ON dismissals (channel_id, numeric);
    ",
    // v4 — the operator's own local names for channels. `#39 channel-alias`.
    //
    // One row per configured channel at most, which is why nothing in `Retention` reaches it: it
    // is bounded by the allowlist rather than by use, exactly as `read_marks` is. An age bound
    // would be worse than absent — it would rename a channel back without saying so.
    //
    // The alias is validated before it gets here (`super::validate_alias`), so this column holds
    // a trimmed, non-empty, control-character-free string.
    "
    CREATE TABLE channel_aliases (
        channel_id TEXT    PRIMARY KEY NOT NULL,
        alias      TEXT    NOT NULL,
        set_at_ms  INTEGER NOT NULL
    ) STRICT;
    ",
    // Channels the OWNER added from inside the app, as opposed to the ones in the configuration
    // file. Both end up in the same allowlist; only these can be removed again from the app,
    // because the others are a fact about a file this server does not write.
    //
    // `writable` is stored rather than assumed. Adding a channel the bridge may POST to is a
    // bigger act than adding one it may read, and which of the two was chosen has to survive a
    // restart — inferring it later would be inventing an answer to a question the owner already
    // answered.
    "
    CREATE TABLE added_channels (
        channel_id TEXT    PRIMARY KEY NOT NULL,
        label      TEXT    NOT NULL,
        writable   INTEGER NOT NULL,
        added_at_ms INTEGER NOT NULL
    ) STRICT;
    ",
    // v6 — which provider namespace owns an added channel's registration lifecycle.
    // Existing rows predate managed registration and therefore remain direct (`NULL`).
    "
    ALTER TABLE added_channels ADD COLUMN registration_provider TEXT DEFAULT NULL;
    ",
    // v7 — the order a reader scrolls the transcript in.
    //
    // `turns` is keyed `(conversation_id, seq)`, which answers "this conversation, in order" and
    // nothing else. Browsing the record asks the other question — "the newest forty turns, from
    // anywhere" — and without this index that is a scan of every turn ever stored followed by a
    // sort, once per step of the walk back.
    //
    // The columns are exactly `super::TranscriptCursor`'s three, in its order, so the cursored
    // read is one indexed range and not a filter over a scan. See `StateStore::transcript` for
    // why the triple rather than `at_ms` alone.
    "
    CREATE INDEX turns_by_time ON turns (at_ms, conversation_id, seq);
    ",
    // v8 — messages read automatically. `#196 auto-read-noise`.
    //
    // `noise_rules` is ONE row or none, and the difference is the point: no row means the owner
    // has never saved a list, so `noise::DEFAULT_RULES` stand in; a row holding `[]` means he
    // removed every rule on purpose. Nothing is inserted here, because seeding the default into
    // the file would make the two states indistinguishable from the first migration on. The list
    // is a JSON array of the rules as he typed them, already validated by
    // `noise::validate_rules`; it is read and written whole, never one rule at a time.
    //
    // `noise_exemptions` is the owner's "not noise" on a false positive: two ids and an instant,
    // no message text, bounded by the same count as `dismissals` for the same reasons. Unlike a
    // dismissal it does not need to be ordered, so there is no numeric column and an id that is
    // not a snowflake is fine.
    "
    CREATE TABLE noise_rules (
        id        INTEGER PRIMARY KEY CHECK (id = 1),
        rules     TEXT    NOT NULL,
        set_at_ms INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE noise_exemptions (
        channel_id TEXT    NOT NULL,
        message_id TEXT    NOT NULL,
        at_ms      INTEGER NOT NULL,
        PRIMARY KEY (channel_id, message_id)
    ) STRICT;
    ",
    // v9 — configured channels the owner took off his list. `#199 removable-config-channels`.
    //
    // The configuration file stays the statement of which channels exist, and this server still
    // never writes it; a row here records only that the owner does not want one of them. That is
    // what makes a removal from the app outlast a restart without the file and the app disagreeing
    // about who owns the channel.
    //
    // Bounded by the configured channels, one row each at most, so `Retention` does not reach it.
    // The purge leaves it alone for the reason it leaves `added_channels` alone: these two tables
    // are the shape of the channel list, mirrored in memory, not a record of anything read or said.
    "
    CREATE TABLE hidden_channels (
        channel_id   TEXT    PRIMARY KEY NOT NULL,
        hidden_at_ms INTEGER NOT NULL
    ) STRICT;
    ",
    // v10 — the owner's own pinned messages. `#206 pin-message`.
    //
    // Two NEW tables and nothing else: no existing table is altered, no row is rewritten, and the
    // step runs in one transaction with its version stamp (see `migrate`), so a file in the wild
    // either is at v9 untouched or is at v10 with both tables empty.
    //
    // `pins` holds a bounded snapshot of each pinned message (`super::PinSnapshot`), because a pin
    // has to be drawable when its message is older than anything the page has loaded. That makes
    // it the second table here, after `summaries`, to hold other people's words — bounded by
    // `super::MAX_PINS_PER_CHANNEL` rows a channel and `super::MAX_PIN_TEXT_CHARS` a row, and
    // erased by the purge. `sent_at_ms` is `sent_at` parsed, for ordering; NULL when a provider's
    // timestamp does not parse, and such a row sorts by when it was pinned instead.
    //
    // `pin_revisions` is one counter per channel that ever had a pin, moved on every change to
    // that channel's pins, so a timeline read can say whether the list changed with one indexed
    // lookup instead of the page reading every snapshot on every refresh.
    "
    CREATE TABLE pins (
        channel_id    TEXT    NOT NULL,
        message_id    TEXT    NOT NULL,
        author        TEXT    NOT NULL,
        author_id     TEXT    NOT NULL,
        author_is_bot INTEGER NOT NULL,
        content       TEXT    NOT NULL,
        truncated     INTEGER NOT NULL,
        sent_at       TEXT    NOT NULL,
        sent_at_ms    INTEGER,
        thread_id     TEXT,
        thread_root   INTEGER NOT NULL,
        pinned_at_ms  INTEGER NOT NULL,
        PRIMARY KEY (channel_id, message_id)
    ) STRICT;

    CREATE TABLE pin_revisions (
        channel_id TEXT    PRIMARY KEY NOT NULL,
        revision   INTEGER NOT NULL
    ) STRICT;
    ",
    // v11 — clearing a channel's unread state at its chat provider. `#232 upstream-mark-read`.
    //
    // ONE new table and nothing else, for the reason v10 gives. One row per channel at most, and
    // only for a channel the owner has set, so `Retention` does not reach it; no row is `off`.
    //
    // `pushed_*` is the newest message the provider's cursor is known to cover because of this
    // server, and it outlives the mode being turned off: it is what stops a later push from moving
    // the provider's cursor backwards. `previous_cursor` is the provider's cursor from before the
    // first push, kept for a manual undo. `last_*` is the most recent attempt of any kind, for the
    // status line in Settings. No message text is kept, only ids and instants.
    "
    CREATE TABLE upstream_clear (
        channel_id         TEXT    PRIMARY KEY NOT NULL,
        mode               TEXT    NOT NULL CHECK (mode IN ('off', 'dry_run', 'on')),
        set_at_ms          INTEGER NOT NULL,
        enabled_at_ms      INTEGER,
        pushed_message_id  TEXT,
        pushed_message_ms  INTEGER,
        pushed_result      TEXT,
        pushed_target      TEXT,
        pushed_previous    TEXT,
        pushed_at_ms       INTEGER,
        previous_cursor    TEXT,
        last_message_id    TEXT,
        last_message_ms    INTEGER,
        last_result        TEXT,
        last_target        TEXT,
        last_previous      TEXT,
        last_error         TEXT,
        last_at_ms         INTEGER,
        failures           INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    ",
    // v12 — the owner's reading bookmark, one per channel. `#240 reading-bookmark`.
    //
    // ONE new table and nothing else, for the reason v10 gives. One row per channel at most, and
    // only for a channel the owner has set one in, so `Retention` does not reach it: the allowlist
    // bounds it, as it bounds `read_marks`. A cleared bookmark KEEPS its row, with the anchor
    // columns NULL, so its revision goes on growing and a page holding an older one is refused;
    // only the purge deletes rows, and the next revision then starts from the clock
    // (`super::next_pin_revision`). Ids and an instant, and no message text.
    "
    CREATE TABLE bookmarks (
        channel_id TEXT    PRIMARY KEY NOT NULL,
        message_id TEXT,
        place      TEXT    CHECK (place IN ('above', 'below')),
        sent_at    TEXT,
        thread_id  TEXT,
        set_at_ms  INTEGER NOT NULL,
        revision   INTEGER NOT NULL,
        CHECK ((message_id IS NULL) = (place IS NULL)),
        CHECK ((message_id IS NULL) = (sent_at IS NULL)),
        CHECK (message_id IS NOT NULL OR thread_id IS NULL)
    ) STRICT;
    ",
    // v13 — whether the voice agent must ask before it sends. `#264 voice-send-approval`.
    //
    // ONE row or none, for the reason `noise_rules` gives: no row means the owner has never chosen,
    // so the configuration file's `[conversation] ask_before_send` stands in, and a row holding 1
    // or 0 is his own choice. Nothing is inserted here, because seeding the default would make
    // "never chosen" and "chose the default" indistinguishable. One boolean and an instant; no
    // text of any kind.
    "
    CREATE TABLE voice_settings (
        id              INTEGER PRIMARY KEY CHECK (id = 1),
        ask_before_send INTEGER NOT NULL CHECK (ask_before_send IN (0, 1)),
        set_at_ms       INTEGER NOT NULL
    ) STRICT;
    ",
    // v14 — the length a cached summary was cut at. `#208 persistent-cache`, milestone
    // `summary-keep`.
    //
    // ONE nullable column and nothing else: every existing row reads NULL, "whole", until the
    // first start re-keys the rows of the previous policy version and marks the ones it can see
    // were cut (`StateStore::rekey_summaries`). A summary is now filed uncut up to a generous
    // ceiling and cut when it is served, so a cap change re-derives nothing unless a stored answer
    // was cut shorter than the new cap; this column is how a stored answer says so. No text.
    //
    // This step's place in the ladder is all that numbers it: a step landed meanwhile goes before
    // it, and the tests find it by what it does rather than by its index.
    "
    ALTER TABLE summaries ADD COLUMN cut_at INTEGER;
    ",
    // v15 — the owner's own words for the voice agent. `#272 voice-agent-instructions`.
    //
    // ONE row or none, for the reason `voice_settings` gives: no row means he has never saved
    // anything, so the agent gets the shipped prompt. `instructions` is '' for none.
    // `system_prompt` is his edited copy of the base prompt, NULL for the shipped one, and
    // `edited_from` the prompt version that copy was made from, present exactly when the copy is.
    // His own text, which he wrote and nobody else's; no channel text is ever kept here.
    "
    CREATE TABLE voice_prompt (
        id            INTEGER PRIMARY KEY CHECK (id = 1),
        instructions  TEXT    NOT NULL,
        system_prompt TEXT,
        edited_from   INTEGER,
        set_at_ms     INTEGER NOT NULL,
        CHECK ((system_prompt IS NULL) = (edited_from IS NULL))
    ) STRICT;
    ",
    // v16 — the tag the server puts before every message the voice agent posts. `#303
    // voice-post-prefix`.
    //
    // ONE row or none, for the reason `voice_settings` gives: no row means the owner has never
    // saved one, so the shipped default is used, and a row holding '' is his choice to turn the tag
    // off. Seeding the default would make "never set" and "set to the default" indistinguishable,
    // and an empty column could not then say "off". A table of its own rather than a column on
    // `voice_prompt`, because that row's absence already means "the shipped prompt", and resetting
    // one must not reach the other. His own text; no channel text is ever kept here.
    //
    // This step's place in the ladder is all that numbers it: a step landed meanwhile goes before
    // it, and the tests find it by what it does rather than by its index.
    "
    CREATE TABLE voice_post_prefix (
        id        INTEGER PRIMARY KEY CHECK (id = 1),
        prefix    TEXT    NOT NULL,
        set_at_ms INTEGER NOT NULL
    ) STRICT;
    ",
    // v17 — what a transcript row records beyond words. `#270 voice-transcript-markers`.
    //
    // ONE nullable column and nothing else: every existing row reads NULL, an ordinary turn. It
    // holds `super::TurnDetail` as JSON, written only by this server — a `sent` row from its own
    // copy of the send, a `marker` from a request it validated, the tag on a spoken yes the page
    // acted on. No new table: these rows are turns, so retention, forgetting a conversation and
    // the purge reach them exactly as they reach what was said. ADD COLUMN rewrites nothing.
    //
    // This step's place in the ladder is all that numbers it; the tests find it by what it does.
    "
    ALTER TABLE turns ADD COLUMN detail TEXT;
    ",
    // v18 — the colour of each thread, assigned here. `#427 server-thread-hues`.
    //
    // ONE new table and nothing else, for the reason v10 gives. Two ids, a hue, the root's
    // instant where known, and the order assignments were made in — no message text, so like
    // `dismissals` it is bounded by a count (`super::MAX_THREAD_HUES_PER_CHANNEL`, the oldest
    // assignment going first) and never by an age. `hue` is whole degrees, checked into the
    // wheel here so a value outside it cannot be stored even by a hand-edited file's next write.
    //
    // This step's place in the ladder is all that numbers it; the tests find it by what it does.
    "
    CREATE TABLE thread_hues (
        channel_id   TEXT    NOT NULL,
        thread_id    TEXT    NOT NULL,
        hue          INTEGER NOT NULL CHECK (hue >= 0 AND hue < 360),
        root_at_ms   INTEGER,
        seq          INTEGER NOT NULL,
        assigned_at_ms INTEGER NOT NULL,
        PRIMARY KEY (channel_id, thread_id)
    ) STRICT;

    CREATE INDEX thread_hues_by_assignment ON thread_hues (channel_id, seq);
    ",
    // v19 — the owner's synced client settings. `#457 settings-server-side`.
    //
    // ONE new table and nothing else, for the reason v10 gives. A row per setting the
    // owner has actually chosen on some device: its `localStorage` key, the exact string
    // the page keeps under it, and when this server took it, which is the stamp per-key
    // last-writer-wins compares. No row means never chosen, so the shipped default
    // stands; nothing seeds a default here, for the reason `voice_settings` gives. Not
    // covered by an age limit, for that table's reason; the purge does reach it. The
    // values are the owner's own choices — short strings the page writes, bounded by
    // `crate::client_settings::MAX_VALUE_BYTES` before they arrive — and no channel
    // text is ever kept here.
    //
    // This step's place in the ladder is all that numbers it; the tests find it by what
    // it does.
    "
    CREATE TABLE client_settings (
        key        TEXT    PRIMARY KEY,
        value      TEXT    NOT NULL,
        updated_ms INTEGER NOT NULL
    ) STRICT;
    ",
    // v20 — evicted thread hues, and read-mark epochs. `#458 replication-c9-lattice-fixes`.
    //
    // `thread_hue_tombstones` holds what the `thread_hues` bound evicted, so a thread read again
    // is given back its colour (`super::MAX_THREAD_HUE_TOMBSTONES_PER_CHANNEL`, the oldest
    // assignment going first). Same columns, same reasoning: no message text, bounded by count.
    //
    // `read_mark_epochs` makes forgetting a read mark a step forward rather than a loss of
    // memory: a forget bumps the channel's epoch, and a mark that names an older epoch is not
    // applied. One row per channel ever forgotten, bounded by the allowlist like `read_marks`.
    "
    CREATE TABLE thread_hue_tombstones (
        channel_id   TEXT    NOT NULL,
        thread_id    TEXT    NOT NULL,
        hue          INTEGER NOT NULL CHECK (hue >= 0 AND hue < 360),
        root_at_ms   INTEGER,
        seq          INTEGER NOT NULL,
        PRIMARY KEY (channel_id, thread_id)
    ) STRICT;

    CREATE INDEX thread_hue_tombstones_by_assignment ON thread_hue_tombstones (channel_id, seq);

    CREATE TABLE read_mark_epochs (
        channel_id TEXT    PRIMARY KEY NOT NULL,
        epoch      INTEGER NOT NULL
    ) STRICT;
    ",
    // v21 — the send log's settled posts. `#471 replication-c5-post-keys`.
    //
    // One row per idempotency key: what the post it names came to, as the send log's own JSON
    // record (`crate::post_keys::Kept`), and when. It holds the owner's own words, as `turns`
    // does, so it is bounded by age (`super::POST_KEY_KEEP_MS`) as well as by count
    // (`super::MAX_POST_KEYS`), both in the write that files a row, and the purge takes it.
    "
    CREATE TABLE post_keys (
        key    TEXT    PRIMARY KEY NOT NULL,
        record TEXT    NOT NULL,
        at_ms  INTEGER NOT NULL
    ) STRICT;

    CREATE INDEX post_keys_by_age ON post_keys (at_ms);
    ",
    // v22 — the owner's own messages start read, as recorded state. `#549 own-read-stored`.
    //
    // `dismissals.own` says who wrote a Done mark: 0 the reader, 1 "Mark my own messages as read"
    // at a message's first sight here (or its "Apply to existing messages"). Each class is held
    // under `Retention::max_dismissals` apart, so a busy owner's own words never evict the marks he
    // made himself. Every row before this step is the reader's, which is the column's default.
    //
    // `own_decided` records which of his messages have had their first read state decided, Done
    // or not: decided once, never again, so one he put back stays unread across restarts and
    // re-reads. Two ids, the message's position and an instant, no message text, bounded by
    // `super::own_decided_bound`, the OLDEST MESSAGES going first — not the oldest decisions, which
    // a walk back through old history would make of recent messages' rows.
    "
    ALTER TABLE dismissals ADD COLUMN own INTEGER NOT NULL DEFAULT 0 CHECK (own IN (0, 1));

    CREATE TABLE own_decided (
        channel_id TEXT    NOT NULL,
        message_id TEXT    NOT NULL,
        numeric    INTEGER NOT NULL,
        at_ms      INTEGER NOT NULL,
        PRIMARY KEY (channel_id, message_id)
    ) STRICT;

    CREATE INDEX own_decided_by_position ON own_decided (numeric);
    ",
    // v23 — each channel's own history mode. `#602 history-settings-and-limits`. One row per
    // channel the owner chose for in Settings; no row follows `[message_cache] backfill`.
    "
    CREATE TABLE history_modes (
        channel_id TEXT    PRIMARY KEY NOT NULL,
        mode       TEXT    NOT NULL CHECK (mode IN ('recent', 'full')),
        updated_ms INTEGER NOT NULL
    ) STRICT;
    ",
    // v24 — which message each reply this server posted answers. `#934
    // voice-page-reply-parent-arrow`; see `crate::reply_pointers`. One row per reply, ids only, no
    // words, bounded by count (`super::MAX_REPLY_POINTERS`) in the write that files a row.
    "
    CREATE TABLE reply_pointers (
        message_id TEXT    PRIMARY KEY NOT NULL,
        channel_id TEXT    NOT NULL,
        reply_to   TEXT    NOT NULL,
        at_ms      INTEGER NOT NULL
    ) STRICT;

    CREATE INDEX reply_pointers_by_age ON reply_pointers (at_ms);
    ",
    // v25 — Discuss records, one JSON row per channel/thread. `discuss-transcript-persist`.
    "
    CREATE TABLE discuss_records (
        channel_id TEXT    NOT NULL,
        thread_id  TEXT    NOT NULL,
        record     TEXT    NOT NULL,
        updated_ms INTEGER NOT NULL,
        PRIMARY KEY (channel_id, thread_id)
    ) STRICT;
    ",
    // v26 — the owner's thread pins. `#1550 thread-list-pins`. Separate from
    // message `pins` (v10): no snapshot, only the pin choice per thread. A
    // bang-bound thread needs no row (pinned by default); `pinned = 0` records
    // its unpin. Ids only, no message text.
    "
    CREATE TABLE thread_pins (
        channel_id TEXT    NOT NULL,
        thread_id  TEXT    NOT NULL,
        pinned     INTEGER NOT NULL CHECK (pinned IN (0, 1)),
        updated_ms INTEGER NOT NULL,
        PRIMARY KEY (channel_id, thread_id)
    ) STRICT;

    CREATE TABLE thread_pin_revisions (
        channel_id TEXT    PRIMARY KEY NOT NULL,
        revision   INTEGER NOT NULL
    ) STRICT;
    ",
];

/// A [`StateStore`] backed by one SQLite file.
pub struct SqliteStore {
    connection: Arc<Mutex<Connection>>,
    /// The synced-settings document as last written, held in memory: at most a few dozen
    /// tiny entries, read on the owner's interactive path (every page load, several times
    /// a minute) and written only here. `#2066 vibe-talk-page-freeze`: that read used to
    /// queue behind every other holder of the one connection — a two-second
    /// client-settings answer beside a long timeline read — so it is answered from this
    /// copy, which `open` loads and every write replaces under the connection's own lock.
    client_settings_held: Arc<RwLock<Option<Vec<crate::client_settings::SyncedSetting>>>>,
    retention: Retention,
    path: PathBuf,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore")
            .field("path", &self.path)
            .field("retention", &self.retention)
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Open — creating if absent — the database at `path`, and bring its schema up to date.
    ///
    /// The parent directory is created `0700` and the file is set to `0600`, because what lands
    /// in it is the owner's speech and other people's channel text. On a non-Unix host those
    /// calls do not exist and the modes are simply not applied; the deployment this project has
    /// is a Linux container.
    ///
    /// # Errors
    ///
    /// [`StoreError::Backend`] when the directory cannot be created, the file cannot be opened,
    /// or the schema cannot be applied — including the case where the file was written by a
    /// newer version of this server.
    pub fn open(path: &Path, retention: Retention) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            create_private_dir(parent)?;
        }
        let connection = Connection::open(path).map_err(|error| {
            StoreError::Backend(format!("cannot open {}: {error}", path.display()))
        })?;
        restrict_file(path)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(backend)?;
        // What is deleted is overwritten, not left in free pages for anyone who reads the file:
        // the purge, a pruned summary, a hidden channel's summaries. Per connection, so on every
        // open; the bundled SQLite is not built with it on. `#208 persistent-cache`.
        connection
            .pragma_update(None, "secure_delete", "ON")
            .map_err(backend)?;
        migrate(&connection)?;
        // `#1608 agent-transcripts-timeline`, under the #1825 rollback rule:
        // the transcript-class table is additive and OUTSIDE the migration
        // ladder, so a database this build wrote still opens under an older
        // binary (which simply never reads the table). One row per classed
        // day-thread: the durable record the Transcripts index reads
        // (design section 2.2). Ids and the class only, no text.
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS thread_class (
                    channel_id TEXT    NOT NULL,
                    thread_id  TEXT    NOT NULL,
                    agent      TEXT    NOT NULL,
                    team       TEXT,
                    day        TEXT    NOT NULL,
                    source     TEXT    NOT NULL,
                    decided_ms INTEGER NOT NULL,
                    PRIMARY KEY (channel_id, thread_id)
                ) STRICT;",
            )
            .map_err(backend)?;
        // `#3453 vibe-talk-system-messages`, under the same rule and beside
        // it for the same reason: this server's own infrastructure threads
        // are additive and outside the ladder, so a rolled-back binary opens
        // the file and simply never reads them. A table of its own rather
        // than a wider `thread_class`, whose transcript shape has NOT NULL
        // agent and day columns a weekly definition thread can't fill.
        // `root_message_id` isn't decoration — an unanswered root has no
        // thread column in the cache, so it's the only handle layout has —
        // and there's deliberately no uniqueness by week. Ids, a class and
        // two times; no text.
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS system_thread (
                    channel_id      TEXT    NOT NULL,
                    thread_id       TEXT    NOT NULL,
                    kind            TEXT    NOT NULL,
                    source          TEXT    NOT NULL,
                    week            TEXT,
                    root_message_id TEXT,
                    decided_ms      INTEGER NOT NULL,
                    surfaced_ms     INTEGER,
                    PRIMARY KEY (channel_id, thread_id)
                ) STRICT;
                 CREATE INDEX IF NOT EXISTS system_thread_kind_week
                    ON system_thread(channel_id, kind, week);",
            )
            .map_err(backend)?;
        // `#1825 vibe-talk-hashtag-labels`: the label-group tables live OUTSIDE the
        // migration ladder ON PURPOSE, so a binary-switch rollback stays possible:
        // `migrate_through` refuses any file whose `user_version` exceeds the
        // ladder a binary knows, so a ladder step here would make the previous
        // binary unable to open this database at all. These tables are purely
        // additive (nothing older references them), so creating them if absent
        // leaves `user_version` untouched and a rolled-back binary serves as
        // before. A future ladder step that touches them must CREATE IF NOT
        // EXISTS and adopt them, never assume their absence.
        ensure_label_group_tables(&connection)?;
        // `#2279 vibe-talk-post-facto-labels`: the labels added from a message's
        // menu live outside the ladder for the label groups' reason above.
        ensure_message_label_tables(&connection)?;
        // `#1840 vibe-talk-draft-sync-across-devices`: synced composer drafts
        // live OUTSIDE the migration ladder for the thread_class reason above:
        // purely additive, so a rolled-back binary opens the database and
        // simply never reads them. One row per (channel, thread, scope): the
        // owner's unsent words, kept only on their own server.
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS composer_drafts (
                    channel_id   TEXT    NOT NULL,
                    thread_id    TEXT    NOT NULL,
                    scope        TEXT    NOT NULL,
                    text         TEXT    NOT NULL,
                    device_id    TEXT    NOT NULL,
                    device_label TEXT    NOT NULL,
                    updated_ms   INTEGER NOT NULL,
                    version      INTEGER NOT NULL,
                    PRIMARY KEY (channel_id, thread_id, scope)
                ) STRICT;",
            )
            .map_err(backend)?;
        // `#2859`: a draft's mention picks ride in their own column, added the same additive
        // way: a rolled-back binary selects its named columns and never reads this one.
        ensure_composer_draft_mentions(&connection)?;
        // `voice-full-context-restore`: journalled tool results, additive and outside the
        // ladder for the thread_class reason above. The foreign key is the point: forgetting,
        // pruning or purging a conversation cannot leave channel text behind here.
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS tool_journal (
                    conversation_id TEXT    NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
                    seq             INTEGER NOT NULL,
                    tool            TEXT    NOT NULL,
                    arguments       TEXT    NOT NULL,
                    result          TEXT    NOT NULL,
                    is_error        INTEGER NOT NULL CHECK (is_error IN (0, 1)),
                    at_ms           INTEGER NOT NULL,
                    result_cut      INTEGER NOT NULL CHECK (result_cut IN (0, 1)),
                    shown           TEXT    NOT NULL,
                    PRIMARY KEY (conversation_id, seq)
                ) STRICT;",
            )
            .map_err(backend)?;
        // The held copy starts as the document stands, so the first read never waits
        // either (`#2066`); a file whose settings cannot be read is not opened at all.
        let held = read_client_settings(&connection)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            client_settings_held: Arc::new(RwLock::new(Some(held))),
            retention,
            path: path.to_owned(),
        })
    }

    /// The file this store lives in.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run one closure against the connection on the blocking pool.
    async fn with_connection<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
    {
        let connection = Arc::clone(&self.connection);
        tokio::task::spawn_blocking(move || {
            let mut guard = connection.lock().unwrap_or_else(PoisonError::into_inner);
            work(&mut guard)
        })
        .await
        .map_err(|error| StoreError::Backend(format!("the storage task did not finish: {error}")))?
    }
}

/// A content hash as text.
///
/// TEXT rather than INTEGER because SQLite's integers are signed 64-bit and the hash is unsigned:
/// storing it as a number means a wrapping cast at both ends, which is one more place for the two
/// directions to disagree. Hexadecimal is also what a person greps for.
fn hex(content_hash: u64) -> String {
    format!("{content_hash:016x}")
}

fn backend(error: rusqlite::Error) -> StoreError {
    StoreError::Backend(error.to_string())
}

/// The columns a system row is read from, in the order
/// [`system_thread_row`] expects them.
const SYSTEM_THREAD_COLUMNS: &str =
    "channel_id, thread_id, kind, source, week, root_message_id, decided_ms, surfaced_ms";

/// One `system_thread` row, exactly as it stands. Kind and source are open
/// strings (`#3453`), so a row a newer build wrote reads back here as system
/// instead of being skipped the way an unknown transcript source is.
fn system_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<super::SystemThreadRow> {
    Ok(super::SystemThreadRow {
        channel: ChannelId(row.get(0)?),
        thread_id: row.get(1)?,
        system: crate::system_threads::SystemThread {
            kind: row.get(2)?,
            source: row.get(3)?,
        },
        week: row.get(4)?,
        root_message_id: row.get::<_, Option<String>>(5)?.map(MessageId),
        decided_ms: row.get(6)?,
        surfaced_ms: row.get(7)?,
    })
}

/// One system thread, when a row stands for it.
fn read_system_thread(
    connection: &Connection,
    channel: &str,
    thread_id: &str,
) -> Result<Option<super::SystemThreadRow>, StoreError> {
    connection
        .query_row(
            &format!(
                "SELECT {SYSTEM_THREAD_COLUMNS} FROM system_thread \
                 WHERE channel_id = ?1 AND thread_id = ?2"
            ),
            rusqlite::params![channel, thread_id],
            system_thread_row,
        )
        .optional()
        .map_err(backend)
}

/// Every system row of one channel, or of the whole file where no channel
/// is named (`#3468`, for the read-only reader below). The two questions
/// get their own statements rather than one statement with a nullable
/// parameter in it, so the channel read the server makes on every resolve
/// keeps the plan its primary key gives it.
fn read_system_threads(
    connection: &Connection,
    channel: Option<&str>,
) -> Result<Vec<super::SystemThreadRow>, StoreError> {
    let sql = match channel {
        Some(_) => format!(
            "SELECT {SYSTEM_THREAD_COLUMNS} FROM system_thread \
             WHERE channel_id = ?1 ORDER BY thread_id ASC"
        ),
        None => format!(
            "SELECT {SYSTEM_THREAD_COLUMNS} FROM system_thread \
             ORDER BY channel_id ASC, thread_id ASC"
        ),
    };
    let mut statement = connection.prepare(&sql).map_err(backend)?;
    let rows = match channel {
        Some(channel) => statement.query_map([channel], system_thread_row),
        None => statement.query_map([], system_thread_row),
    }
    .map_err(backend)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(backend)
}

/// Every classed transcript of one channel, or of the whole file where no
/// channel is named (`#3468`), as [`read_system_threads`] answers its
/// table. A source this build doesn't know is skipped either way, which is
/// the transcript row's own rule and not the system row's.
fn read_transcript_threads(
    connection: &Connection,
    channel: Option<&str>,
) -> Result<Vec<super::TranscriptThreadRow>, StoreError> {
    let sql = match channel {
        Some(_) => {
            "SELECT channel_id, thread_id, agent, team, day, source, decided_ms \
             FROM thread_class WHERE channel_id = ?1 ORDER BY thread_id ASC"
        }
        None => {
            "SELECT channel_id, thread_id, agent, team, day, source, decided_ms \
             FROM thread_class ORDER BY channel_id ASC, thread_id ASC"
        }
    };
    let mut statement = connection.prepare(sql).map_err(backend)?;
    let read = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, i64>(6)?,
        ))
    };
    let rows = match channel {
        Some(channel) => statement.query_map([channel], read),
        None => statement.query_map([], read),
    }
    .map_err(backend)?;
    let mut found = Vec::new();
    for row in rows {
        let (channel_id, thread_id, agent, team, day, source, decided_ms) = row.map_err(backend)?;
        let Some(source) = crate::transcripts::ClassSource::parse(&source) else {
            continue;
        };
        found.push(super::TranscriptThreadRow {
            channel: ChannelId(channel_id),
            thread_id,
            class: crate::transcripts::ThreadClass {
                agent,
                team,
                day,
                source,
            },
            decided_ms,
        });
    }
    Ok(found)
}

/// How long a synced composer draft is kept, in milliseconds: seven days.
/// `#1840 vibe-talk-draft-sync-across-devices`.
const DRAFT_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The most synced composer drafts kept at once; the oldest go first. `#1840`.
const MAX_COMPOSER_DRAFTS: i64 = 200;

/// The largest synced draft text accepted, in bytes. `#1840`.
pub const MAX_DRAFT_BYTES: usize = 32 * 1024;

/// The most mention picks one synced draft carries. `#2859`.
pub const MAX_DRAFT_MENTIONS: usize = 64;

/// The longest mention pick id accepted, in characters. `#2859`.
pub const MAX_DRAFT_MENTION_ID_CHARS: usize = 64;

/// The longest mention pick name accepted, in characters. `#2859`.
pub const MAX_DRAFT_MENTION_NAME_CHARS: usize = 128;

/// Give `composer_drafts` its mention picks column where an older database lacks it. `#2859`.
fn ensure_composer_draft_mentions(connection: &Connection) -> Result<(), StoreError> {
    let held: bool = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('composer_drafts') WHERE name = 'mentions'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(backend)?
        > 0;
    if !held {
        connection
            .execute_batch(
                "ALTER TABLE composer_drafts ADD COLUMN mentions TEXT NOT NULL DEFAULT '[]';",
            )
            .map_err(backend)?;
    }
    Ok(())
}

/// The picks one stored `mentions` column holds. Written only by this store, so a column that
/// does not parse is a backend fault, said as one rather than read as no picks.
fn draft_mentions_of(stored: &str) -> Result<Vec<crate::contract::DraftMention>, StoreError> {
    serde_json::from_str(stored).map_err(|error| {
        StoreError::Backend(format!("a synced draft's mentions do not parse: {error}"))
    })
}

/// One stored composer draft, when the scope holds one. `#1840`.
fn read_composer_draft(
    connection: &Connection,
    channel: &ChannelId,
    thread: &str,
    scope: crate::contract::DraftScope,
) -> Result<Option<crate::contract::ComposerDraft>, StoreError> {
    let held = connection
        .query_row(
            "SELECT text, mentions, device_id, device_label, updated_ms, version FROM composer_drafts \
             WHERE channel_id = ?1 AND thread_id = ?2 AND scope = ?3",
            rusqlite::params![channel.as_str(), thread, scope.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()
        .map_err(backend)?;
    match held {
        None => Ok(None),
        Some((text, mentions, device_id, device_label, updated_ms, version)) => {
            Ok(Some(crate::contract::ComposerDraft {
                channel_id: channel.as_str().to_owned(),
                thread_id: thread.to_owned(),
                scope,
                text,
                mentions: draft_mentions_of(&mentions)?,
                device_id,
                device_label,
                updated_ms,
                version,
            }))
        }
    }
}

/// The whole synced-settings document, by key. `#457 settings-server-side`. One reader
/// for the read and for a write's answer, so the two can never describe the document
/// differently.
fn read_client_settings(
    connection: &Connection,
) -> Result<Vec<crate::client_settings::SyncedSetting>, StoreError> {
    let mut statement = connection
        .prepare("SELECT key, value, updated_ms FROM client_settings ORDER BY key ASC")
        .map_err(backend)?;
    let rows = statement
        .query_map([], |row| {
            Ok(crate::client_settings::SyncedSetting {
                key: row.get(0)?,
                value: Some(row.get(1)?),
                updated_ms: row.get(2)?,
            })
        })
        .map_err(backend)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(backend)?);
    }
    Ok(out)
}

/// What one classification needs from a store file, read whole and
/// read-only (`#3468`): every transcript and system row, and the synced
/// settings the who-is-who choice stands in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OfflineRows {
    /// `thread_class`, every channel's.
    pub(crate) transcripts: Vec<super::TranscriptThreadRow>,
    /// `system_thread`, every channel's, surfaced rows included.
    pub(crate) system: Vec<super::SystemThreadRow>,
    /// `client_settings`, by key. The surfacing test reads the owner's
    /// identity choice from here, so a reader that skipped it would
    /// surface a thread the server wouldn't, and the other way round.
    pub(crate) settings: Vec<crate::client_settings::SyncedSetting>,
}

/// [`OfflineRows`] from the store file at `path`, without opening a store
/// (`#3468`).
///
/// [`SqliteStore::open`] is the wrong door for the cache-only CLI. It
/// creates the parent directory and the file, restricts their modes and
/// migrates whatever it finds, and a local reader that asked to search a
/// cache shouldn't leave a migrated database behind — least of all one a
/// rolled-back server then has to open. So this opens the file read-only
/// and takes the three tables as they stand, in one snapshot, with a busy
/// timeout for the live writer it may be sitting beside.
///
/// A table that isn't there answers empty. `thread_class` and
/// `system_thread` are additive and outside the migration ladder, and a
/// file written before either of them, or before the settings step,
/// simply hasn't recorded anything yet, which is a settled answer rather
/// than a failure. Everything else fails. A file that exists and can't be
/// read — corrupt, locked past the timeout, somebody else's database with
/// a table of one of these names and none of its columns — mustn't stand
/// in for an empty store, because guessing empty shows infrastructure as
/// ordinary work exactly when something's already wrong. `None` is only
/// a path with nothing at it, which the caller treats as the deployment
/// having no store.
///
/// # Errors
///
/// [`StoreError::Backend`], when a file is there and won't answer.
pub(crate) fn read_offline_rows(path: &Path) -> Result<Option<OfflineRows>, StoreError> {
    if !path.exists() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        StoreError::Backend(format!(
            "cannot open the state store {} read-only: {error}",
            path.display()
        ))
    })?;
    // The server's own connection sets no timeout, since it holds the one
    // connection; this reader sits beside that writer, so it waits the
    // way the cache's readers do.
    connection
        .busy_timeout(std::time::Duration::from_millis(2000))
        .map_err(backend)?;
    let snapshot = connection.unchecked_transaction().map_err(backend)?;
    let held = |table: &str| -> Result<bool, StoreError> {
        snapshot
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .map_err(backend)
    };
    let rows = OfflineRows {
        transcripts: if held("thread_class")? {
            read_transcript_threads(&snapshot, None)?
        } else {
            Vec::new()
        },
        system: if held("system_thread")? {
            read_system_threads(&snapshot, None)?
        } else {
            Vec::new()
        },
        settings: if held("client_settings")? {
            read_client_settings(&snapshot)?
        } else {
            Vec::new()
        },
    };
    snapshot.finish().map_err(backend)?;
    Ok(Some(rows))
}

/// The label-group tables (`#1825`), created if absent. NOT a migration: see
/// the call in [`SqliteStore::open`] for why they live outside [`MIGRATIONS`].
/// Idempotent by construction (`IF NOT EXISTS`), so opening any database —
/// fresh, current, or one a newer binary already added them to — is safe.
fn ensure_label_group_tables(connection: &Connection) -> Result<(), StoreError> {
    connection
        .execute_batch(
            "
            CREATE TABLE IF NOT EXISTS label_groups (
                group_id   INTEGER PRIMARY KEY,
                display    TEXT    NOT NULL,
                created_ms INTEGER NOT NULL,
                updated_ms INTEGER NOT NULL
            ) STRICT;

            CREATE TABLE IF NOT EXISTS label_group_spellings (
                spelling TEXT    PRIMARY KEY NOT NULL,
                group_id INTEGER NOT NULL REFERENCES label_groups(group_id)
            ) STRICT;

            CREATE TABLE IF NOT EXISTS label_group_state (
                id       INTEGER PRIMARY KEY CHECK (id = 1),
                revision INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .map_err(backend)
}

/// The menu-label tables (`#2279 vibe-talk-post-facto-labels`), created if absent. NOT a
/// migration, for [`ensure_label_group_tables`]' reason: purely additive, so an older binary
/// opens the database and never reads them, and `user_version` stays where it was. `origin` is
/// `manual` for every row today; it is there so later origins (#2234's glossary) can share the
/// table without a change of shape.
fn ensure_message_label_tables(connection: &Connection) -> Result<(), StoreError> {
    connection
        .execute_batch(
            "
            CREATE TABLE IF NOT EXISTS message_labels (
                channel_id TEXT    NOT NULL,
                message_id TEXT    NOT NULL,
                name       TEXT    NOT NULL,
                origin     TEXT    NOT NULL DEFAULT 'manual',
                added_ms   INTEGER NOT NULL,
                PRIMARY KEY (channel_id, message_id, name)
            ) STRICT;

            CREATE TABLE IF NOT EXISTS message_label_state (
                id       INTEGER PRIMARY KEY CHECK (id = 1),
                revision INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .map_err(backend)
}

/// Every menu label in `connection`, oldest first, with their revision.
fn message_labels_in(connection: &Connection) -> Result<super::MessageLabels, StoreError> {
    let mut statement = connection
        .prepare(
            "SELECT channel_id, message_id, name, added_ms FROM message_labels \
             WHERE origin = 'manual' ORDER BY added_ms, rowid",
        )
        .map_err(backend)?;
    let rows = statement
        .query_map([], |row| {
            Ok(super::MessageLabelRow {
                channel_id: row.get(0)?,
                message_id: row.get(1)?,
                name: row.get(2)?,
                added_ms: row.get(3)?,
            })
        })
        .map_err(backend)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(backend)?);
    }
    let revision: i64 = connection
        .query_row(
            "SELECT revision FROM message_label_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend)?
        .unwrap_or(0);
    Ok(super::MessageLabels {
        rows: out,
        revision,
    })
}

/// One message's menu labels, oldest first.
fn message_label_names(
    connection: &Connection,
    channel: &str,
    message: &str,
) -> Result<Vec<String>, StoreError> {
    let mut statement = connection
        .prepare(
            "SELECT name FROM message_labels WHERE channel_id = ?1 AND message_id = ?2 \
             AND origin = 'manual' ORDER BY added_ms, rowid",
        )
        .map_err(backend)?;
    let rows = statement
        .query_map(rusqlite::params![channel, message], |row| row.get(0))
        .map_err(backend)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(backend)?);
    }
    Ok(out)
}

/// Advance the menu labels' revision, as the pins' revisions advance.
fn bump_message_label_revision(connection: &Connection) -> Result<i64, StoreError> {
    let previous: i64 = connection
        .query_row(
            "SELECT revision FROM message_label_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend)?
        .unwrap_or(0);
    let revision = super::next_pin_revision(previous, now_ms());
    connection
        .execute(
            "INSERT INTO message_label_state (id, revision) VALUES (1, ?1) \
             ON CONFLICT(id) DO UPDATE SET revision = excluded.revision",
            rusqlite::params![revision],
        )
        .map_err(backend)?;
    Ok(revision)
}

/// Every label group in `connection`, by display, with the shared revision.
fn label_groups_in(connection: &Connection) -> Result<super::LabelGroups, StoreError> {
    let mut statement = connection
        .prepare(
            "SELECT g.group_id, g.display, g.created_ms, g.updated_ms, s.spelling \
             FROM label_groups g LEFT JOIN label_group_spellings s ON s.group_id = g.group_id \
             ORDER BY g.display, s.spelling",
        )
        .map_err(backend)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })
        .map_err(backend)?;
    let mut groups: Vec<super::LabelGroup> = Vec::new();
    for row in rows {
        let (id, display, created_ms, updated_ms, spelling) = row.map_err(backend)?;
        if groups.last().map(|g: &super::LabelGroup| g.id) != Some(id) {
            groups.push(super::LabelGroup {
                id,
                display,
                spellings: Vec::new(),
                created_ms,
                updated_ms,
            });
        }
        if let (Some(group), Some(spelling)) = (groups.last_mut(), spelling) {
            group.spellings.push(spelling);
        }
    }
    let revision: i64 = connection
        .query_row(
            "SELECT revision FROM label_group_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend)?
        .unwrap_or(0);
    Ok(super::LabelGroups { groups, revision })
}

/// Grow the label-group revision and return it (pins' `next_pin_revision` rule).
fn bump_label_group_revision(connection: &Connection) -> Result<i64, StoreError> {
    let previous: i64 = connection
        .query_row(
            "SELECT revision FROM label_group_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend)?
        .unwrap_or(0);
    let revision = super::next_pin_revision(previous, now_ms());
    connection
        .execute(
            "INSERT INTO label_group_state (id, revision) VALUES (1, ?1) \
             ON CONFLICT(id) DO UPDATE SET revision = excluded.revision",
            rusqlite::params![revision],
        )
        .map_err(backend)?;
    Ok(revision)
}

/// Refuse when any of `spellings` already belongs to a group other than
/// `except` (`None` on create): a spelling has at most one group.
fn refuse_grouped_spellings(
    connection: &Connection,
    spellings: &[String],
    except: Option<i64>,
) -> Result<(), StoreError> {
    for spelling in spellings {
        let owner: Option<i64> = connection
            .query_row(
                "SELECT group_id FROM label_group_spellings WHERE spelling = ?1",
                rusqlite::params![spelling],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        if let Some(owner) = owner.filter(|owner| Some(*owner) != except) {
            let display: String = connection
                .query_row(
                    "SELECT display FROM label_groups WHERE group_id = ?1",
                    rusqlite::params![owner],
                    |row| row.get(0),
                )
                .map_err(backend)?;
            return Err(StoreError::BadId(format!(
                "#{spelling} already belongs to the label group \"{display}\"; dissolve or edit that group first"
            )));
        }
    }
    Ok(())
}

/// Apply every migration this file has not seen yet.
fn migrate(connection: &Connection) -> Result<(), StoreError> {
    migrate_through(connection, MIGRATIONS)
}

/// Apply every step of `steps` this file has not seen yet. [`migrate`] with the ladder as an
/// argument, so a test can walk one that fails partway.
fn migrate_through(connection: &Connection, steps: &[&str]) -> Result<(), StoreError> {
    let applied: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(backend)?;
    let applied = usize::try_from(applied)
        .map_err(|_| StoreError::Backend("the schema version is negative".to_owned()))?;
    if applied > steps.len() {
        // Refuse rather than guess. A file from a newer server has tables and columns this code
        // does not know about, and writing to it with the old statements is how a downgrade
        // silently corrupts data.
        return Err(StoreError::Backend(format!(
            "this database is at schema version {applied}, but this server only knows {}; it was \
             written by a newer vibe-talk and will not be downgraded",
            steps.len()
        )));
    }
    for (index, statement) in steps.iter().enumerate().skip(applied) {
        // ONE TRANSACTION PER STEP, its version stamp included. SQLite's DDL and `user_version`
        // are both transactional, so a step that fails — or a process that dies in the middle of
        // one — leaves the file exactly at the previous version rather than holding half a step's
        // tables under the old number, which the next start would then fail to re-create. That
        // matters most for the files already deployed, which are upgraded rather than created.
        let failed = |error: rusqlite::Error| {
            StoreError::Backend(format!("migration {} failed: {error}", index + 1))
        };
        let transaction = connection.unchecked_transaction().map_err(failed)?;
        transaction.execute_batch(statement).map_err(failed)?;
        transaction
            .pragma_update(None, "user_version", i64::try_from(index + 1).unwrap_or(0))
            .map_err(failed)?;
        transaction.commit().map_err(failed)?;
    }
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|error| StoreError::Backend(format!("cannot create {}: {error}", dir.display())))
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> Result<(), StoreError> {
    std::fs::create_dir_all(dir)
        .map_err(|error| StoreError::Backend(format!("cannot create {}: {error}", dir.display())))
}

#[cfg(unix)]
fn restrict_file(path: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|error| {
        StoreError::Backend(format!("cannot restrict {}: {error}", path.display()))
    })
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) -> Result<(), StoreError> {
    Ok(())
}

/// Delete whatever retention no longer allows of the SUMMARY cache, inside a transaction.
///
/// Two bounds, and they collect different failures. The age limit is the only thing that ever
/// removes an ORPHAN — an entry whose message was edited or deleted upstream, which is
/// unreachable by key and which nothing will ever announce. The count limit is the ceiling: it
/// holds even against a caller that asks for a summary of a different message every second.
fn prune_summaries(
    transaction: &rusqlite::Transaction<'_>,
    retention: Retention,
) -> Result<(), StoreError> {
    // Counted from `made_at_ms`, which a write-scope hit moves forward (`touch_summary`): from the
    // last use, not from when the entry was made. `#208 persistent-cache`.
    if retention.summary_retain_days > 0 {
        let cutoff = now_ms() - i64::from(retention.summary_retain_days) * 86_400_000;
        transaction
            .execute("DELETE FROM summaries WHERE made_at_ms < ?1", [cutoff])
            .map_err(backend)?;
    }
    // The count bound, on each kind separately: ordinary summaries, and the entries kept across
    // policies (`super::KEPT_VERSION`, thread names). A flood of one never evicts the other.
    for statement in [
        "DELETE FROM summaries WHERE version <> ?2 AND rowid NOT IN (
             SELECT rowid FROM summaries WHERE version <> ?2
             ORDER BY made_at_ms DESC, rowid DESC LIMIT ?1
         )",
        "DELETE FROM summaries WHERE version = ?2 AND rowid NOT IN (
             SELECT rowid FROM summaries WHERE version = ?2
             ORDER BY made_at_ms DESC, rowid DESC LIMIT ?1
         )",
    ] {
        transaction
            .execute(
                statement,
                rusqlite::params![i64::from(retention.max_summaries), super::KEPT_VERSION],
            )
            .map_err(backend)?;
    }
    Ok(())
}

/// Keep the dismissal table under its ceiling, inside the caller's transaction.
///
/// ONE bound, not two, and the missing one is deliberate: see [`Retention::max_dismissals`]. The
/// oldest marks go first, which is the right end — the reader is never shown a message old enough
/// for its mark to have been evicted, because the window this filters is the recent one.
///
/// Per class (`#549 own-read-stored`): the reader's marks and those "Mark my own messages as read"
/// wrote are each held under the bound apart, so neither ever evicts the other. The reader's go by
/// when he made them, as ever; the owner's own by the message's POSITION, oldest message first,
/// because they are written as messages are first seen, and a walk back through old history would
/// otherwise push out the marks of the newest messages he wrote.
fn prune_dismissals(
    transaction: &rusqlite::Transaction<'_>,
    retention: Retention,
    own: bool,
) -> Result<(), StoreError> {
    let order = if own {
        "numeric DESC, rowid DESC"
    } else {
        "at_ms DESC, rowid DESC"
    };
    transaction
        .execute(
            &format!(
                "DELETE FROM dismissals WHERE own = ?2 AND rowid NOT IN (
                     SELECT rowid FROM dismissals WHERE own = ?2 ORDER BY {order} LIMIT ?1
                 )"
            ),
            rusqlite::params![i64::from(retention.max_dismissals), i64::from(own)],
        )
        .map_err(backend)?;
    Ok(())
}

/// Keep the record of the owner's messages whose first read state was decided under its bound
/// ([`super::own_decided_bound`]), the oldest MESSAGES going first. `#549 own-read-stored`.
fn prune_own_decided(
    transaction: &rusqlite::Transaction<'_>,
    retention: Retention,
) -> Result<(), StoreError> {
    transaction
        .execute(
            "DELETE FROM own_decided WHERE rowid NOT IN (
                 SELECT rowid FROM own_decided ORDER BY numeric DESC, rowid DESC LIMIT ?1
             )",
            [i64::from(super::own_decided_bound(retention))],
        )
        .map_err(backend)?;
    Ok(())
}

/// Keep the "not noise" table under its ceiling, inside the caller's transaction.
///
/// The dismissal bound, applied to a separate table: see [`Retention::max_dismissals`].
fn prune_noise_exemptions(
    transaction: &rusqlite::Transaction<'_>,
    retention: Retention,
) -> Result<(), StoreError> {
    transaction
        .execute(
            "DELETE FROM noise_exemptions WHERE rowid NOT IN (
                 SELECT rowid FROM noise_exemptions ORDER BY at_ms DESC, rowid DESC LIMIT ?1
             )",
            [i64::from(retention.max_dismissals)],
        )
        .map_err(backend)?;
    Ok(())
}

/// Pair every id with its numeric snowflake, refusing the batch if any of them will not order.
///
/// All-or-nothing on purpose. A bulk dismissal that silently dropped the one id it could not read
/// would report a count that does not match what the reader saw, and the undo built from that
/// count would put back the wrong set.
fn orderable(messages: &[MessageId]) -> Result<Vec<(MessageId, i64)>, StoreError> {
    messages
        .iter()
        .map(|message| {
            let numeric = message
                .numeric()
                .and_then(|raw| i64::try_from(raw).ok())
                .ok_or_else(|| {
                    StoreError::BadId(format!(
                        "{message:?} is not a message snowflake, so this server cannot order it"
                    ))
                })?;
            Ok((message.clone(), numeric))
        })
        .collect()
}

/// Delete whatever retention no longer allows, inside the caller's transaction.
fn prune(transaction: &rusqlite::Transaction<'_>, retention: Retention) -> Result<(), StoreError> {
    if retention.retain_days > 0 {
        let cutoff = now_ms() - i64::from(retention.retain_days) * 86_400_000;
        transaction
            .execute("DELETE FROM conversations WHERE last_at_ms < ?1", [cutoff])
            .map_err(backend)?;
    }
    transaction
        .execute(
            "DELETE FROM conversations WHERE id NOT IN (
                 SELECT id FROM conversations ORDER BY last_at_ms DESC, id DESC LIMIT ?1
             )",
            [i64::from(retention.max_conversations)],
        )
        .map_err(backend)?;
    Ok(())
}

/// The revision this channel's pins are at, inside the caller's connection or transaction.
fn pin_revision(connection: &Connection, channel: &str) -> Result<i64, StoreError> {
    Ok(connection
        .query_row(
            "SELECT revision FROM pin_revisions WHERE channel_id = ?1",
            [channel],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(backend)?
        .unwrap_or(0))
}

/// Move this channel's pin revision on, inside the caller's transaction, and return it.
fn bump_pin_revision(
    transaction: &rusqlite::Transaction<'_>,
    channel: &str,
) -> Result<i64, StoreError> {
    let next = super::next_pin_revision(pin_revision(transaction, channel)?, now_ms());
    transaction
        .execute(
            "INSERT INTO pin_revisions (channel_id, revision) VALUES (?1, ?2)
             ON CONFLICT(channel_id) DO UPDATE SET revision = excluded.revision",
            rusqlite::params![channel, next],
        )
        .map_err(backend)?;
    Ok(next)
}

/// The revision this channel's thread pins are at. `#1550 thread-list-pins`.
fn thread_pin_revision(connection: &Connection, channel: &str) -> Result<i64, StoreError> {
    Ok(connection
        .query_row(
            "SELECT revision FROM thread_pin_revisions WHERE channel_id = ?1",
            [channel],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(backend)?
        .unwrap_or(0))
}

/// Move this channel's thread-pin revision on, and return it.
fn bump_thread_pin_revision(
    transaction: &rusqlite::Transaction<'_>,
    channel: &str,
) -> Result<i64, StoreError> {
    let next = super::next_pin_revision(thread_pin_revision(transaction, channel)?, now_ms());
    transaction
        .execute(
            "INSERT INTO thread_pin_revisions (channel_id, revision) VALUES (?1, ?2)
             ON CONFLICT(channel_id) DO UPDATE SET revision = excluded.revision",
            rusqlite::params![channel, next],
        )
        .map_err(backend)?;
    Ok(next)
}

/// This channel's thread hues, in assignment order, inside the caller's connection or
/// transaction. `#427 server-thread-hues`.
fn thread_hue_rows(
    connection: &Connection,
    channel: &str,
) -> Result<Vec<crate::thread_hues::AssignedHue>, StoreError> {
    let mut statement = connection
        .prepare(
            "SELECT thread_id, hue, root_at_ms, seq FROM thread_hues
             WHERE channel_id = ?1 ORDER BY seq",
        )
        .map_err(backend)?;
    let rows = statement
        .query_map([channel], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(backend)?;
    let mut held = Vec::new();
    for row in rows {
        let (thread_id, hue, root_at_ms, seq) = row.map_err(backend)?;
        held.push(crate::thread_hues::AssignedHue {
            thread_id,
            hue: u16::try_from(hue).map_err(|_| {
                StoreError::Backend(format!("stored thread hue {hue} is outside the wheel"))
            })?,
            root_at_ms,
            seq,
        });
    }
    Ok(held)
}

/// File one assignment. A plain insert: the caller decided inside the same transaction that the
/// thread has no row, and a conflict here would be that decision undone — an error to surface,
/// never a colour to overwrite. `#427 server-thread-hues`.
fn insert_thread_hue(
    connection: &Connection,
    channel: &str,
    row: &crate::thread_hues::AssignedHue,
    at_ms: i64,
) -> Result<(), StoreError> {
    connection
        .execute(
            "INSERT INTO thread_hues (channel_id, thread_id, hue, root_at_ms, seq, assigned_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                channel,
                row.thread_id,
                i64::from(row.hue),
                row.root_at_ms,
                row.seq,
                at_ms
            ],
        )
        .map_err(backend)?;
    Ok(())
}

/// This channel's read-mark epoch, 0 when it was never forgotten, inside the caller's connection
/// or transaction. `#458 replication-c9-lattice-fixes`.
fn read_mark_epoch(connection: &Connection, channel: &ChannelId) -> Result<i64, StoreError> {
    connection
        .query_row(
            "SELECT epoch FROM read_mark_epochs WHERE channel_id = ?1",
            [channel.as_str()],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(backend)
        .map(|found| found.unwrap_or(0))
}

/// This channel's read mark with its epoch, inside the caller's connection or transaction.
fn read_mark_row(
    connection: &Connection,
    channel: &ChannelId,
) -> Result<Option<ReadMark>, StoreError> {
    let epoch = read_mark_epoch(connection, channel)?;
    connection
        .query_row(
            "SELECT last_read_message_id, marked_at_ms FROM read_marks WHERE channel_id = ?1",
            [channel.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(backend)
        .map(|found| {
            found.map(|(last_read, marked_at_ms)| ReadMark {
                channel: channel.clone(),
                last_read: MessageId(last_read),
                marked_at_ms,
                epoch,
            })
        })
}

/// This channel's thread hue tombstones, oldest first, inside the caller's connection or
/// transaction. `#458 replication-c9-lattice-fixes`.
fn thread_hue_tombstone_rows(
    connection: &Connection,
    channel: &str,
) -> Result<Vec<crate::thread_hues::AssignedHue>, StoreError> {
    let mut statement = connection
        .prepare(
            "SELECT thread_id, hue, root_at_ms, seq FROM thread_hue_tombstones
             WHERE channel_id = ?1 ORDER BY seq",
        )
        .map_err(backend)?;
    let rows = statement
        .query_map([channel], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(backend)?;
    let mut held = Vec::new();
    for row in rows {
        let (thread_id, hue, root_at_ms, seq) = row.map_err(backend)?;
        held.push(crate::thread_hues::AssignedHue {
            thread_id,
            hue: u16::try_from(hue).map_err(|_| {
                StoreError::Backend(format!("stored thread hue {hue} is outside the wheel"))
            })?,
            root_at_ms,
            seq,
        });
    }
    Ok(held)
}

/// Give back their old colours to the threads in `refs` this channel has a tombstone for and no
/// live row, in the caller's transaction: filed as live rows at the next places in the order, their
/// tombstones dropped. Returns the rows filed. `#458 replication-c9-lattice-fixes`.
fn revive_thread_hue_rows(
    connection: &Connection,
    channel: &str,
    held: &[crate::thread_hues::AssignedHue],
    refs: &[crate::thread_hues::HueRef],
    at_ms: i64,
) -> Result<Vec<crate::thread_hues::AssignedHue>, StoreError> {
    let tombstones = thread_hue_tombstone_rows(connection, channel)?;
    let revived = super::revive_thread_hues(held, &tombstones, refs);
    for row in &revived {
        connection
            .execute(
                "DELETE FROM thread_hue_tombstones WHERE channel_id = ?1 AND thread_id = ?2",
                rusqlite::params![channel, row.thread_id],
            )
            .map_err(backend)?;
        insert_thread_hue(connection, channel, row, at_ms)?;
    }
    Ok(revived)
}

/// Move a channel's oldest assignments past [`super::MAX_THREAD_HUES_PER_CHANNEL`] to its
/// tombstones, and forget its oldest tombstones past
/// [`super::MAX_THREAD_HUE_TOMBSTONES_PER_CHANNEL`], in the caller's transaction: the same rows
/// [`super::bound_thread_hues`] and [`super::trim_thread_hue_tombstones`] drop from the lists
/// they return, so the tables and the answer cannot disagree. `#427 server-thread-hues`, `#458
/// replication-c9-lattice-fixes`.
fn trim_thread_hue_table(connection: &Connection, channel: &str) -> Result<(), StoreError> {
    let live = i64::try_from(super::MAX_THREAD_HUES_PER_CHANNEL).unwrap_or(i64::MAX);
    let kept = i64::try_from(super::MAX_THREAD_HUE_TOMBSTONES_PER_CHANNEL).unwrap_or(i64::MAX);
    connection
        .execute(
            "INSERT OR REPLACE INTO thread_hue_tombstones
                 (channel_id, thread_id, hue, root_at_ms, seq)
             SELECT channel_id, thread_id, hue, root_at_ms, seq FROM thread_hues
             WHERE channel_id = ?1 AND thread_id IN (
                 SELECT thread_id FROM thread_hues WHERE channel_id = ?1 ORDER BY seq DESC
                 LIMIT -1 OFFSET ?2)",
            rusqlite::params![channel, live],
        )
        .map_err(backend)?;
    connection
        .execute(
            "DELETE FROM thread_hues WHERE channel_id = ?1 AND thread_id IN (
                 SELECT thread_id FROM thread_hues WHERE channel_id = ?1 ORDER BY seq DESC
                 LIMIT -1 OFFSET ?2)",
            rusqlite::params![channel, live],
        )
        .map_err(backend)?;
    connection
        .execute(
            "DELETE FROM thread_hue_tombstones WHERE channel_id = ?1 AND thread_id IN (
                 SELECT thread_id FROM thread_hue_tombstones WHERE channel_id = ?1
                 ORDER BY seq DESC LIMIT -1 OFFSET ?2)",
            rusqlite::params![channel, kept],
        )
        .map_err(backend)?;
    Ok(())
}

/// This channel's bookmark, inside the caller's connection or transaction. `#240 reading-bookmark`.
fn bookmark_row(connection: &Connection, channel: &str) -> Result<Bookmark, StoreError> {
    let row = connection
        .query_row(
            "SELECT message_id, place, sent_at, thread_id, revision FROM bookmarks
             WHERE channel_id = ?1",
            [channel],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()
        .map_err(backend)?;
    let Some((message, place, sent_at, thread_id, revision)) = row else {
        return Ok(Bookmark::unset());
    };
    let anchor = match (message, place, sent_at) {
        (Some(message), Some(place), Some(sent_at)) => Some(BookmarkAnchor {
            message_id: MessageId(message),
            place: BookmarkPlace::parse(&place).ok_or_else(|| {
                StoreError::Backend(format!(
                    "a bookmark's place is {place:?}, which no version wrote"
                ))
            })?,
            timestamp: sent_at,
            thread_id,
        }),
        _ => None,
    };
    Ok(Bookmark { revision, anchor })
}

/// The columns of `upstream_clear`, in the order [`upstream_clear_row`] reads them.
const UPSTREAM_CLEAR_COLUMNS: &str = "channel_id, mode, set_at_ms, enabled_at_ms, \
     pushed_message_id, pushed_message_ms, pushed_result, pushed_target, pushed_previous, \
     pushed_at_ms, previous_cursor, last_message_id, last_message_ms, last_result, last_target, \
     last_previous, last_error, last_at_ms, failures";

/// One attempt out of five columns, or `None` when the row has none.
fn upstream_clear_attempt(
    row: &rusqlite::Row<'_>,
    first: usize,
    error: Option<String>,
) -> rusqlite::Result<Option<UpstreamClearAttempt>> {
    let message: Option<String> = row.get(first)?;
    let message_ms: Option<i64> = row.get(first + 1)?;
    let result: Option<String> = row.get(first + 2)?;
    let (Some(message), Some(message_ms), Some(result)) = (message, message_ms, result) else {
        return Ok(None);
    };
    let Some(result) = UpstreamClearResult::parse(&result) else {
        return Ok(None);
    };
    Ok(Some(UpstreamClearAttempt {
        at_ms: 0,
        message: MessageId(message),
        message_ms,
        result,
        target: row.get(first + 3)?,
        previous: row.get(first + 4)?,
        error,
    }))
}

/// One `upstream_clear` row, read in [`UPSTREAM_CLEAR_COLUMNS`] order.
fn upstream_clear_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UpstreamClearSetting> {
    let mode: String = row.get(1)?;
    let pushed = upstream_clear_attempt(row, 4, None)?.map(|attempt| UpstreamClearAttempt {
        at_ms: row.get::<_, Option<i64>>(9).ok().flatten().unwrap_or(0),
        ..attempt
    });
    let last_error: Option<String> = row.get(16)?;
    let last = upstream_clear_attempt(row, 11, last_error)?.map(|attempt| UpstreamClearAttempt {
        at_ms: row.get::<_, Option<i64>>(17).ok().flatten().unwrap_or(0),
        ..attempt
    });
    Ok(UpstreamClearSetting {
        channel: ChannelId(row.get(0)?),
        // The CHECK constraint admits nothing else; an unknown spelling reads as off, the safe
        // answer, rather than failing every read of every channel's setting.
        mode: UpstreamClearMode::parse(&mode).unwrap_or_default(),
        set_at_ms: row.get(2)?,
        enabled_at_ms: row.get(3)?,
        pushed,
        previous_cursor: row.get(10)?,
        last,
        failures: u32::try_from(row.get::<_, i64>(18)?).unwrap_or(u32::MAX),
    })
}

/// One channel's setting inside the caller's connection or transaction, or `None` without a row.
fn upstream_clear_setting(
    connection: &Connection,
    channel: &str,
) -> Result<Option<UpstreamClearSetting>, StoreError> {
    connection
        .query_row(
            &format!("SELECT {UPSTREAM_CLEAR_COLUMNS} FROM upstream_clear WHERE channel_id = ?1"),
            [channel],
            upstream_clear_row,
        )
        .optional()
        .map_err(backend)
}

/// Write one channel's whole setting, inside the caller's transaction.
fn write_upstream_clear(
    transaction: &rusqlite::Transaction<'_>,
    setting: &UpstreamClearSetting,
) -> Result<(), StoreError> {
    let pushed = setting.pushed.as_ref();
    let last = setting.last.as_ref();
    transaction
        .execute(
            &format!(
                "INSERT OR REPLACE INTO upstream_clear ({UPSTREAM_CLEAR_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, ?19)"
            ),
            rusqlite::params![
                setting.channel.as_str(),
                setting.mode.as_str(),
                setting.set_at_ms,
                setting.enabled_at_ms,
                pushed.map(|attempt| attempt.message.as_str()),
                pushed.map(|attempt| attempt.message_ms),
                pushed.map(|attempt| attempt.result.as_str()),
                pushed.and_then(|attempt| attempt.target.as_deref()),
                pushed.and_then(|attempt| attempt.previous.as_deref()),
                pushed.map(|attempt| attempt.at_ms),
                setting.previous_cursor.as_deref(),
                last.map(|attempt| attempt.message.as_str()),
                last.map(|attempt| attempt.message_ms),
                last.map(|attempt| attempt.result.as_str()),
                last.and_then(|attempt| attempt.target.as_deref()),
                last.and_then(|attempt| attempt.previous.as_deref()),
                last.and_then(|attempt| attempt.error.as_deref()),
                last.map(|attempt| attempt.at_ms),
                i64::from(setting.failures),
            ],
        )
        .map_err(backend)?;
    Ok(())
}

#[async_trait]
impl StateStore for SqliteStore {
    fn describe(&self) -> String {
        format!("SQLite at {}", self.path.display())
    }

    async fn check_writable(&self) -> Result<String, StoreError> {
        let path = self.path.clone();
        self.with_connection(move |connection| {
            // `BEGIN IMMEDIATE`, not `BEGIN`. A deferred transaction takes no lock until the
            // first statement, so it would succeed against a read-only file and prove precisely
            // nothing; an immediate one takes the RESERVED lock up front and fails with
            // SQLITE_READONLY when the file, the directory, or the filesystem will not have it.
            //
            // Dropping it rolls back. That is the whole design: this is reached from a read-scope
            // route, and it must leave the database byte-for-byte as it found it.
            let transaction = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(backend)?;
            transaction.rollback().map_err(backend)?;
            Ok(format!(
                "the SQLite file at {} took a write lock and released it; nothing was written",
                path.display()
            ))
        })
        .await
    }

    async fn append_turn(
        &self,
        conversation: &ConversationId,
        turn: &Turn,
    ) -> Result<i64, StoreError> {
        if turn.text.chars().count() > MAX_TURN_CHARS {
            return Err(StoreError::TooLarge(format!(
                "one turn may be at most {MAX_TURN_CHARS} characters"
            )));
        }
        let id = conversation.as_str().to_owned();
        let turn = turn.clone();
        let retention = self.retention;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let held: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM turns WHERE conversation_id = ?1",
                    [&id],
                    |row| row.get(0),
                )
                .map_err(backend)?;
            if held >= i64::from(retention.max_turns_per_conversation) {
                return Err(StoreError::TooLarge(format!(
                    "this conversation already holds its limit of {} turns",
                    retention.max_turns_per_conversation
                )));
            }
            // `#270 voice-transcript-markers`. A record row filed in a conversation another has
            // been written to since stays inside its own conversation's span
            // (`super::filed_at`). Read in this transaction, so nothing lands between the read
            // and the row it places. An ordinary turn never needs it, and never pays for it.
            let at_ms = if turn.speaker.is_record() {
                let (own_last, newest_other): (Option<i64>, Option<i64>) = transaction
                    .query_row(
                        "SELECT (SELECT last_at_ms FROM conversations WHERE id = ?1),
                                (SELECT MAX(last_at_ms) FROM conversations WHERE id <> ?1)",
                        [&id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(backend)?;
                super::filed_at(&turn, own_last, newest_other)
            } else {
                turn.at_ms
            };
            // The preview is the first turn that offers one: a record row offers none
            // (`super::preview_for`), so a conversation that starts with a marker takes its
            // preview from the first thing said in it.
            transaction
                .execute(
                    "INSERT INTO conversations (id, started_at_ms, last_at_ms, preview)
                     VALUES (?1, ?2, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET
                        last_at_ms = ?2,
                        preview = CASE WHEN preview = '' THEN ?3 ELSE preview END",
                    rusqlite::params![&id, at_ms, super::preview_for(&turn)],
                )
                .map_err(backend)?;
            let detail = turn.detail.as_ref().map(super::TurnDetail::to_stored);
            transaction
                .execute(
                    "INSERT INTO turns (conversation_id, seq, speaker, text, at_ms, detail)
                     VALUES (
                        ?1,
                        (SELECT IFNULL(MAX(seq), 0) + 1 FROM turns WHERE conversation_id = ?1),
                        ?2, ?3, ?4, ?5
                     )",
                    rusqlite::params![&id, turn.speaker.as_str(), &turn.text, at_ms, detail],
                )
                .map_err(backend)?;
            prune(&transaction, retention)?;
            transaction.commit().map_err(backend)?;
            Ok(at_ms)
        })
        .await
    }

    async fn conversations(&self) -> Result<Vec<ConversationSummary>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT c.id, c.started_at_ms, c.last_at_ms, c.preview,
                            (SELECT COUNT(*) FROM turns t WHERE t.conversation_id = c.id)
                     FROM conversations c
                     ORDER BY c.last_at_ms DESC, c.id DESC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                })
                .map_err(backend)?;
            let mut out = Vec::new();
            for row in rows {
                let (id, started_at_ms, last_at_ms, preview, turns) = row.map_err(backend)?;
                out.push(ConversationSummary {
                    id: ConversationId::parse(&id)?,
                    started_at_ms,
                    last_at_ms,
                    preview,
                    turns: u32::try_from(turns).unwrap_or(u32::MAX),
                });
            }
            Ok(out)
        })
        .await
    }

    async fn turns(&self, conversation: &ConversationId) -> Result<Vec<Turn>, StoreError> {
        let id = conversation.as_str().to_owned();
        self.with_connection(move |connection| {
            let exists: Option<i64> = connection
                .query_row("SELECT 1 FROM conversations WHERE id = ?1", [&id], |row| {
                    row.get(0)
                })
                .optional()
                .map_err(backend)?;
            if exists.is_none() {
                return Err(StoreError::NotFound);
            }
            let mut statement = connection
                .prepare(
                    "SELECT speaker, text, at_ms, detail FROM turns
                     WHERE conversation_id = ?1 ORDER BY seq ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([&id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })
                .map_err(backend)?;
            let mut out = Vec::new();
            for row in rows {
                let (speaker, text, at_ms, detail) = row.map_err(backend)?;
                out.push(Turn {
                    speaker: Speaker::parse(&speaker)?,
                    text,
                    at_ms,
                    detail: super::TurnDetail::from_stored(detail.as_deref()),
                });
            }
            Ok(out)
        })
        .await
    }

    async fn transcript(
        &self,
        limit: u16,
        before: Option<&TranscriptCursor>,
        records: bool,
    ) -> Result<TranscriptPage, StoreError> {
        let limit = limit.clamp(1, MAX_TRANSCRIPT_PAGE);
        let before = before.cloned();
        self.with_connection(move |connection| {
            // ONE MORE THAN ASKED FOR. That extra row is how "is anything older still held" is
            // answered without a second statement: a COUNT would be a scan of the whole table on
            // every step of the walk, and a second cursored read would be a second round trip
            // that could disagree with the first if a turn landed between them.
            let wanted = i64::from(limit) + 1;
            let mut rows = Vec::new();
            {
                // Row-value comparison rather than the unrolled
                // `at_ms < ?  OR (at_ms = ? AND ...)` form. It is the same predicate, and SQLite
                // drives `turns_by_time` with it directly — the unrolled one is three disjuncts
                // that have to be proved equivalent to the index order by hand every time this is
                // read.
                //
                // Record rows are left out IN THE READ when the caller did not ask for them, not
                // afterwards: filtering a page after the LIMIT would hand back short pages, and a
                // page of nothing but markers would read as the end of the record.
                let sql = match (before.is_some(), records) {
                    (true, true) => {
                        "SELECT conversation_id, seq, speaker, text, at_ms, detail FROM turns
                         WHERE (at_ms, conversation_id, seq) < (?2, ?3, ?4)
                         ORDER BY at_ms DESC, conversation_id DESC, seq DESC
                         LIMIT ?1"
                    }
                    (true, false) => {
                        "SELECT conversation_id, seq, speaker, text, at_ms, NULL FROM turns
                         WHERE (at_ms, conversation_id, seq) < (?2, ?3, ?4)
                           AND speaker IN ('you', 'agent', 'note')
                         ORDER BY at_ms DESC, conversation_id DESC, seq DESC
                         LIMIT ?1"
                    }
                    (false, true) => {
                        "SELECT conversation_id, seq, speaker, text, at_ms, detail FROM turns
                         ORDER BY at_ms DESC, conversation_id DESC, seq DESC
                         LIMIT ?1"
                    }
                    (false, false) => {
                        "SELECT conversation_id, seq, speaker, text, at_ms, NULL FROM turns
                         WHERE speaker IN ('you', 'agent', 'note')
                         ORDER BY at_ms DESC, conversation_id DESC, seq DESC
                         LIMIT ?1"
                    }
                };
                let mut statement = connection.prepare(sql).map_err(backend)?;
                let read = |row: &rusqlite::Row<'_>| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                };
                let mapped = match &before {
                    Some(cursor) => statement.query_map(
                        rusqlite::params![
                            wanted,
                            cursor.at_ms,
                            cursor.conversation.as_str(),
                            cursor.seq
                        ],
                        read,
                    ),
                    None => statement.query_map(rusqlite::params![wanted], read),
                }
                .map_err(backend)?;
                for row in mapped {
                    let (conversation, seq, speaker, text, at_ms, detail) = row.map_err(backend)?;
                    rows.push(RecordedTurn {
                        conversation: ConversationId::parse(&conversation)?,
                        seq,
                        turn: Turn {
                            speaker: Speaker::parse(&speaker)?,
                            text,
                            at_ms,
                            detail: super::TurnDetail::from_stored(detail.as_deref()),
                        },
                    });
                }
            }
            let has_more = rows.len() > usize::from(limit);
            rows.truncate(usize::from(limit));
            let next = rows.last().map(|last| TranscriptCursor {
                at_ms: last.turn.at_ms,
                conversation: last.conversation.clone(),
                seq: last.seq,
            });
            Ok(TranscriptPage {
                turns: rows,
                has_more,
                next,
            })
        })
        .await
    }

    async fn forget_conversation(&self, conversation: &ConversationId) -> Result<(), StoreError> {
        let id = conversation.as_str().to_owned();
        self.with_connection(move |connection| {
            let removed = connection
                .execute("DELETE FROM conversations WHERE id = ?1", [&id])
                .map_err(backend)?;
            if removed == 0 {
                return Err(StoreError::NotFound);
            }
            Ok(())
        })
        .await
    }

    async fn forget_all_conversations(&self) -> Result<u64, StoreError> {
        self.with_connection(|connection| {
            let removed = connection
                .execute("DELETE FROM conversations", [])
                .map_err(backend)?;
            Ok(removed as u64)
        })
        .await
    }

    async fn append_tool_journal(
        &self,
        conversation: &ConversationId,
        entry: &ToolJournalEntry,
    ) -> Result<(), StoreError> {
        let id = conversation.as_str().to_owned();
        let entry = entry.clone().bounded();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            transaction
                .execute(
                    "INSERT OR IGNORE INTO conversations (id, started_at_ms, last_at_ms, preview)
                     VALUES (?1, ?2, ?2, '')",
                    rusqlite::params![&id, entry.at_ms],
                )
                .map_err(backend)?;
            transaction
                .execute(
                    "INSERT INTO tool_journal
                        (conversation_id, seq, tool, arguments, result, is_error, at_ms,
                         result_cut, shown)
                     VALUES (?1,
                        (SELECT IFNULL(MAX(seq), 0) + 1 FROM tool_journal
                          WHERE conversation_id = ?1),
                        ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    rusqlite::params![
                        &id,
                        &entry.tool,
                        &entry.arguments,
                        &entry.result,
                        i64::from(entry.is_error),
                        entry.at_ms,
                        i64::from(entry.result_cut),
                        serde_json::to_string(&entry.shown).unwrap_or_else(|_| "[]".to_owned())
                    ],
                )
                .map_err(backend)?;
            // Shed oldest past either ceiling, in the same transaction. Bytes as
            // `ToolJournalEntry::bytes` charges them, shown's JSON punctuation aside.
            loop {
                let (count, bytes): (i64, i64) = transaction
                    .query_row(
                        "SELECT COUNT(*), IFNULL(SUM(LENGTH(CAST(tool AS BLOB))
                            + LENGTH(CAST(arguments AS BLOB)) + LENGTH(CAST(result AS BLOB))
                            + LENGTH(CAST(shown AS BLOB))), 0)
                         FROM tool_journal WHERE conversation_id = ?1",
                        [&id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(backend)?;
                if usize::try_from(count).unwrap_or(usize::MAX) <= super::MAX_TOOL_JOURNAL_ENTRIES
                    && usize::try_from(bytes).unwrap_or(usize::MAX) <= super::MAX_TOOL_JOURNAL_BYTES
                {
                    break;
                }
                transaction
                    .execute(
                        "DELETE FROM tool_journal WHERE conversation_id = ?1 AND seq =
                            (SELECT MIN(seq) FROM tool_journal WHERE conversation_id = ?1)",
                        [&id],
                    )
                    .map_err(backend)?;
            }
            transaction.commit().map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn tool_journal(
        &self,
        conversation: &ConversationId,
    ) -> Result<Vec<ToolJournalEntry>, StoreError> {
        let id = conversation.as_str().to_owned();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT tool, arguments, result, is_error, at_ms, result_cut, shown
                     FROM tool_journal WHERE conversation_id = ?1 ORDER BY seq",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([&id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                })
                .map_err(backend)?;
            let mut out = Vec::new();
            for row in rows {
                let (tool, arguments, result, is_error, at_ms, result_cut, shown) =
                    row.map_err(backend)?;
                out.push(ToolJournalEntry {
                    tool,
                    arguments,
                    result,
                    is_error: is_error != 0,
                    at_ms,
                    result_cut: result_cut != 0,
                    shown: serde_json::from_str(&shown).unwrap_or_default(),
                });
            }
            Ok(out)
        })
        .await
    }

    async fn read_mark(&self, channel: &ChannelId) -> Result<Option<ReadMark>, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| read_mark_row(connection, &channel))
            .await
    }

    async fn read_marks(&self) -> Result<Vec<ReadMark>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT m.channel_id, m.last_read_message_id, m.marked_at_ms,
                            COALESCE(e.epoch, 0)
                     FROM read_marks m LEFT JOIN read_mark_epochs e USING (channel_id)
                     ORDER BY m.channel_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok(ReadMark {
                        channel: ChannelId(row.get::<_, String>(0)?),
                        last_read: MessageId(row.get::<_, String>(1)?),
                        marked_at_ms: row.get::<_, i64>(2)?,
                        epoch: row.get::<_, i64>(3)?,
                    })
                })
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn mark_read_at(
        &self,
        channel: &ChannelId,
        upto: &MessageId,
        if_epoch: Option<i64>,
    ) -> Result<super::ReadMarkChange, StoreError> {
        let numeric = upto.numeric().ok_or_else(|| {
            StoreError::BadId(format!(
                "{upto:?} is not a message snowflake, so this server cannot order it"
            ))
        })?;
        let numeric = i64::try_from(numeric)
            .map_err(|_| StoreError::BadId("that snowflake is out of range".to_owned()))?;
        let channel = channel.clone();
        let upto = upto.clone();
        self.with_connection(move |connection| {
            // The epoch check and the write under one transaction, so a forget cannot land between
            // them.
            let transaction = connection.transaction().map_err(backend)?;
            let epoch = read_mark_epoch(&transaction, &channel)?;
            if !super::read_mark_epoch_admits(epoch, if_epoch) {
                let mark = read_mark_row(&transaction, &channel)?;
                transaction.commit().map_err(backend)?;
                return Ok(super::ReadMarkChange {
                    applied: false,
                    mark,
                    epoch,
                });
            }
            let at = now_ms();
            // Monotonic: `WHERE excluded.last_read_numeric > last_read_numeric` keeps a stale
            // client from dragging the mark backwards and re-unreading messages the owner has
            // already been shown.
            transaction
                .execute(
                    "INSERT INTO read_marks
                        (channel_id, last_read_message_id, last_read_numeric, marked_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(channel_id) DO UPDATE SET
                        last_read_message_id = excluded.last_read_message_id,
                        last_read_numeric    = excluded.last_read_numeric,
                        marked_at_ms         = excluded.marked_at_ms
                     WHERE excluded.last_read_numeric > read_marks.last_read_numeric",
                    rusqlite::params![channel.as_str(), upto.as_str(), numeric, at],
                )
                .map_err(backend)?;
            let mark = read_mark_row(&transaction, &channel)?;
            transaction.commit().map_err(backend)?;
            Ok(super::ReadMarkChange {
                applied: true,
                mark,
                epoch,
            })
        })
        .await
    }

    async fn forget_read_mark(&self, channel: &ChannelId) -> Result<i64, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let removed = transaction
                .execute(
                    "DELETE FROM read_marks WHERE channel_id = ?1",
                    [channel.as_str()],
                )
                .map_err(backend)?;
            if removed == 0 {
                return Err(StoreError::NotFound);
            }
            let epoch =
                super::next_pin_revision(read_mark_epoch(&transaction, &channel)?, now_ms());
            transaction
                .execute(
                    "INSERT INTO read_mark_epochs (channel_id, epoch) VALUES (?1, ?2)
                     ON CONFLICT(channel_id) DO UPDATE SET epoch = excluded.epoch",
                    rusqlite::params![channel.as_str(), epoch],
                )
                .map_err(backend)?;
            transaction.commit().map_err(backend)?;
            Ok(epoch)
        })
        .await
    }

    async fn keep_post_key(&self, key: &str, record: &str, at_ms: i64) -> Result<(), StoreError> {
        let key = key.to_owned();
        let record = record.to_owned();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            transaction
                .execute(
                    "INSERT INTO post_keys (key, record, at_ms) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET record = excluded.record,
                        at_ms = excluded.at_ms",
                    rusqlite::params![key, record, at_ms],
                )
                .map_err(backend)?;
            transaction
                .execute(
                    "DELETE FROM post_keys WHERE at_ms < ?1",
                    [at_ms - super::POST_KEY_KEEP_MS],
                )
                .map_err(backend)?;
            transaction
                .execute(
                    "DELETE FROM post_keys WHERE key IN (
                         SELECT key FROM post_keys ORDER BY at_ms DESC LIMIT -1 OFFSET ?1)",
                    [i64::try_from(super::MAX_POST_KEYS).unwrap_or(i64::MAX)],
                )
                .map_err(backend)?;
            transaction.commit().map_err(backend)
        })
        .await
    }

    async fn kept_post_keys(&self, since_ms: i64) -> Result<Vec<(String, i64)>, StoreError> {
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare("SELECT record, at_ms FROM post_keys WHERE at_ms >= ?1 ORDER BY at_ms ASC")
                .map_err(backend)?;
            let rows = statement
                .query_map([since_ms], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn keep_reply_pointer(
        &self,
        channel: &ChannelId,
        message: &MessageId,
        parent: &MessageId,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        let channel = channel.as_str().to_owned();
        let message = message.0.clone();
        let parent = parent.0.clone();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            transaction
                .execute(
                    "INSERT INTO reply_pointers (message_id, channel_id, reply_to, at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(message_id) DO UPDATE SET channel_id = excluded.channel_id,
                        reply_to = excluded.reply_to, at_ms = excluded.at_ms",
                    rusqlite::params![message, channel, parent, at_ms],
                )
                .map_err(backend)?;
            transaction
                .execute(
                    "DELETE FROM reply_pointers WHERE message_id IN (
                         SELECT message_id FROM reply_pointers ORDER BY at_ms DESC
                         LIMIT -1 OFFSET ?1)",
                    [i64::try_from(super::MAX_REPLY_POINTERS).unwrap_or(i64::MAX)],
                )
                .map_err(backend)?;
            transaction.commit().map_err(backend)
        })
        .await
    }

    async fn reply_pointers(&self) -> Result<Vec<(MessageId, MessageId)>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare("SELECT message_id, reply_to FROM reply_pointers ORDER BY at_ms ASC")
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        MessageId(row.get::<_, String>(0)?),
                        MessageId(row.get::<_, String>(1)?),
                    ))
                })
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn read_mark_epochs(&self) -> Result<Vec<(ChannelId, i64)>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT channel_id, epoch FROM read_mark_epochs WHERE epoch != 0
                     ORDER BY channel_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((ChannelId(row.get::<_, String>(0)?), row.get::<_, i64>(1)?))
                })
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn channel_aliases(&self) -> Result<Vec<ChannelAlias>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT channel_id, alias, set_at_ms FROM channel_aliases
                     ORDER BY channel_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok(ChannelAlias {
                        channel: ChannelId(row.get::<_, String>(0)?),
                        alias: row.get::<_, String>(1)?,
                        set_at_ms: row.get::<_, i64>(2)?,
                    })
                })
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn added_channels(&self) -> Result<Vec<crate::store::AddedChannel>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT channel_id, label, writable, registration_provider, added_at_ms
                     FROM added_channels ORDER BY added_at_ms ASC, channel_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok(crate::store::AddedChannel {
                        channel: ChannelId(row.get::<_, String>(0)?),
                        label: row.get::<_, String>(1)?,
                        writable: row.get::<_, i64>(2)? != 0,
                        registration_provider: row.get::<_, Option<String>>(3)?,
                        added_at_ms: row.get::<_, i64>(4)?,
                    })
                })
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn add_channel(
        &self,
        channel: &ChannelId,
        label: &str,
        writable: bool,
        registration_provider: Option<&str>,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        let channel = channel.0.clone();
        let label = label.to_owned();
        let registration_provider = registration_provider.map(str::to_owned);
        self.with_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO added_channels
                        (channel_id, label, writable, registration_provider, added_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(channel_id) DO UPDATE SET
                        label = ?2, writable = ?3, registration_provider = ?4",
                    rusqlite::params![
                        channel,
                        label,
                        i64::from(writable),
                        registration_provider,
                        at_ms
                    ],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn remove_added_channel(&self, channel: &ChannelId) -> Result<(), StoreError> {
        let channel = channel.0.clone();
        self.with_connection(move |connection| {
            connection
                .execute(
                    "DELETE FROM added_channels WHERE channel_id = ?1",
                    rusqlite::params![channel],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn hidden_channels(&self) -> Result<Vec<ChannelId>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare("SELECT channel_id FROM hidden_channels ORDER BY channel_id ASC")
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| Ok(ChannelId(row.get::<_, String>(0)?)))
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn hide_channel(&self, channel: &ChannelId, at_ms: i64) -> Result<(), StoreError> {
        let channel = channel.0.clone();
        self.with_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO hidden_channels (channel_id, hidden_at_ms) VALUES (?1, ?2)
                     ON CONFLICT(channel_id) DO NOTHING",
                    rusqlite::params![channel, at_ms],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn unhide_channel(&self, channel: &ChannelId) -> Result<(), StoreError> {
        let channel = channel.0.clone();
        self.with_connection(move |connection| {
            connection
                .execute(
                    "DELETE FROM hidden_channels WHERE channel_id = ?1",
                    rusqlite::params![channel],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn set_channel_alias(
        &self,
        channel: &ChannelId,
        alias: &str,
    ) -> Result<ChannelAlias, StoreError> {
        let alias = super::validate_alias(alias)?;
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let at = now_ms();
            connection
                .execute(
                    "INSERT INTO channel_aliases (channel_id, alias, set_at_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(channel_id) DO UPDATE SET
                        alias     = excluded.alias,
                        set_at_ms = excluded.set_at_ms",
                    rusqlite::params![channel.as_str(), &alias, at],
                )
                .map_err(backend)?;
            Ok(ChannelAlias {
                channel,
                alias,
                set_at_ms: at,
            })
        })
        .await
    }

    async fn clear_channel_alias(&self, channel: &ChannelId) -> Result<(), StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let removed = connection
                .execute(
                    "DELETE FROM channel_aliases WHERE channel_id = ?1",
                    [channel.as_str()],
                )
                .map_err(backend)?;
            if removed == 0 {
                return Err(StoreError::NotFound);
            }
            Ok(())
        })
        .await
    }

    async fn dismissal_marks(&self, channel: &ChannelId) -> Result<Vec<Dismissal>, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT message_id, at_ms FROM dismissals WHERE channel_id = ?1
                     ORDER BY numeric DESC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([channel.as_str()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(backend)?;
            let mut out = Vec::new();
            for row in rows {
                let (message, at_ms) = row.map_err(backend)?;
                out.push(Dismissal {
                    message: MessageId(message),
                    at_ms,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn dismiss(
        &self,
        channel: &ChannelId,
        messages: &[MessageId],
    ) -> Result<u64, StoreError> {
        let channel = channel.clone();
        let ordered = orderable(messages)?;
        let retention = self.retention;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let at = now_ms();
            let mut added = 0_u64;
            for (message, numeric) in &ordered {
                // DO NOTHING, not DO UPDATE. Dismissing something twice must not move it, or the
                // count below stops meaning "how many the reader actually cleared" and the
                // retention queue would reorder itself under a repeated tap.
                added += transaction
                    .execute(
                        "INSERT INTO dismissals (channel_id, message_id, numeric, at_ms)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(channel_id, message_id) DO NOTHING",
                        rusqlite::params![channel.as_str(), message.as_str(), numeric, at],
                    )
                    .map_err(backend)? as u64;
            }
            prune_dismissals(&transaction, retention, false)?;
            transaction.commit().map_err(backend)?;
            Ok(added)
        })
        .await
    }

    async fn restore(
        &self,
        channel: &ChannelId,
        messages: &[MessageId],
    ) -> Result<u64, StoreError> {
        let channel = channel.clone();
        let messages: Vec<MessageId> = messages.to_vec();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let mut removed = 0_u64;
            for message in &messages {
                removed += transaction
                    .execute(
                        "DELETE FROM dismissals WHERE channel_id = ?1 AND message_id = ?2",
                        rusqlite::params![channel.as_str(), message.as_str()],
                    )
                    .map_err(backend)? as u64;
            }
            transaction.commit().map_err(backend)?;
            Ok(removed)
        })
        .await
    }

    async fn own_decided(
        &self,
        channel: &ChannelId,
        messages: &[MessageId],
    ) -> Result<Vec<MessageId>, StoreError> {
        let channel = channel.clone();
        let messages: Vec<MessageId> = messages.to_vec();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare("SELECT 1 FROM own_decided WHERE channel_id = ?1 AND message_id = ?2")
                .map_err(backend)?;
            let mut decided = Vec::new();
            for message in messages {
                let held = statement
                    .exists(rusqlite::params![channel.as_str(), message.as_str()])
                    .map_err(backend)?;
                if held {
                    decided.push(message);
                }
            }
            Ok(decided)
        })
        .await
    }

    async fn decide_own(
        &self,
        channel: &ChannelId,
        messages: &[MessageId],
        read: bool,
    ) -> Result<Vec<MessageId>, StoreError> {
        let channel = channel.clone();
        let ordered = orderable(messages)?;
        let retention = self.retention;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let at = now_ms();
            let mut decided = Vec::new();
            for (message, numeric) in &ordered {
                let fresh = transaction
                    .execute(
                        "INSERT INTO own_decided (channel_id, message_id, numeric, at_ms)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(channel_id, message_id) DO NOTHING",
                        rusqlite::params![channel.as_str(), message.as_str(), numeric, at],
                    )
                    .map_err(backend)?
                    > 0;
                if !fresh {
                    continue;
                }
                if read {
                    // DO NOTHING: a mark already there, the reader's own, keeps its class.
                    transaction
                        .execute(
                            "INSERT INTO dismissals (channel_id, message_id, numeric, at_ms, own)
                             VALUES (?1, ?2, ?3, ?4, 1)
                             ON CONFLICT(channel_id, message_id) DO NOTHING",
                            rusqlite::params![channel.as_str(), message.as_str(), numeric, at],
                        )
                        .map_err(backend)?;
                }
                decided.push(message.clone());
            }
            if !decided.is_empty() {
                prune_dismissals(&transaction, retention, true)?;
                prune_own_decided(&transaction, retention)?;
            }
            transaction.commit().map_err(backend)?;
            Ok(decided)
        })
        .await
    }

    async fn own_not_done(&self) -> Result<Vec<(ChannelId, Vec<MessageId>)>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT o.channel_id, o.message_id FROM own_decided o
                     WHERE NOT EXISTS (
                         SELECT 1 FROM dismissals d
                         WHERE d.channel_id = o.channel_id AND d.message_id = o.message_id
                     )
                     ORDER BY o.channel_id, o.message_id",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(backend)?;
            let mut out: Vec<(ChannelId, Vec<(u64, MessageId)>)> = Vec::new();
            for row in rows {
                let (channel, message) = row.map_err(backend)?;
                let id = MessageId(message);
                let at = id.numeric().unwrap_or(0);
                match out.last_mut() {
                    Some((held, list)) if held.as_str() == channel => list.push((at, id)),
                    _ => out.push((ChannelId(channel), vec![(at, id)])),
                }
            }
            Ok(out
                .into_iter()
                .map(|(channel, mut list)| {
                    list.sort_by_key(|(at, _)| *at);
                    (channel, list.into_iter().map(|(_, id)| id).collect())
                })
                .collect())
        })
        .await
    }

    async fn dismiss_own(
        &self,
        channel: &ChannelId,
        messages: &[MessageId],
    ) -> Result<Vec<MessageId>, StoreError> {
        let channel = channel.clone();
        let ordered = orderable(messages)?;
        let retention = self.retention;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let at = now_ms();
            let mut marked = Vec::new();
            for (message, numeric) in &ordered {
                transaction
                    .execute(
                        "INSERT INTO own_decided (channel_id, message_id, numeric, at_ms)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(channel_id, message_id) DO NOTHING",
                        rusqlite::params![channel.as_str(), message.as_str(), numeric, at],
                    )
                    .map_err(backend)?;
                let added = transaction
                    .execute(
                        "INSERT INTO dismissals (channel_id, message_id, numeric, at_ms, own)
                         VALUES (?1, ?2, ?3, ?4, 1)
                         ON CONFLICT(channel_id, message_id) DO NOTHING",
                        rusqlite::params![channel.as_str(), message.as_str(), numeric, at],
                    )
                    .map_err(backend)?;
                if added > 0 {
                    marked.push(message.clone());
                }
            }
            if !marked.is_empty() {
                prune_dismissals(&transaction, retention, true)?;
                prune_own_decided(&transaction, retention)?;
            }
            transaction.commit().map_err(backend)?;
            Ok(marked)
        })
        .await
    }

    async fn noise_rules(&self) -> Result<Option<Vec<String>>, StoreError> {
        self.with_connection(|connection| {
            let stored = connection
                .query_row("SELECT rules FROM noise_rules WHERE id = 1", [], |row| {
                    row.get::<_, String>(0)
                })
                .optional()
                .map_err(backend)?;
            stored
                .map(|text| {
                    // A row this server cannot read is a refusal, not "no rules": treating it as
                    // empty would silently turn the feature off, and treating it as the defaults
                    // would silently undo whatever the owner had saved.
                    serde_json::from_str::<Vec<String>>(&text).map_err(|error| {
                        StoreError::Backend(format!(
                            "the stored noise rules are unreadable: {error}"
                        ))
                    })
                })
                .transpose()
        })
        .await
    }

    async fn set_noise_rules(&self, rules: &[String]) -> Result<Vec<String>, StoreError> {
        let rules = crate::noise::validate_rules(rules)?;
        let encoded = serde_json::to_string(&rules).map_err(|error| {
            StoreError::Backend(format!("cannot encode the noise rules: {error}"))
        })?;
        self.with_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO noise_rules (id, rules, set_at_ms) VALUES (1, ?1, ?2)
                     ON CONFLICT(id) DO UPDATE SET
                        rules     = excluded.rules,
                        set_at_ms = excluded.set_at_ms",
                    rusqlite::params![encoded, now_ms()],
                )
                .map_err(backend)?;
            Ok(rules)
        })
        .await
    }

    async fn ask_before_send(&self) -> Result<Option<bool>, StoreError> {
        self.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT ask_before_send FROM voice_settings WHERE id = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(backend)
                .map(|stored| stored.map(|value| value != 0))
        })
        .await
    }

    async fn set_ask_before_send(&self, ask: bool) -> Result<bool, StoreError> {
        self.with_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO voice_settings (id, ask_before_send, set_at_ms) VALUES (1, ?1, ?2)
                     ON CONFLICT(id) DO UPDATE SET
                        ask_before_send = excluded.ask_before_send,
                        set_at_ms       = excluded.set_at_ms",
                    rusqlite::params![i64::from(ask), now_ms()],
                )
                .map_err(backend)?;
            Ok(ask)
        })
        .await
    }

    async fn owner_prompt(&self) -> Result<Option<OwnerPrompt>, StoreError> {
        self.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT instructions, system_prompt, edited_from FROM voice_prompt WHERE id = 1",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(backend)?
                .map(|(instructions, text, from)| {
                    let system_prompt = match (text, from) {
                        (Some(text), Some(from)) => Some(EditedPrompt {
                            text,
                            from_version: u32::try_from(from).map_err(|_| {
                                StoreError::Backend(format!(
                                    "the edited prompt's version {from} is not a version"
                                ))
                            })?,
                        }),
                        _ => None,
                    };
                    Ok(OwnerPrompt {
                        instructions,
                        system_prompt,
                    })
                })
                .transpose()
        })
        .await
    }

    async fn set_owner_prompt(&self, prompt: &OwnerPrompt) -> Result<OwnerPrompt, StoreError> {
        let prompt = prompt.clone();
        self.with_connection(move |connection| {
            let (text, from) = match &prompt.system_prompt {
                Some(edited) => (Some(edited.text.clone()), Some(i64::from(edited.from_version))),
                None => (None, None),
            };
            connection
                .execute(
                    "INSERT INTO voice_prompt (id, instructions, system_prompt, edited_from, set_at_ms)
                     VALUES (1, ?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET
                        instructions  = excluded.instructions,
                        system_prompt = excluded.system_prompt,
                        edited_from   = excluded.edited_from,
                        set_at_ms     = excluded.set_at_ms",
                    rusqlite::params![prompt.instructions, text, from, now_ms()],
                )
                .map_err(backend)?;
            Ok(prompt)
        })
        .await
    }

    async fn discuss_record(
        &self,
        channel: &ChannelId,
        thread: &str,
    ) -> Result<Option<crate::contract::DiscussRecord>, StoreError> {
        let (channel, thread) = (channel.clone(), thread.to_owned());
        self.with_connection(move |connection| {
            let held: Option<String> = connection
                .query_row(
                    "SELECT record FROM discuss_records WHERE channel_id = ?1 AND thread_id = ?2",
                    rusqlite::params![channel.as_str(), thread],
                    |row| row.get(0),
                )
                .optional()
                .map_err(backend)?;
            held.map(|text| {
                serde_json::from_str(&text).map_err(|error| {
                    StoreError::Backend(format!("a Discuss record does not read back: {error}"))
                })
            })
            .transpose()
        })
        .await
    }

    async fn put_discuss_record(
        &self,
        channel: &ChannelId,
        thread: &str,
        record: &crate::contract::DiscussRecord,
    ) -> Result<(), StoreError> {
        let (channel, thread, record) = (channel.clone(), thread.to_owned(), record.clone());
        self.with_connection(move |connection| {
            let text = serde_json::to_string(&record).map_err(|error| {
                StoreError::Backend(format!("a Discuss record does not write: {error}"))
            })?;
            connection
                .execute(
                    "INSERT INTO discuss_records (channel_id, thread_id, record, updated_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(channel_id, thread_id) DO UPDATE SET
                        record     = excluded.record,
                        updated_ms = excluded.updated_ms",
                    rusqlite::params![channel.as_str(), thread, text, now_ms()],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn composer_drafts(
        &self,
        channel: &ChannelId,
    ) -> Result<Vec<crate::contract::ComposerDraft>, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let cutoff = now_ms().saturating_sub(DRAFT_RETENTION_MS);
            connection
                .execute(
                    "DELETE FROM composer_drafts WHERE updated_ms < ?1",
                    rusqlite::params![cutoff],
                )
                .map_err(backend)?;
            let mut statement = connection
                .prepare(
                    "SELECT thread_id, scope, text, mentions, device_id, device_label, updated_ms, version \
                     FROM composer_drafts WHERE channel_id = ?1 ORDER BY updated_ms ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map(rusqlite::params![channel.as_str()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i64>(7)?,
                    ))
                })
                .map_err(backend)?;
            let mut found = Vec::new();
            for row in rows {
                let (thread_id, scope, text, mentions, device_id, device_label, updated_ms, version) =
                    row.map_err(backend)?;
                let Some(scope) = crate::contract::DraftScope::parse(&scope) else {
                    continue;
                };
                found.push(crate::contract::ComposerDraft {
                    channel_id: channel.as_str().to_owned(),
                    thread_id,
                    scope,
                    text,
                    mentions: draft_mentions_of(&mentions)?,
                    device_id,
                    device_label,
                    updated_ms,
                    version,
                });
            }
            Ok(found)
        })
        .await
    }

    async fn put_composer_draft(
        &self,
        channel: &ChannelId,
        thread: &str,
        scope: crate::contract::DraftScope,
        text: &str,
        mentions: &[crate::contract::DraftMention],
        device_id: &str,
        device_label: &str,
    ) -> Result<
        (
            Option<crate::contract::ComposerDraft>,
            Option<crate::contract::ComposerDraft>,
        ),
        StoreError,
    > {
        let (channel, thread, text, mentions, device_id, device_label) = (
            channel.clone(),
            thread.to_owned(),
            text.to_owned(),
            mentions.to_vec(),
            device_id.to_owned(),
            device_label.to_owned(),
        );
        self.with_connection(move |connection| {
            let previous = read_composer_draft(connection, &channel, &thread, scope)?;
            if text.trim().is_empty() {
                connection
                    .execute(
                        "DELETE FROM composer_drafts \
                         WHERE channel_id = ?1 AND thread_id = ?2 AND scope = ?3",
                        rusqlite::params![channel.as_str(), thread, scope.as_str()],
                    )
                    .map_err(backend)?;
                return Ok((None, previous.filter(|held| !held.text.trim().is_empty())));
            }
            let stamp = match &previous {
                Some(held) => now_ms().max(held.updated_ms + 1),
                None => now_ms(),
            };
            let version = previous.as_ref().map_or(1, |held| held.version + 1);
            let mentions_json = serde_json::to_string(&mentions).map_err(|error| {
                StoreError::Backend(format!("a synced draft's mentions do not encode: {error}"))
            })?;
            connection
                .execute(
                    "INSERT INTO composer_drafts \
                     (channel_id, thread_id, scope, text, mentions, device_id, device_label, updated_ms, version) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                     ON CONFLICT(channel_id, thread_id, scope) DO UPDATE SET \
                       text = excluded.text, mentions = excluded.mentions, \
                       device_id = excluded.device_id, \
                       device_label = excluded.device_label, \
                       updated_ms = excluded.updated_ms, version = excluded.version",
                    rusqlite::params![
                        channel.as_str(),
                        thread,
                        scope.as_str(),
                        text,
                        mentions_json,
                        device_id,
                        device_label,
                        stamp,
                        version
                    ],
                )
                .map_err(backend)?;
            let cutoff = stamp.saturating_sub(DRAFT_RETENTION_MS);
            connection
                .execute(
                    "DELETE FROM composer_drafts WHERE updated_ms < ?1",
                    rusqlite::params![cutoff],
                )
                .map_err(backend)?;
            connection
                .execute(
                    "DELETE FROM composer_drafts WHERE rowid IN \
                     (SELECT rowid FROM composer_drafts ORDER BY updated_ms DESC \
                      LIMIT -1 OFFSET ?1)",
                    rusqlite::params![MAX_COMPOSER_DRAFTS],
                )
                .map_err(backend)?;
            let stored = crate::contract::ComposerDraft {
                channel_id: channel.as_str().to_owned(),
                thread_id: thread,
                scope,
                text,
                mentions,
                device_id,
                device_label,
                updated_ms: stamp,
                version,
            };
            let replaced = previous.filter(|held| held.text != stored.text);
            Ok((Some(stored), replaced))
        })
        .await
    }

    async fn delete_composer_draft(
        &self,
        channel: &ChannelId,
        thread: &str,
        scope: crate::contract::DraftScope,
    ) -> Result<(), StoreError> {
        let (channel, thread) = (channel.clone(), thread.to_owned());
        self.with_connection(move |connection| {
            connection
                .execute(
                    "DELETE FROM composer_drafts \
                     WHERE channel_id = ?1 AND thread_id = ?2 AND scope = ?3",
                    rusqlite::params![channel.as_str(), thread, scope.as_str()],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn clear_channel_drafts(&self, channel: &ChannelId) -> Result<(), StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            connection
                .execute(
                    "DELETE FROM composer_drafts WHERE channel_id = ?1",
                    rusqlite::params![channel.as_str()],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn post_prefix(&self) -> Result<Option<String>, StoreError> {
        self.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT prefix FROM voice_post_prefix WHERE id = 1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(backend)
        })
        .await
    }

    async fn set_post_prefix(&self, prefix: Option<&str>) -> Result<Option<String>, StoreError> {
        let prefix = prefix.map(str::to_owned);
        self.with_connection(move |connection| {
            match &prefix {
                Some(text) => connection
                    .execute(
                        "INSERT INTO voice_post_prefix (id, prefix, set_at_ms) VALUES (1, ?1, ?2)
                         ON CONFLICT(id) DO UPDATE SET
                            prefix    = excluded.prefix,
                            set_at_ms = excluded.set_at_ms",
                        rusqlite::params![text, now_ms()],
                    )
                    .map_err(backend)?,
                // Back to the shipped default, which is what no row means.
                None => connection
                    .execute("DELETE FROM voice_post_prefix", [])
                    .map_err(backend)?,
            };
            Ok(prefix)
        })
        .await
    }

    async fn client_settings(
        &self,
    ) -> Result<Vec<crate::client_settings::SyncedSetting>, StoreError> {
        // Answered from the held copy (`#2066`): never the blocking pool, never the one
        // connection's queue. The copy is loaded at open, so the fall-through below is
        // only a belt over a brace that cannot come undone in this impl.
        let held = self
            .client_settings_held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(document) = held {
            return Ok(document);
        }
        let memory = Arc::clone(&self.client_settings_held);
        self.with_connection(move |connection| {
            let document = read_client_settings(connection)?;
            *memory.write().unwrap_or_else(PoisonError::into_inner) = Some(document.clone());
            Ok(document)
        })
        .await
    }

    async fn apply_client_settings(
        &self,
        set: &[(String, Option<String>)],
        seed: &[(String, String)],
    ) -> Result<
        (
            Vec<crate::client_settings::SyncedSetting>,
            Vec<crate::client_settings::SyncedSetting>,
        ),
        StoreError,
    > {
        let set = set.to_vec();
        let seed = seed.to_vec();
        let memory = Arc::clone(&self.client_settings_held);
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            // One stamp for the whole write, strictly past every stamp already handed
            // out: the write arrived as one act, and a wall clock stepped backwards
            // must not make it look older than what every page already agreed.
            let held_max: i64 = transaction
                .query_row(
                    "SELECT COALESCE(MAX(updated_ms), 0) FROM client_settings",
                    [],
                    |row| row.get(0),
                )
                .map_err(backend)?;
            let now = now_ms().max(held_max + 1);
            let before = read_client_settings(&transaction)?;
            for (key, value) in &seed {
                // First writer wins: a held row is another device's earlier seed or a
                // real choice, and neither is this device's stale local value to move.
                transaction
                    .execute(
                        "INSERT OR IGNORE INTO client_settings (key, value, updated_ms)
                         VALUES (?1, ?2, ?3)",
                        rusqlite::params![key, value, now],
                    )
                    .map_err(backend)?;
            }
            for (key, value) in &set {
                match value {
                    Some(value) => transaction
                        .execute(
                            "INSERT INTO client_settings (key, value, updated_ms)
                             VALUES (?1, ?2, ?3)
                             ON CONFLICT(key) DO UPDATE SET
                                value      = excluded.value,
                                updated_ms = excluded.updated_ms",
                            rusqlite::params![key, value, now],
                        )
                        .map_err(backend)?,
                    // Forgotten: no row is the shipped default's turn again.
                    None => transaction
                        .execute(
                            "DELETE FROM client_settings WHERE key = ?1",
                            rusqlite::params![key],
                        )
                        .map_err(backend)?,
                };
            }
            let document = read_client_settings(&transaction)?;
            transaction.commit().map_err(backend)?;
            // The held copy is replaced here, still under the connection's lock, so
            // concurrent writes replace it in the order they landed (`#2066`).
            *memory.write().unwrap_or_else(PoisonError::into_inner) = Some(document.clone());
            // What this write changed, decided against the document as it stood inside
            // the same transaction: a changed or new entry as stored, and a forgotten
            // key as no value under THIS write's stamp — past any stamp a page could
            // hold for it, so its newer-than check takes the forgetting.
            let mut changed: Vec<crate::client_settings::SyncedSetting> = document
                .iter()
                .filter(|entry| {
                    !before.iter().any(|held| {
                        held.key == entry.key
                            && held.value == entry.value
                            && held.updated_ms == entry.updated_ms
                    })
                })
                .cloned()
                .collect();
            for held in &before {
                if !document.iter().any(|entry| entry.key == held.key) {
                    changed.push(crate::client_settings::SyncedSetting {
                        key: held.key.clone(),
                        value: None,
                        updated_ms: now,
                    });
                }
            }
            Ok((document, changed))
        })
        .await
    }

    async fn noise_exemptions(&self, channel: &ChannelId) -> Result<Vec<MessageId>, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT message_id FROM noise_exemptions WHERE channel_id = ?1
                     ORDER BY message_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([channel.as_str()], |row| row.get::<_, String>(0))
                .map_err(backend)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(MessageId(row.map_err(backend)?));
            }
            Ok(out)
        })
        .await
    }

    async fn exempt_from_noise(
        &self,
        channel: &ChannelId,
        messages: &[MessageId],
    ) -> Result<u64, StoreError> {
        crate::noise::validate_exempt_ids(messages)?;
        let channel = channel.clone();
        let messages: Vec<MessageId> = messages.to_vec();
        let retention = self.retention;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let at = now_ms();
            let mut added = 0_u64;
            for message in &messages {
                added += transaction
                    .execute(
                        "INSERT INTO noise_exemptions (channel_id, message_id, at_ms)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(channel_id, message_id) DO NOTHING",
                        rusqlite::params![channel.as_str(), message.as_str(), at],
                    )
                    .map_err(backend)? as u64;
            }
            prune_noise_exemptions(&transaction, retention)?;
            transaction.commit().map_err(backend)?;
            Ok(added)
        })
        .await
    }

    async fn pins(&self, channel: &ChannelId) -> Result<Pins, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            // One statement for the rows and one for the revision, under the one connection lock,
            // so the revision handed back is the revision of exactly these rows.
            let mut statement = connection
                .prepare(
                    "SELECT message_id, author, author_id, author_is_bot, content, truncated,
                            sent_at, thread_id, thread_root, pinned_at_ms
                     FROM pins WHERE channel_id = ?1
                     ORDER BY COALESCE(sent_at_ms, pinned_at_ms) ASC, message_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([channel.as_str()], |row| {
                    Ok(Pin {
                        snapshot: PinSnapshot {
                            message_id: MessageId(row.get::<_, String>(0)?),
                            author: row.get::<_, String>(1)?,
                            author_id: UserId(row.get::<_, String>(2)?),
                            author_is_bot: row.get::<_, i64>(3)? != 0,
                            content: row.get::<_, String>(4)?,
                            truncated: row.get::<_, i64>(5)? != 0,
                            timestamp: row.get::<_, String>(6)?,
                            thread_id: row.get::<_, Option<String>>(7)?,
                            thread_root: row.get::<_, i64>(8)? != 0,
                        },
                        pinned_at_ms: row.get::<_, i64>(9)?,
                        content_html: String::new(),
                        heading: None,
                        upstream_url: None,
                        upstream_app_url: None,
                        system: None,
                    })
                })
                .map_err(backend)?;
            let pins = rows.collect::<Result<Vec<_>, _>>().map_err(backend)?;
            Ok(Pins {
                pins,
                revision: pin_revision(connection, channel.as_str())?,
            })
        })
        .await
    }

    async fn pins_revision(&self, channel: &ChannelId) -> Result<i64, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| pin_revision(connection, channel.as_str()))
            .await
    }

    async fn pin(
        &self,
        channel: &ChannelId,
        snapshot: &PinSnapshot,
    ) -> Result<PinChange, StoreError> {
        let snapshot = super::validate_pin(snapshot)?;
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let id = snapshot.message_id.as_str();
            // The snapshot is refreshed, `pinned_at_ms` is NOT: a second pin of the same message
            // keeps its place in the bound's queue, so a repeated tap cannot make an old pin the
            // newest and spare it at another's expense. The WHERE makes an identical repeat a
            // no-op SQLite reports as no change, which is what keeps the revision still for it.
            let written = transaction
                .execute(
                    "INSERT INTO pins (channel_id, message_id, author, author_id, author_is_bot,
                                       content, truncated, sent_at, sent_at_ms, thread_id,
                                       thread_root, pinned_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                     ON CONFLICT(channel_id, message_id) DO UPDATE SET
                        author = excluded.author, author_id = excluded.author_id,
                        author_is_bot = excluded.author_is_bot, content = excluded.content,
                        truncated = excluded.truncated, sent_at = excluded.sent_at,
                        sent_at_ms = excluded.sent_at_ms, thread_id = excluded.thread_id,
                        thread_root = excluded.thread_root
                     WHERE pins.author IS NOT excluded.author
                        OR pins.author_id IS NOT excluded.author_id
                        OR pins.author_is_bot IS NOT excluded.author_is_bot
                        OR pins.content IS NOT excluded.content
                        OR pins.truncated IS NOT excluded.truncated
                        OR pins.sent_at IS NOT excluded.sent_at
                        OR pins.thread_id IS NOT excluded.thread_id
                        OR pins.thread_root IS NOT excluded.thread_root",
                    rusqlite::params![
                        channel.as_str(),
                        id,
                        &snapshot.author,
                        snapshot.author_id.as_str(),
                        i64::from(snapshot.author_is_bot),
                        &snapshot.content,
                        i64::from(snapshot.truncated),
                        &snapshot.timestamp,
                        crate::clock::instant_ms(&snapshot.timestamp),
                        snapshot.thread_id.as_deref(),
                        i64::from(snapshot.thread_root),
                        now_ms()
                    ],
                )
                .map_err(backend)?;
            // The bound, in the same transaction: every OTHER pin in the channel past the newest
            // `MAX_PINS_PER_CHANNEL - 1` goes, oldest pinned first. Excluding this message by id
            // rather than trusting it to sort newest is what guarantees the pin just asked for is
            // never the one dropped, whatever the clock did.
            let keep = i64::try_from(MAX_PINS_PER_CHANNEL.saturating_sub(1)).unwrap_or(i64::MAX);
            let mut unpinned = Vec::new();
            {
                let mut statement = transaction
                    .prepare(
                        "SELECT message_id FROM pins WHERE channel_id = ?1 AND message_id <> ?2
                         ORDER BY pinned_at_ms DESC, rowid DESC LIMIT -1 OFFSET ?3",
                    )
                    .map_err(backend)?;
                let rows = statement
                    .query_map(rusqlite::params![channel.as_str(), id, keep], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(backend)?;
                for row in rows {
                    unpinned.push(MessageId(row.map_err(backend)?));
                }
            }
            // Named oldest first, which is the order the owner would have pinned them in.
            unpinned.reverse();
            for gone in &unpinned {
                transaction
                    .execute(
                        "DELETE FROM pins WHERE channel_id = ?1 AND message_id = ?2",
                        rusqlite::params![channel.as_str(), gone.as_str()],
                    )
                    .map_err(backend)?;
            }
            let changed = written > 0;
            let revision = if changed || !unpinned.is_empty() {
                bump_pin_revision(&transaction, channel.as_str())?
            } else {
                pin_revision(&transaction, channel.as_str())?
            };
            let pinned_at_ms: i64 = transaction
                .query_row(
                    "SELECT pinned_at_ms FROM pins WHERE channel_id = ?1 AND message_id = ?2",
                    rusqlite::params![channel.as_str(), id],
                    |row| row.get(0),
                )
                .map_err(backend)?;
            transaction.commit().map_err(backend)?;
            Ok(PinChange {
                changed,
                pin: Some(Pin {
                    snapshot,
                    pinned_at_ms,
                    content_html: String::new(),
                    heading: None,
                    upstream_url: None,
                    upstream_app_url: None,
                    system: None,
                }),
                unpinned,
                revision,
            })
        })
        .await
    }

    async fn unpin(
        &self,
        channel: &ChannelId,
        message: &MessageId,
    ) -> Result<PinChange, StoreError> {
        super::validate_pin_id(message)?;
        let channel = channel.clone();
        let message = message.clone();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let removed = transaction
                .execute(
                    "DELETE FROM pins WHERE channel_id = ?1 AND message_id = ?2",
                    rusqlite::params![channel.as_str(), message.as_str()],
                )
                .map_err(backend)?;
            let revision = if removed > 0 {
                bump_pin_revision(&transaction, channel.as_str())?
            } else {
                pin_revision(&transaction, channel.as_str())?
            };
            transaction.commit().map_err(backend)?;
            Ok(PinChange {
                changed: removed > 0,
                pin: None,
                unpinned: Vec::new(),
                revision,
            })
        })
        .await
    }

    async fn thread_class(
        &self,
        channel: &ChannelId,
        thread_id: &str,
    ) -> Result<Option<crate::transcripts::ThreadClass>, StoreError> {
        let channel = channel.clone();
        let thread_id = thread_id.to_owned();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT agent, team, day, source FROM thread_class \
                     WHERE channel_id = ?1 AND thread_id = ?2",
                )
                .map_err(backend)?;
            let row = statement
                .query_row(rusqlite::params![channel.as_str(), thread_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .optional()
                .map_err(backend)?;
            Ok(row.and_then(|(agent, team, day, source)| {
                crate::transcripts::ClassSource::parse(&source).map(|source| {
                    crate::transcripts::ThreadClass {
                        agent,
                        team,
                        day,
                        source,
                    }
                })
            }))
        })
        .await
    }

    async fn set_thread_class(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        class: &crate::transcripts::ThreadClass,
    ) -> Result<(), StoreError> {
        let channel = channel.clone();
        let thread_id = thread_id.to_owned();
        let class = class.clone();
        self.with_connection(move |connection| {
            // Sticky: keep an existing row unless the new class is the
            // owner's own override (design section 2.2).
            connection
                .execute(
                    "INSERT INTO thread_class \
                     (channel_id, thread_id, agent, team, day, source, decided_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                     ON CONFLICT(channel_id, thread_id) DO UPDATE SET \
                       agent = excluded.agent, team = excluded.team, \
                       day = excluded.day, source = excluded.source, \
                       decided_ms = excluded.decided_ms \
                     WHERE excluded.source = 'owner'",
                    rusqlite::params![
                        channel.as_str(),
                        thread_id,
                        class.agent,
                        class.team,
                        class.day,
                        class.source.as_str(),
                        now_ms()
                    ],
                )
                .map_err(backend)?;
            Ok(())
        })
        .await
    }

    async fn transcript_threads(&self) -> Result<Vec<super::TranscriptThreadRow>, StoreError> {
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT channel_id, thread_id, agent, team, day, source, decided_ms \
                     FROM thread_class ORDER BY day DESC, agent ASC, thread_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                    ))
                })
                .map_err(backend)?;
            let mut found = Vec::new();
            for row in rows {
                let (channel, thread_id, agent, team, day, source, decided_ms) =
                    row.map_err(backend)?;
                let Some(source) = crate::transcripts::ClassSource::parse(&source) else {
                    continue;
                };
                found.push(super::TranscriptThreadRow {
                    channel: ChannelId(channel),
                    thread_id,
                    class: crate::transcripts::ThreadClass {
                        agent,
                        team,
                        day,
                        source,
                    },
                    decided_ms,
                });
            }
            Ok(found)
        })
        .await
    }

    async fn transcript_thread_ids(&self, channel: &ChannelId) -> Result<Vec<String>, StoreError> {
        let channel = channel.as_str().to_owned();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare("SELECT thread_id FROM thread_class WHERE channel_id = ?1")
                .map_err(backend)?;
            let rows = statement
                .query_map([channel], |row| row.get::<_, String>(0))
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn channel_transcript_threads(
        &self,
        channel: &ChannelId,
    ) -> Result<Vec<super::TranscriptThreadRow>, StoreError> {
        let channel = channel.as_str().to_owned();
        self.with_connection(move |connection| read_transcript_threads(connection, Some(&channel)))
            .await
    }

    async fn record_system_thread(
        &self,
        channel: &ChannelId,
        record: &super::SystemThreadRecord,
    ) -> Result<super::SystemThreadRow, StoreError> {
        super::validate_system_thread(record)?;
        let channel = channel.clone();
        let record = record.clone();
        self.with_connection(move |connection| {
            // The merge [`super::merge_system_thread`] spells for the fake,
            // by source rank: ?8 is the incoming rank, and the standing one
            // is read from the row's own source against the bound spellings,
            // so no source name is hardcoded here to drift from its
            // constant. A stronger sighting upgrades the class, a validated
            // one corrects the facts it brings, the weakest rank only fills
            // a gap, and a weaker sighting than the row leaves every column
            // as it stands. Omitting both time columns from the update is
            // what makes surfacing terminal.
            const STANDING: &str =
                "(CASE system_thread.source WHEN ?9 THEN 3 WHEN ?10 THEN 2 ELSE 1 END)";
            connection
                .execute(
                    &format!(
                        "INSERT INTO system_thread \
                         (channel_id, thread_id, kind, source, week, root_message_id, \
                          decided_ms, surfaced_ms) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL) \
                         ON CONFLICT(channel_id, thread_id) DO UPDATE SET \
                           kind = CASE WHEN ?8 > {STANDING} \
                                       THEN excluded.kind ELSE system_thread.kind END, \
                           source = CASE WHEN ?8 > {STANDING} \
                                         THEN excluded.source ELSE system_thread.source END, \
                           week = CASE WHEN ?8 < {STANDING} THEN system_thread.week \
                                       WHEN ?8 > 1 AND excluded.week IS NOT NULL \
                                       THEN excluded.week \
                                       ELSE COALESCE(system_thread.week, excluded.week) END, \
                           root_message_id = CASE \
                               WHEN ?8 < {STANDING} THEN system_thread.root_message_id \
                               WHEN ?8 > 1 AND excluded.root_message_id IS NOT NULL \
                               THEN excluded.root_message_id \
                               ELSE COALESCE(system_thread.root_message_id, \
                                             excluded.root_message_id) END"
                    ),
                    rusqlite::params![
                        channel.as_str(),
                        record.thread_id.as_str(),
                        record.system.kind.as_str(),
                        record.system.source.as_str(),
                        record.week.as_deref(),
                        record.root_message_id.as_ref().map(MessageId::as_str),
                        now_ms(),
                        i64::from(crate::system_threads::source_rank(&record.system.source)),
                        crate::system_threads::SOURCE_OWN_RECORD,
                        crate::system_threads::SOURCE_ENVELOPE
                    ],
                )
                .map_err(backend)?;
            // One closure holds the connection's lock throughout, so the row
            // read back is the row this write left.
            read_system_thread(connection, channel.as_str(), &record.thread_id)?.ok_or_else(|| {
                StoreError::Backend("a system thread just recorded is not there".to_owned())
            })
        })
        .await
    }

    async fn system_thread(
        &self,
        channel: &ChannelId,
        thread_id: &str,
    ) -> Result<Option<super::SystemThreadRow>, StoreError> {
        let channel = channel.as_str().to_owned();
        let thread_id = thread_id.to_owned();
        self.with_connection(move |connection| read_system_thread(connection, &channel, &thread_id))
            .await
    }

    async fn system_threads(
        &self,
        channel: &ChannelId,
    ) -> Result<Vec<super::SystemThreadRow>, StoreError> {
        let channel = channel.as_str().to_owned();
        self.with_connection(move |connection| read_system_threads(connection, Some(&channel)))
            .await
    }

    async fn definition_thread(
        &self,
        channel: &ChannelId,
        week: &str,
    ) -> Result<Option<super::SystemThreadRow>, StoreError> {
        let channel = channel.as_str().to_owned();
        let week = week.to_owned();
        self.with_connection(move |connection| {
            connection
                .query_row(
                    &format!(
                        "SELECT {SYSTEM_THREAD_COLUMNS} FROM system_thread \
                         WHERE channel_id = ?1 AND kind = ?2 AND source = ?3 AND week = ?4 \
                         ORDER BY decided_ms ASC, thread_id ASC LIMIT 1"
                    ),
                    rusqlite::params![
                        channel,
                        crate::system_threads::GLOSSARY_DEFINITIONS,
                        crate::system_threads::SOURCE_OWN_RECORD,
                        week
                    ],
                    system_thread_row,
                )
                .optional()
                .map_err(backend)
        })
        .await
    }

    async fn surface_system_thread(
        &self,
        channel: &ChannelId,
        thread_id: &str,
    ) -> Result<Option<super::SystemThreadRow>, StoreError> {
        let channel = channel.as_str().to_owned();
        let thread_id = thread_id.to_owned();
        self.with_connection(move |connection| {
            // Only the first surfacing writes, so the instant that stands
            // is when the owner actually joined.
            connection
                .execute(
                    "UPDATE system_thread SET surfaced_ms = ?3 \
                     WHERE channel_id = ?1 AND thread_id = ?2 AND surfaced_ms IS NULL",
                    rusqlite::params![channel, thread_id, now_ms()],
                )
                .map_err(backend)?;
            read_system_thread(connection, &channel, &thread_id)
        })
        .await
    }

    async fn thread_pins(&self, channel: &ChannelId) -> Result<ThreadPins, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT thread_id, pinned, updated_ms FROM thread_pins WHERE channel_id = ?1 \
                     ORDER BY thread_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([channel.as_str()], |row| {
                    Ok(ThreadPinRecord {
                        thread_id: row.get::<_, String>(0)?,
                        pinned: row.get::<_, i64>(1)? != 0,
                        updated_ms: row.get::<_, i64>(2)?,
                    })
                })
                .map_err(backend)?;
            let records = rows.collect::<Result<Vec<_>, _>>().map_err(backend)?;
            Ok(ThreadPins {
                records,
                revision: thread_pin_revision(connection, channel.as_str())?,
            })
        })
        .await
    }

    async fn thread_pins_revision(&self, channel: &ChannelId) -> Result<i64, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| thread_pin_revision(connection, channel.as_str()))
            .await
    }

    async fn set_thread_pin(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        pinned: bool,
    ) -> Result<ThreadPinChange, StoreError> {
        if thread_id.is_empty() || thread_id.chars().any(char::is_control) {
            return Err(StoreError::BadId(
                "a thread pin's thread id is not usable".to_owned(),
            ));
        }
        let channel = channel.clone();
        let thread_id = thread_id.to_owned();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let written = transaction
                .execute(
                    "INSERT INTO thread_pins (channel_id, thread_id, pinned, updated_ms) \
                     VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT(channel_id, thread_id) DO UPDATE SET pinned = excluded.pinned, \
                        updated_ms = excluded.updated_ms \
                     WHERE thread_pins.pinned IS NOT excluded.pinned",
                    rusqlite::params![
                        channel.as_str(),
                        thread_id.as_str(),
                        i64::from(pinned),
                        now_ms()
                    ],
                )
                .map_err(backend)?;
            let revision = if written > 0 {
                bump_thread_pin_revision(&transaction, channel.as_str())?
            } else {
                thread_pin_revision(&transaction, channel.as_str())?
            };
            transaction.commit().map_err(backend)?;
            Ok(ThreadPinChange {
                changed: written > 0,
                revision,
            })
        })
        .await
    }

    async fn label_groups(&self) -> Result<super::LabelGroups, StoreError> {
        self.with_connection(move |connection| label_groups_in(connection))
            .await
    }

    async fn create_label_group(
        &self,
        display: &str,
        spellings: &[String],
    ) -> Result<super::LabelGroups, StoreError> {
        let display = display.to_owned();
        let spellings = super::validate_label_group(&display, spellings)?;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            refuse_grouped_spellings(&transaction, &spellings, None)?;
            let now = now_ms();
            transaction
                .execute(
                    "INSERT INTO label_groups (display, created_ms, updated_ms) VALUES (?1, ?2, ?2)",
                    rusqlite::params![display, now],
                )
                .map_err(backend)?;
            let id = transaction.last_insert_rowid();
            for spelling in &spellings {
                transaction
                    .execute(
                        "INSERT INTO label_group_spellings (spelling, group_id) VALUES (?1, ?2)",
                        rusqlite::params![spelling, id],
                    )
                    .map_err(backend)?;
            }
            bump_label_group_revision(&transaction)?;
            let groups = label_groups_in(&transaction)?;
            transaction.commit().map_err(backend)?;
            Ok(groups)
        })
        .await
    }

    async fn update_label_group(
        &self,
        id: i64,
        display: &str,
        spellings: &[String],
    ) -> Result<super::LabelGroups, StoreError> {
        let display = display.to_owned();
        let spellings = super::validate_label_group(&display, spellings)?;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let exists: Option<i64> = transaction
                .query_row(
                    "SELECT group_id FROM label_groups WHERE group_id = ?1",
                    rusqlite::params![id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(backend)?;
            if exists.is_none() {
                return Err(StoreError::NotFound);
            }
            refuse_grouped_spellings(&transaction, &spellings, Some(id))?;
            transaction
                .execute(
                    "UPDATE label_groups SET display = ?1, updated_ms = ?2 WHERE group_id = ?3",
                    rusqlite::params![display, now_ms(), id],
                )
                .map_err(backend)?;
            transaction
                .execute(
                    "DELETE FROM label_group_spellings WHERE group_id = ?1",
                    rusqlite::params![id],
                )
                .map_err(backend)?;
            for spelling in &spellings {
                transaction
                    .execute(
                        "INSERT INTO label_group_spellings (spelling, group_id) VALUES (?1, ?2)",
                        rusqlite::params![spelling, id],
                    )
                    .map_err(backend)?;
            }
            bump_label_group_revision(&transaction)?;
            let groups = label_groups_in(&transaction)?;
            transaction.commit().map_err(backend)?;
            Ok(groups)
        })
        .await
    }

    async fn dissolve_label_group(&self, id: i64) -> Result<super::LabelGroups, StoreError> {
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            transaction
                .execute(
                    "DELETE FROM label_group_spellings WHERE group_id = ?1",
                    rusqlite::params![id],
                )
                .map_err(backend)?;
            let removed = transaction
                .execute(
                    "DELETE FROM label_groups WHERE group_id = ?1",
                    rusqlite::params![id],
                )
                .map_err(backend)?;
            if removed == 0 {
                return Err(StoreError::NotFound);
            }
            bump_label_group_revision(&transaction)?;
            let groups = label_groups_in(&transaction)?;
            transaction.commit().map_err(backend)?;
            Ok(groups)
        })
        .await
    }

    async fn message_labels(&self) -> Result<super::MessageLabels, StoreError> {
        self.with_connection(move |connection| message_labels_in(connection))
            .await
    }

    async fn set_message_label(
        &self,
        channel: &ChannelId,
        message: &MessageId,
        name: &str,
        present: bool,
    ) -> Result<super::MessageLabelChange, StoreError> {
        super::validate_pin_id(message)?;
        let channel = channel.as_str().to_owned();
        let message = message.as_str().to_owned();
        let name = name.to_owned();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let held = message_label_names(&transaction, &channel, &message)?;
            let has = held.contains(&name);
            if has == present {
                let revision: i64 = transaction
                    .query_row(
                        "SELECT revision FROM message_label_state WHERE id = 1",
                        [],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(backend)?
                    .unwrap_or(0);
                return Ok(super::MessageLabelChange {
                    changed: false,
                    names: held,
                    revision,
                });
            }
            if present {
                if held.len() >= crate::labels::MAX_MANUAL_LABELS_PER_MESSAGE {
                    return Err(StoreError::TooLarge(format!(
                        "a message holds at most {} labels added from its menu",
                        crate::labels::MAX_MANUAL_LABELS_PER_MESSAGE
                    )));
                }
                let total: i64 = transaction
                    .query_row("SELECT COUNT(*) FROM message_labels", [], |row| row.get(0))
                    .map_err(backend)?;
                if usize::try_from(total).unwrap_or(usize::MAX)
                    >= crate::labels::MAX_MANUAL_LABEL_ROWS
                {
                    return Err(StoreError::TooLarge(format!(
                        "this server holds at most {} labels added from message menus",
                        crate::labels::MAX_MANUAL_LABEL_ROWS
                    )));
                }
                transaction
                    .execute(
                        "INSERT INTO message_labels (channel_id, message_id, name, origin, added_ms) \
                         VALUES (?1, ?2, ?3, 'manual', ?4)",
                        rusqlite::params![channel, message, name, now_ms()],
                    )
                    .map_err(backend)?;
            } else {
                transaction
                    .execute(
                        "DELETE FROM message_labels WHERE channel_id = ?1 AND message_id = ?2 \
                         AND name = ?3",
                        rusqlite::params![channel, message, name],
                    )
                    .map_err(backend)?;
            }
            let revision = bump_message_label_revision(&transaction)?;
            let names = message_label_names(&transaction, &channel, &message)?;
            transaction.commit().map_err(backend)?;
            Ok(super::MessageLabelChange {
                changed: true,
                names,
                revision,
            })
        })
        .await
    }

    async fn bookmark(&self, channel: &ChannelId) -> Result<Bookmark, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| bookmark_row(connection, channel.as_str()))
            .await
    }

    async fn set_bookmark(
        &self,
        channel: &ChannelId,
        anchor: Option<&BookmarkAnchor>,
        if_revision: Option<i64>,
    ) -> Result<BookmarkChange, StoreError> {
        if let Some(anchor) = anchor {
            super::validate_bookmark(anchor)?;
        }
        let channel = channel.clone();
        let anchor = anchor.cloned();
        self.with_connection(move |connection| {
            // The read, the decision and the write under one transaction and one connection lock,
            // so a conditional write cannot pass its check against a row another write replaces.
            let transaction = connection.transaction().map_err(backend)?;
            let held = bookmark_row(&transaction, channel.as_str())?;
            let now = now_ms();
            let change = super::decide_bookmark(&held, anchor.as_ref(), if_revision, now);
            if change.changed {
                let stored = change.bookmark.anchor.as_ref();
                transaction
                    .execute(
                        "INSERT INTO bookmarks (channel_id, message_id, place, sent_at, thread_id,
                                                set_at_ms, revision)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                         ON CONFLICT(channel_id) DO UPDATE SET
                            message_id = excluded.message_id, place = excluded.place,
                            sent_at = excluded.sent_at, thread_id = excluded.thread_id,
                            set_at_ms = excluded.set_at_ms, revision = excluded.revision",
                        rusqlite::params![
                            channel.as_str(),
                            stored.map(|held| held.message_id.as_str()),
                            stored.map(|held| held.place.as_str()),
                            stored.map(|held| held.timestamp.as_str()),
                            stored.and_then(|held| held.thread_id.as_deref()),
                            now,
                            change.bookmark.revision,
                        ],
                    )
                    .map_err(backend)?;
            }
            transaction.commit().map_err(backend)?;
            Ok(change)
        })
        .await
    }

    async fn cached_summary(&self, key: &SummaryKey) -> Result<Option<CachedSummary>, StoreError> {
        let key = key.clone();
        self.with_connection(move |connection| {
            connection
                .query_row(
                    "SELECT summary, cut_at, made_at_ms FROM summaries
                     WHERE version = ?1 AND channel_id = ?2 AND message_id = ?3
                       AND content_hash = ?4",
                    rusqlite::params![
                        &key.version,
                        key.channel.as_str(),
                        key.message.as_str(),
                        hex(key.content_hash)
                    ],
                    |row| {
                        Ok(CachedSummary {
                            text: row.get(0)?,
                            // A length past `u32` cannot have been written by this server; read it
                            // as "cut very long", which is never below any cap.
                            cut_at: row
                                .get::<_, Option<i64>>(1)?
                                .map(|at| u32::try_from(at).unwrap_or(u32::MAX)),
                            made_at_ms: row.get(2)?,
                        })
                    },
                )
                .optional()
                .map_err(backend)
        })
        .await
    }

    async fn summaries_with_prefix(
        &self,
        version: &str,
        prefix: &str,
        limit: u32,
    ) -> Result<Vec<(SummaryKey, CachedSummary)>, StoreError> {
        let version = version.to_owned();
        let prefix = prefix.to_owned();
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT channel_id, message_id, content_hash, summary, cut_at, made_at_ms
                     FROM summaries
                     WHERE version = ?1 AND substr(message_id, 1, length(?2)) = ?2
                     ORDER BY made_at_ms DESC, channel_id ASC, message_id ASC,
                              content_hash ASC
                     LIMIT ?3",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map(rusqlite::params![version, prefix, limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })
                .map_err(backend)?;
            let mut out = Vec::new();
            for row in rows {
                let (channel, message, hash, text, cut_at, made_at_ms) = row.map_err(backend)?;
                out.push((
                    SummaryKey {
                        channel: ChannelId(channel),
                        message: MessageId(message),
                        content_hash: u64::from_str_radix(&hash, 16).unwrap_or(0),
                        version: version.clone(),
                    },
                    CachedSummary {
                        text,
                        cut_at: cut_at.map(|at| u32::try_from(at).unwrap_or(u32::MAX)),
                        made_at_ms,
                    },
                ));
            }
            Ok(out)
        })
        .await
    }

    async fn cache_summary(
        &self,
        key: &SummaryKey,
        summary: &str,
        cut_at: Option<u32>,
    ) -> Result<(), StoreError> {
        let key = key.clone();
        let summary = summary.to_owned();
        let retention = self.retention;
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            transaction
                .execute(
                    "INSERT INTO summaries
                        (version, channel_id, message_id, content_hash, summary, made_at_ms,
                         cut_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(version, channel_id, message_id, content_hash) DO UPDATE SET
                        summary = excluded.summary, made_at_ms = excluded.made_at_ms,
                        cut_at = excluded.cut_at",
                    rusqlite::params![
                        &key.version,
                        key.channel.as_str(),
                        key.message.as_str(),
                        hex(key.content_hash),
                        &summary,
                        now_ms(),
                        cut_at.map(i64::from),
                    ],
                )
                .map_err(backend)?;
            // In the same transaction as the insert, for the same reason the transcript prunes
            // there: a bound applied "soon afterwards" is a bound a crash can skip.
            prune_summaries(&transaction, retention)?;
            transaction.commit().map_err(backend)
        })
        .await
    }

    async fn touch_summary(&self, key: &SummaryKey) -> Result<bool, StoreError> {
        let key = key.clone();
        self.with_connection(move |connection| {
            let now = now_ms();
            let touched = connection
                .execute(
                    "UPDATE summaries SET made_at_ms = ?5
                     WHERE version = ?1 AND channel_id = ?2 AND message_id = ?3
                       AND content_hash = ?4 AND made_at_ms < ?6",
                    rusqlite::params![
                        &key.version,
                        key.channel.as_str(),
                        key.message.as_str(),
                        hex(key.content_hash),
                        now,
                        now - super::SUMMARY_TOUCH_AFTER_MS,
                    ],
                )
                .map_err(backend)?;
            Ok(touched > 0)
        })
        .await
    }

    async fn rekey_summaries(
        &self,
        from: &str,
        to: &str,
        cap_then: u32,
    ) -> Result<u64, StoreError> {
        let from = from.to_owned();
        let to = to.to_owned();
        self.with_connection(move |connection| {
            if from == to {
                return Ok(0);
            }
            let transaction = connection.transaction().map_err(backend)?;
            // A thread sentence is a JSON record whose `summary` is the text that was cut; any
            // other row's text is the summary itself. `json_valid` first, so one malformed row is
            // read as plain text rather than failing the whole move.
            let moved = transaction
                .execute(
                    "INSERT OR IGNORE INTO summaries
                        (version, channel_id, message_id, content_hash, summary, made_at_ms,
                         cut_at)
                     SELECT ?2, channel_id, message_id, content_hash, summary, made_at_ms,
                            CASE WHEN substr(
                                     CASE WHEN substr(message_id, 1, length(?4)) = ?4
                                               AND json_valid(summary)
                                          THEN json_extract(summary, '$.summary')
                                          ELSE summary END,
                                     -1) = '…'
                                 THEN ?3 ELSE NULL END
                     FROM summaries WHERE version = ?1",
                    rusqlite::params![
                        &from,
                        &to,
                        i64::from(cap_then),
                        crate::summarize::threads::SENTENCE_PREFIX
                    ],
                )
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM summaries WHERE version = ?1", [&from])
                .map_err(backend)?;
            transaction.commit().map_err(backend)?;
            Ok(moved as u64)
        })
        .await
    }

    async fn forget_channel_summaries(&self, channel: &ChannelId) -> Result<u64, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let removed = connection
                .execute(
                    "DELETE FROM summaries WHERE channel_id = ?1 AND version <> ?2",
                    [channel.as_str(), super::KEPT_VERSION],
                )
                .map_err(backend)?;
            Ok(removed as u64)
        })
        .await
    }

    async fn forget_summaries_for(
        &self,
        version: &str,
        channel: &ChannelId,
        message: &MessageId,
        keep_hash: Option<u64>,
    ) -> Result<u64, StoreError> {
        let version = version.to_owned();
        let channel = channel.clone();
        let message = message.clone();
        // The hash in the column's own spelling, so `<>` compares like with like.
        let keep = keep_hash.map(hex);
        self.with_connection(move |connection| {
            let removed = connection
                .execute(
                    "DELETE FROM summaries
                     WHERE version = ?1 AND channel_id = ?2 AND message_id = ?3
                       AND (?4 IS NULL OR content_hash <> ?4)",
                    rusqlite::params![version, channel.as_str(), message.as_str(), keep],
                )
                .map_err(backend)?;
            Ok(removed as u64)
        })
        .await
    }

    async fn forget_summaries_except(&self, version: &str) -> Result<u64, StoreError> {
        let version = version.to_owned();
        self.with_connection(move |connection| {
            let removed = connection
                .execute(
                    "DELETE FROM summaries WHERE version <> ?1 AND version <> ?2",
                    [version.as_str(), super::KEPT_VERSION],
                )
                .map_err(backend)?;
            Ok(removed as u64)
        })
        .await
    }

    async fn upstream_clear_settings(&self) -> Result<Vec<UpstreamClearSetting>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT {UPSTREAM_CLEAR_COLUMNS} FROM upstream_clear ORDER BY channel_id ASC"
                ))
                .map_err(backend)?;
            let rows = statement
                .query_map([], upstream_clear_row)
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)
        })
        .await
    }

    async fn set_upstream_clear_mode(
        &self,
        channel: &ChannelId,
        mode: UpstreamClearMode,
        at_ms: i64,
    ) -> Result<UpstreamClearSetting, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let mut setting = upstream_clear_setting(&transaction, channel.as_str())?
                .unwrap_or_else(|| UpstreamClearSetting::unset(channel.clone()));
            setting.change_mode(mode, at_ms);
            write_upstream_clear(&transaction, &setting)?;
            transaction.commit().map_err(backend)?;
            Ok(setting)
        })
        .await
    }

    async fn record_upstream_clear(
        &self,
        channel: &ChannelId,
        attempt: &UpstreamClearAttempt,
    ) -> Result<(), StoreError> {
        let channel = channel.clone();
        let attempt = attempt.clone();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let Some(mut setting) = upstream_clear_setting(&transaction, channel.as_str())? else {
                return Ok(());
            };
            setting.record(&attempt);
            write_upstream_clear(&transaction, &setting)?;
            transaction.commit().map_err(backend)
        })
        .await
    }

    async fn history_modes(&self) -> Result<Vec<HistoryModeSetting>, StoreError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT channel_id, mode, updated_ms FROM history_modes ORDER BY channel_id ASC",
                )
                .map_err(backend)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(backend)?;
            let mut out = Vec::new();
            for row in rows {
                let (channel, mode, updated_ms) = row.map_err(backend)?;
                // The CHECK keeps any other spelling out; a row a newer server wrote with a mode
                // this one does not know follows the server's setting rather than failing the read.
                if let Some(mode) = HistoryMode::parse(&mode) {
                    out.push(HistoryModeSetting {
                        channel: ChannelId(channel),
                        mode,
                        updated_ms,
                    });
                }
            }
            Ok(out)
        })
        .await
    }

    async fn set_history_mode(
        &self,
        channel: &ChannelId,
        mode: Option<HistoryMode>,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| {
            match mode {
                Some(mode) => connection.execute(
                    "INSERT OR REPLACE INTO history_modes (channel_id, mode, updated_ms)
                     VALUES (?1, ?2, ?3)",
                    rusqlite::params![channel.as_str(), mode.as_str(), at_ms],
                ),
                None => connection.execute(
                    "DELETE FROM history_modes WHERE channel_id = ?1",
                    rusqlite::params![channel.as_str()],
                ),
            }
            .map(|_| ())
            .map_err(backend)
        })
        .await
    }

    async fn thread_hues(
        &self,
        channel: &ChannelId,
    ) -> Result<Vec<crate::thread_hues::AssignedHue>, StoreError> {
        let channel = channel.clone();
        self.with_connection(move |connection| thread_hue_rows(connection, channel.as_str()))
            .await
    }

    async fn ensure_thread_hues(
        &self,
        channel: &ChannelId,
        refs: &[crate::thread_hues::HueRef],
    ) -> Result<Vec<crate::thread_hues::AssignedHue>, StoreError> {
        for wanted in refs {
            super::validate_thread_hue_id(&wanted.thread_id)?;
        }
        let channel = channel.clone();
        let refs = refs.to_vec();
        self.with_connection(move |connection| {
            // The read, the decision and the writes under one transaction and the connection
            // lock, so two callers colouring the same new thread cannot decide apart.
            let transaction = connection.transaction().map_err(backend)?;
            let mut held = thread_hue_rows(&transaction, channel.as_str())?;
            // A root time learnt late is filled in where the row has none: no colour moves.
            for wanted in &refs {
                if wanted.root_at_ms.is_some() {
                    transaction
                        .execute(
                            "UPDATE thread_hues SET root_at_ms = ?3
                             WHERE channel_id = ?1 AND thread_id = ?2 AND root_at_ms IS NULL",
                            rusqlite::params![
                                channel.as_str(),
                                wanted.thread_id,
                                wanted.root_at_ms
                            ],
                        )
                        .map_err(backend)?;
                    if let Some(row) = held
                        .iter_mut()
                        .find(|row| row.thread_id == wanted.thread_id && row.root_at_ms.is_none())
                    {
                        row.root_at_ms = wanted.root_at_ms;
                    }
                }
            }
            let now = now_ms();
            // A thread the bound evicted gets its old colour back, never a new one.
            let revived =
                revive_thread_hue_rows(&transaction, channel.as_str(), &held, &refs, now)?;
            held.extend(revived);
            let fresh = crate::thread_hues::assign_new(&held, &refs);
            for row in &fresh {
                insert_thread_hue(&transaction, channel.as_str(), row, now)?;
            }
            held.extend(fresh);
            let kept = super::trim_thread_hues(held);
            trim_thread_hue_table(&transaction, channel.as_str())?;
            transaction.commit().map_err(backend)?;
            Ok(kept)
        })
        .await
    }

    async fn seed_thread_hues(
        &self,
        channel: &ChannelId,
        seeds: &[(crate::thread_hues::HueRef, u16)],
    ) -> Result<u64, StoreError> {
        for (wanted, hue) in seeds {
            super::validate_thread_hue_id(&wanted.thread_id)?;
            if *hue >= 360 {
                return Err(StoreError::BadId(
                    "a hue must be under 360 degrees".to_owned(),
                ));
            }
        }
        let channel = channel.clone();
        let seeds = seeds.to_vec();
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            let held = thread_hue_rows(&transaction, channel.as_str())?;
            let now = now_ms();
            let tombstones = thread_hue_tombstone_rows(&transaction, channel.as_str())?;
            let mut next_seq = held.iter().map(|row| row.seq).max().unwrap_or(0) + 1;
            let mut inserted: Vec<String> = Vec::new();
            let mut known: Vec<String> = held.iter().map(|row| row.thread_id.clone()).collect();
            for (wanted, hue) in &seeds {
                if known.contains(&wanted.thread_id) {
                    // No recolour; a root time the row lacks is still learnt, as in ensure.
                    if wanted.root_at_ms.is_some() {
                        transaction
                            .execute(
                                "UPDATE thread_hues SET root_at_ms = ?3
                                 WHERE channel_id = ?1 AND thread_id = ?2 AND root_at_ms IS NULL",
                                rusqlite::params![
                                    channel.as_str(),
                                    wanted.thread_id,
                                    wanted.root_at_ms
                                ],
                            )
                            .map_err(backend)?;
                    }
                    continue;
                }
                // A seed for a thread the bound evicted gives back its old colour, not the
                // seed's, at the seed's own place in the order: first writer wins across eviction
                // too. Not counted as taken. `#458 replication-c9-lattice-fixes`.
                let gone = tombstones
                    .iter()
                    .find(|row| row.thread_id == wanted.thread_id);
                if gone.is_some() {
                    transaction
                        .execute(
                            "DELETE FROM thread_hue_tombstones
                             WHERE channel_id = ?1 AND thread_id = ?2",
                            rusqlite::params![channel.as_str(), wanted.thread_id],
                        )
                        .map_err(backend)?;
                }
                insert_thread_hue(
                    &transaction,
                    channel.as_str(),
                    &crate::thread_hues::AssignedHue {
                        thread_id: wanted.thread_id.clone(),
                        hue: gone.map_or(*hue, |row| row.hue),
                        root_at_ms: gone.and_then(|row| row.root_at_ms).or(wanted.root_at_ms),
                        seq: next_seq,
                    },
                    now,
                )?;
                known.push(wanted.thread_id.clone());
                if gone.is_none() {
                    inserted.push(wanted.thread_id.clone());
                }
                next_seq += 1;
            }
            trim_thread_hue_table(&transaction, channel.as_str())?;
            // What the bound dropped in the same write was not taken, whatever was inserted.
            let kept = thread_hue_rows(&transaction, channel.as_str())?;
            let taken = u64::try_from(
                inserted
                    .iter()
                    .filter(|id| kept.iter().any(|row| &row.thread_id == *id))
                    .count(),
            )
            .unwrap_or(0);
            transaction.commit().map_err(backend)?;
            Ok(taken)
        })
        .await
    }

    async fn purge_everything(&self) -> Result<(), StoreError> {
        let memory = Arc::clone(&self.client_settings_held);
        self.with_connection(move |connection| {
            let transaction = connection.transaction().map_err(backend)?;
            // The threads' colours with everything else: a thread read afterwards is coloured
            // afresh, by the same policy in the order threads arrive. `#427 server-thread-hues`.
            transaction
                .execute("DELETE FROM discuss_records", [])
                .map_err(backend)?;
            // The owner's unsent words go with everything else. `#1840`.
            transaction
                .execute("DELETE FROM composer_drafts", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM thread_hues", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM thread_hue_tombstones", [])
                .map_err(backend)?;
            // Every channel back to off, which is the shipped default and what no row means.
            transaction
                .execute("DELETE FROM upstream_clear", [])
                .map_err(backend)?;
            // Every channel back to the server's history mode.
            transaction
                .execute("DELETE FROM history_modes", [])
                .map_err(backend)?;
            // Named rather than left to the cascade, so the purge's answer can name it.
            transaction
                .execute("DELETE FROM tool_journal", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM conversations", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM read_marks", [])
                .map_err(backend)?;
            // Epochs too: the next forget takes its epoch from the clock, past every one handed
            // out before, and a mark naming an old one is refused against 0.
            transaction
                .execute("DELETE FROM read_mark_epochs", [])
                .map_err(backend)?;
            // The send log's settled posts hold the owner's words: they go with the transcripts.
            // `#471 replication-c5-post-keys`.
            transaction
                .execute("DELETE FROM post_keys", [])
                .map_err(backend)?;
            // `#934 voice-page-reply-parent-arrow`: and which message each reply answered.
            transaction
                .execute("DELETE FROM reply_pointers", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM summaries", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM dismissals", [])
                .map_err(backend)?;
            // `#549 own-read-stored`: and which of his messages were decided, so each starts again.
            transaction
                .execute("DELETE FROM own_decided", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM channel_aliases", [])
                .map_err(backend)?;
            // Back to the shipped default, which is what "erase everything this store holds"
            // means for a list that has one: no row is the never-saved state.
            transaction
                .execute("DELETE FROM noise_rules", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM noise_exemptions", [])
                .map_err(backend)?;
            // The pins, snapshots and all, and their counters with them: a revision of 0 after
            // this is what tells every page holding an older list to read it again, and the next
            // pin's revision starts from the clock, past every one handed out before.
            transaction
                .execute("DELETE FROM pins", [])
                .map_err(backend)?;
            // `#2279`: the labels added from message menus go with the pins, and their
            // revision with them.
            transaction
                .execute("DELETE FROM message_labels", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM message_label_state", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM pin_revisions", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM thread_pins", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM thread_pin_revisions", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM thread_class", [])
                .map_err(backend)?;
            transaction
                .execute("DELETE FROM system_thread", [])
                .map_err(backend)?;
            // The bookmarks, revisions and all, for the pins' reason: the next one starts from the
            // clock, past every revision a page may still hold. `#240 reading-bookmark`.
            transaction
                .execute("DELETE FROM bookmarks", [])
                .map_err(backend)?;
            // Back to the configured default. That asks before the voice agent sends unless the
            // operator configured `ask_before_send = false`, in which case a purge turns direct
            // sends back on for an owner who had chosen to be asked: the purge restores what the
            // operator chose, not necessarily the safer setting. `#264 voice-send-approval`.
            transaction
                .execute("DELETE FROM voice_settings", [])
                .map_err(backend)?;
            // Back to the shipped prompt, with no instructions of his. `#272
            // voice-agent-instructions`.
            transaction
                .execute("DELETE FROM voice_prompt", [])
                .map_err(backend)?;
            // Back to the shipped tag on what the voice agent posts. `#303 voice-post-prefix`.
            transaction
                .execute("DELETE FROM voice_post_prefix", [])
                .map_err(backend)?;
            // Every synced setting back to its shipped default, which is what no row
            // means. `#457 settings-server-side`.
            transaction
                .execute("DELETE FROM client_settings", [])
                .map_err(backend)?;
            transaction.commit().map_err(backend)?;
            // The held copy goes with its rows (`#2066`): an empty document, not a stale one.
            *memory.write().unwrap_or_else(PoisonError::into_inner) = Some(Vec::new());
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    fn store(dir: &TempDir, retention: Retention) -> SqliteStore {
        SqliteStore::open(
            &dir.path().join("state").join("vibe-talk.sqlite3"),
            retention,
        )
        .expect("the store opens")
    }

    fn id(text: &str) -> ConversationId {
        ConversationId::parse(text).expect("valid id")
    }

    #[tokio::test]
    async fn a_transcript_survives_the_store_being_closed_and_reopened() {
        // This is the property that distinguishes storage from a cache, and it is the one the
        // whole issue is about: it cannot be shown by the in-memory fake.
        let dir = TempDir::new("sqlite-reopen");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            store
                .append_turn(&id("conv1"), &Turn::now(Speaker::You, "what happened?"))
                .await
                .expect("append");
            store
                .append_turn(
                    &id("conv1"),
                    &Turn::now(Speaker::Agent, "the runner stalled"),
                )
                .await
                .expect("append");
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        let turns = reopened.turns(&id("conv1")).await.expect("turns");
        assert_eq!(turns.len(), 2, "the transcript did not survive a restart");
        assert_eq!(turns[0].speaker, Speaker::You);
        assert_eq!(turns[0].text, "what happened?");
        assert_eq!(
            turns[1].text, "the runner stalled",
            "turns must come back in the order they were said"
        );
    }

    /// A turn at an instant the test chose, rather than at `now`.
    ///
    /// The whole subject of the tests below is what happens when two instants are EQUAL, and
    /// `Turn::now` cannot be asked for that.
    fn said(speaker: Speaker, text: &str, at_ms: i64) -> Turn {
        Turn {
            speaker,
            text: text.to_owned(),
            at_ms,
            detail: None,
        }
    }

    #[tokio::test]
    async fn the_walk_back_crosses_a_millisecond_collision_without_losing_a_turn() {
        // The case a cursor of `at_ms` alone gets wrong, and the reason the cursor is a triple.
        // Two conversations hold turns stamped with the SAME millisecond — which is what happens
        // while a call is open and a channel is being read aloud into a second one — and a page
        // boundary is made to land in the middle of them.
        let dir = TempDir::new("sqlite-transcript-collision");
        let store = store(&dir, Retention::default());
        // Near now, not a memorable round number: retention prunes anything older than
        // `retain_days`, so a fixed 2023 timestamp would be swept and this test would assert
        // against an empty store.
        let tied = now_ms();
        for (conversation, speaker, text, at_ms) in [
            ("conv_a", Speaker::You, "oldest", tied - 10),
            ("conv_a", Speaker::Agent, "tied a1", tied),
            ("conv_b", Speaker::You, "tied b1", tied),
            ("conv_b", Speaker::Agent, "tied b2", tied),
            ("conv_a", Speaker::You, "newest", tied + 10),
        ] {
            store
                .append_turn(&id(conversation), &said(speaker, text, at_ms))
                .await
                .expect("append");
        }

        // One turn at a time, so EVERY boundary falls inside the tie.
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = store
                .transcript(1, cursor.as_ref(), false)
                .await
                .expect("page");
            for entry in &page.turns {
                seen.push(entry.turn.text.clone());
            }
            if !page.has_more {
                break;
            }
            cursor = page.next;
            assert!(seen.len() < 10, "the walk did not terminate: {seen:?}");
        }
        assert_eq!(seen.len(), 5, "a turn fell down a page boundary: {seen:?}");
        assert_eq!(seen.first().map(String::as_str), Some("newest"));
        assert_eq!(seen.last().map(String::as_str), Some("oldest"));
        let mut sorted = seen.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 5, "a turn came back twice: {seen:?}");
        // The three tied turns are in the middle in SOME order — which one is the tie-break's
        // business — but they are all there, which is the property being asserted.
        assert_eq!(
            seen[1..4].iter().filter(|t| t.starts_with("tied")).count(),
            3,
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn one_page_of_the_record_is_the_newest_turns_wherever_they_were_said() {
        // The read a reader's first glance makes: the newest N turns, from anywhere, rather than
        // the whole of the newest conversation.
        let dir = TempDir::new("sqlite-transcript-newest");
        let store = store(&dir, Retention::default());
        // Near now, for the reason given in the test above: retention would sweep a fixed old one.
        let base = now_ms();
        // A long earlier call, and a short recent one. Asking for three turns must not return the
        // beginning of the long one.
        for index in 0..20 {
            store
                .append_turn(
                    &id("conv_long"),
                    &said(Speaker::You, &format!("old {index}"), base + index),
                )
                .await
                .expect("append");
        }
        for index in 0..2 {
            store
                .append_turn(
                    &id("conv_recent"),
                    &said(
                        Speaker::Agent,
                        &format!("new {index}"),
                        base + 1_000 + index,
                    ),
                )
                .await
                .expect("append");
        }

        let page = store.transcript(3, None, false).await.expect("page");
        assert_eq!(
            page.turns
                .iter()
                .map(|entry| entry.turn.text.as_str())
                .collect::<Vec<_>>(),
            vec!["new 1", "new 0", "old 19"],
            "the page is not the newest three turns of the whole record"
        );
        assert!(
            page.has_more,
            "nineteen turns are still older than this page"
        );
        // Each one says where it came from, which is what lets a reader be shown that the call
        // changed rather than being handed two calls as one conversation.
        assert_eq!(page.turns[0].conversation.as_str(), "conv_recent");
        assert_eq!(page.turns[2].conversation.as_str(), "conv_long");
        assert_eq!(page.turns[2].seq, 20, "seq is the position within its call");
    }

    #[tokio::test]
    async fn the_database_file_and_its_directory_are_private() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = TempDir::new("sqlite-modes");
            let store = store(&dir, Retention::default());
            let file_mode = std::fs::metadata(store.path())
                .expect("stat")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                file_mode, 0o600,
                "the transcript database is readable by others"
            );
            let dir_mode = std::fs::metadata(store.path().parent().expect("parent"))
                .expect("stat")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                dir_mode, 0o700,
                "the storage directory is traversable by others"
            );
        }
    }

    #[tokio::test]
    async fn a_listing_is_newest_first_and_carries_a_preview_without_the_transcript() {
        let dir = TempDir::new("sqlite-list");
        // retain_days = 0 so the synthetic epoch-millis timestamps below are not swept away by
        // the age limit before the ordering can be asserted.
        let store = store(
            &dir,
            Retention {
                retain_days: 0,
                ..Retention::default()
            },
        );
        store
            .append_turn(
                &id("older"),
                &Turn {
                    speaker: Speaker::You,
                    text: "the first thing said".to_owned(),
                    at_ms: 1_000,
                    detail: None,
                },
            )
            .await
            .expect("append");
        store
            .append_turn(
                &id("newer"),
                &Turn {
                    speaker: Speaker::You,
                    text: "said later".to_owned(),
                    at_ms: 2_000,
                    detail: None,
                },
            )
            .await
            .expect("append");
        let listed = store.conversations().await.expect("list");
        assert_eq!(
            listed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["newer", "older"],
            "a listing must be most-recently-active first"
        );
        assert_eq!(listed[1].preview, "the first thing said");
        assert_eq!(listed[1].turns, 1);
        assert_eq!(listed[1].started_at_ms, 1_000);
    }

    #[tokio::test]
    async fn retention_drops_the_least_recently_active_conversation() {
        let dir = TempDir::new("sqlite-retention");
        let store = store(
            &dir,
            Retention {
                max_conversations: 2,
                retain_days: 0,
                ..Retention::default()
            },
        );
        for (n, at) in [("a", 1_000), ("b", 2_000), ("c", 3_000)] {
            store
                .append_turn(
                    &id(n),
                    &Turn {
                        speaker: Speaker::You,
                        text: n.to_owned(),
                        at_ms: at,
                        detail: None,
                    },
                )
                .await
                .expect("append");
        }
        let kept: Vec<String> = store
            .conversations()
            .await
            .expect("list")
            .into_iter()
            .map(|c| c.id.as_str().to_owned())
            .collect();
        assert_eq!(kept, vec!["c".to_owned(), "b".to_owned()]);
        assert!(
            matches!(store.turns(&id("a")).await, Err(StoreError::NotFound)),
            "the pruned conversation's turns must go with it, not linger as orphans"
        );
    }

    #[tokio::test]
    async fn retention_drops_a_conversation_that_is_older_than_the_age_limit() {
        let dir = TempDir::new("sqlite-age");
        let store = store(
            &dir,
            Retention {
                retain_days: 1,
                ..Retention::default()
            },
        );
        let two_days_ago = now_ms() - 2 * 86_400_000;
        store
            .append_turn(
                &id("stale"),
                &Turn {
                    speaker: Speaker::You,
                    text: "old".to_owned(),
                    at_ms: two_days_ago,
                    detail: None,
                },
            )
            .await
            .expect("append");
        assert_eq!(
            store.conversations().await.expect("list").len(),
            0,
            "a conversation past retain_days must not survive the append that noticed it"
        );
    }

    #[tokio::test]
    async fn a_conversation_at_its_turn_ceiling_refuses_further_turns() {
        let dir = TempDir::new("sqlite-ceiling");
        let store = store(
            &dir,
            Retention {
                max_turns_per_conversation: 2,
                ..Retention::default()
            },
        );
        for _ in 0..2 {
            store
                .append_turn(&id("conv"), &Turn::now(Speaker::You, "hello"))
                .await
                .expect("append");
        }
        let error = store
            .append_turn(&id("conv"), &Turn::now(Speaker::You, "hello"))
            .await
            .expect_err("a third turn must be refused");
        assert_eq!(error.code(), "too_large", "{error}");
        assert_eq!(
            store.turns(&id("conv")).await.expect("turns").len(),
            2,
            "the refused turn must not have been written"
        );
    }

    #[tokio::test]
    async fn an_oversized_turn_is_refused_before_it_reaches_the_database() {
        let dir = TempDir::new("sqlite-oversize");
        let store = store(&dir, Retention::default());
        let error = store
            .append_turn(
                &id("conv"),
                &Turn::now(Speaker::You, "x".repeat(MAX_TURN_CHARS + 1)),
            )
            .await
            .expect_err("must refuse");
        assert_eq!(error.code(), "too_large", "{error}");
        assert!(
            matches!(store.turns(&id("conv")).await, Err(StoreError::NotFound)),
            "a refused first turn must not create the conversation"
        );
    }

    #[tokio::test]
    async fn forgetting_says_whether_there_was_anything_to_forget() {
        let dir = TempDir::new("sqlite-forget");
        let store = store(&dir, Retention::default());
        store
            .append_turn(&id("conv"), &Turn::now(Speaker::You, "hello"))
            .await
            .expect("append");
        store
            .forget_conversation(&id("conv"))
            .await
            .expect("forget");
        assert!(
            matches!(
                store.forget_conversation(&id("conv")).await,
                Err(StoreError::NotFound)
            ),
            "forgetting something twice must not report success the second time"
        );
        assert_eq!(
            store.forget_all_conversations().await.expect("forget all"),
            0
        );
    }

    #[tokio::test]
    async fn a_read_mark_moves_forward_and_never_backwards() {
        let dir = TempDir::new("sqlite-marks");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        assert!(store.read_mark(&channel).await.expect("read").is_none());

        let mark = store
            .mark_read(&channel, &MessageId("1000000000000000200".to_owned()))
            .await
            .expect("mark");
        assert_eq!(mark.last_read.as_str(), "1000000000000000200");

        let back = store
            .mark_read(&channel, &MessageId("1000000000000000100".to_owned()))
            .await
            .expect("mark");
        assert_eq!(
            back.last_read.as_str(),
            "1000000000000000200",
            "a stale client must not drag the read mark backwards"
        );

        let forward = store
            .mark_read(&channel, &MessageId("1000000000000000300".to_owned()))
            .await
            .expect("mark");
        assert_eq!(forward.last_read.as_str(), "1000000000000000300");
        assert_eq!(store.read_marks().await.expect("marks").len(), 1);
    }

    #[tokio::test]
    async fn the_inbox_overlay_survives_the_store_being_closed_and_reopened() {
        // THE property that distinguishes an overlay from a cache, and the reason `#50 todo-view`
        // depends on `#48 transcript-storage`: a database inside a container image is storage
        // until the first rebuild. Nothing in `store::fake` can make this claim.
        let dir = TempDir::new("sqlite-dismissals");
        let channel = ChannelId("1111111111".to_owned());
        let dealt = MessageId("1000000000000000200".to_owned());
        let left = MessageId("1000000000000000300".to_owned());
        {
            let store = store(&dir, Retention::default());
            assert_eq!(
                store
                    .dismiss(&channel, std::slice::from_ref(&dealt))
                    .await
                    .expect("dismiss"),
                1
            );
            // The second one is the control: without it, "the file remembers" is satisfied by a
            // reopen that answers everything.
            assert_eq!(
                store
                    .dismiss(&channel, std::slice::from_ref(&dealt))
                    .await
                    .expect("dismiss again"),
                0,
                "dismissing something twice reported a second change"
            );
        }

        let reopened = store(&dir, Retention::default());
        assert_eq!(
            reopened.dismissals(&channel).await.expect("read"),
            vec![dealt.clone()],
            "the inbox overlay did not survive a restart, which makes it a cache"
        );
        assert!(
            !reopened
                .dismissals(&channel)
                .await
                .expect("read")
                .contains(&left),
            "a message nobody dismissed came back marked as dealt with"
        );

        // ...and the undo is durable too, which is the half a write-only overlay would fail.
        assert_eq!(
            reopened
                .restore(&channel, std::slice::from_ref(&dealt))
                .await
                .expect("restore"),
            1
        );
        drop(reopened);
        assert!(
            store(&dir, Retention::default())
                .dismissals(&channel)
                .await
                .expect("read")
                .is_empty(),
            "an undo did not survive the restart the dismissal did"
        );
    }

    #[tokio::test]
    async fn the_dismissal_table_is_bounded_by_count_and_the_oldest_mark_goes_first() {
        let dir = TempDir::new("sqlite-dismissal-bound");
        let store = store(
            &dir,
            Retention {
                max_dismissals: 2,
                ..Retention::default()
            },
        );
        let channel = ChannelId("1111111111".to_owned());
        for n in 0..2_u64 {
            store
                .dismiss(
                    &channel,
                    &[MessageId(format!("100000000000000{:04}", 100 + n))],
                )
                .await
                .expect("dismiss");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        store
            .dismiss(&channel, &[MessageId("1000000000000000999".to_owned())])
            .await
            .expect("dismiss");
        let held = store.dismissals(&channel).await.expect("read");
        assert_eq!(held.len(), 2, "the ceiling did not hold");
        assert!(
            held.iter().any(|id| id.as_str() == "1000000000000000999"),
            "the ceiling evicted the mark that was just made: {held:?}"
        );
        assert!(
            !held.iter().any(|id| id.as_str() == "1000000000000000100"),
            "the ceiling evicted the newest mark instead of the oldest: {held:?}"
        );
    }

    #[tokio::test]
    async fn the_owners_own_first_marks_never_evict_the_marks_he_made_himself() {
        // `#549 own-read-stored`: the reviewer's second finding against writing marks for his own
        // messages. Each class is bounded apart, so a flood of his own words leaves his Done alone.
        let dir = TempDir::new("sqlite-own-budget");
        let store = store(
            &dir,
            Retention {
                max_dismissals: 2,
                ..Retention::default()
            },
        );
        let channel = ChannelId("1111111111".to_owned());
        let his_done: Vec<MessageId> = (0..2_u64)
            .map(|n| MessageId(format!("100000000000000{:04}", 100 + n)))
            .collect();
        store.dismiss(&channel, &his_done).await.expect("dismiss");
        for n in 0..5_u64 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            let own = MessageId(format!("100000000000000{:04}", 500 + n));
            let decided = store
                .decide_own(&channel, std::slice::from_ref(&own), true)
                .await
                .expect("decide");
            assert_eq!(decided, vec![own]);
        }
        let held = store.dismissals(&channel).await.expect("read");
        for id in &his_done {
            assert!(
                held.contains(id),
                "an own first mark evicted {id:?}: {held:?}"
            );
        }
        // His own first marks keep their own bound, the newest kept.
        let own_held: Vec<&MessageId> = held.iter().filter(|id| !his_done.contains(id)).collect();
        assert_eq!(
            own_held,
            vec![
                &MessageId("1000000000000000504".to_owned()),
                &MessageId("1000000000000000503".to_owned()),
            ]
        );
        // And the other way: his Done marks never evict his own first marks.
        store
            .dismiss(&channel, &[MessageId("1000000000000000900".to_owned())])
            .await
            .expect("dismiss");
        let held = store.dismissals(&channel).await.expect("read");
        assert!(held.contains(&MessageId("1000000000000000503".to_owned())));
        assert!(
            !held.contains(&his_done[0]),
            "his own bound did not hold: {held:?}"
        );
        // An old message of his, met on a walk back through history, decided now: its mark is the
        // one that goes, by the message's position, not the newest messages' marks.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let old = MessageId("1000000000000000050".to_owned());
        store
            .decide_own(&channel, std::slice::from_ref(&old), true)
            .await
            .expect("decide");
        let held = store.dismissals(&channel).await.expect("read");
        for newest in ["1000000000000000504", "1000000000000000503"] {
            assert!(
                held.contains(&MessageId(newest.to_owned())),
                "an old message's first mark evicted {newest}: {held:?}"
            );
        }
        assert!(!held.contains(&old));
        assert_eq!(
            store
                .own_decided(&channel, std::slice::from_ref(&old))
                .await
                .expect("decided"),
            vec![old],
            "the record of decisions reaches further back than the marks"
        );
    }

    #[tokio::test]
    async fn an_own_message_put_back_stays_decided_across_a_reopen() {
        // `#549 own-read-stored`: decided once, never again — the reviewer's first finding.
        let dir = TempDir::new("sqlite-own-decided");
        let channel = ChannelId("1111111111".to_owned());
        let his = MessageId("1000000000000000200".to_owned());
        let later = MessageId("1000000000000000300".to_owned());
        {
            let store = store(&dir, Retention::default());
            assert_eq!(
                store
                    .decide_own(&channel, std::slice::from_ref(&his), true)
                    .await
                    .expect("decide"),
                vec![his.clone()]
            );
            assert_eq!(
                store.dismissals(&channel).await.expect("read"),
                vec![his.clone()]
            );
            assert_eq!(
                store
                    .restore(&channel, std::slice::from_ref(&his))
                    .await
                    .expect("restore"),
                1
            );
        }
        let store = store(&dir, Retention::default());
        assert_eq!(
            store
                .own_decided(&channel, &[his.clone(), later.clone()])
                .await
                .expect("decided"),
            vec![his.clone()]
        );
        assert!(store
            .decide_own(&channel, &[his.clone(), later.clone()], true)
            .await
            .expect("decide")
            .contains(&later));
        assert_eq!(
            store.dismissals(&channel).await.expect("read"),
            vec![later.clone()]
        );
        // What "Apply to existing messages" would mark: the one put back.
        assert_eq!(
            store.own_not_done().await.expect("not done"),
            vec![(channel.clone(), vec![his.clone()])]
        );
        assert_eq!(
            store
                .dismiss_own(&channel, std::slice::from_ref(&his))
                .await
                .expect("apply"),
            vec![his.clone()]
        );
        assert!(store.own_not_done().await.expect("not done").is_empty());
        // A purge forgets which were decided, with the marks.
        store.purge_everything().await.expect("purge");
        assert!(store
            .own_decided(&channel, &[his, later])
            .await
            .expect("decided")
            .is_empty());
    }

    #[tokio::test]
    async fn an_old_dismissal_is_never_collected_by_age_the_way_an_old_summary_is() {
        // The deliberate asymmetry in `Retention`, and the ONE test that can see it. A dismissal
        // written now is inside any age limit expressible in whole days, so this backdates the row
        // by a hundred days in the file itself and then triggers a prune — which is what a real
        // deployment does after three months of use. An age bound here would put a message the
        // owner cleared in the spring back in front of him in the summer, and nothing on the row
        // would say why.
        let dir = TempDir::new("sqlite-dismissal-age");
        let store = store(
            &dir,
            Retention {
                retain_days: 30,
                ..Retention::default()
            },
        );
        let channel = ChannelId("1111111111".to_owned());
        let ancient = MessageId("1000000000000000100".to_owned());
        store
            .dismiss(&channel, std::slice::from_ref(&ancient))
            .await
            .expect("dismiss");
        {
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .execute(
                    "UPDATE dismissals SET at_ms = ?1",
                    [now_ms() - 100 * 86_400_000],
                )
                .expect("backdate");
        }

        // THE CONTROL, in the same file under the same retention: a summary of the same age IS
        // collected. Without it this test would pass on a store that prunes nothing at all.
        let key = SummaryKey {
            channel: channel.clone(),
            message: ancient.clone(),
            content_hash: 7,
            version: "current".to_owned(),
        };
        store
            .cache_summary(&key, "old text", None)
            .await
            .expect("cache");
        {
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .execute(
                    "UPDATE summaries SET made_at_ms = ?1",
                    [now_ms() - 100 * 86_400_000],
                )
                .expect("backdate");
        }

        // One more write of each, which is when every bound in this store is applied.
        store
            .dismiss(&channel, &[MessageId("1000000000000000200".to_owned())])
            .await
            .expect("dismiss");
        let fresh = SummaryKey {
            message: MessageId("1000000000000000200".to_owned()),
            ..key.clone()
        };
        store
            .cache_summary(&fresh, "new text", None)
            .await
            .expect("cache");

        assert!(
            store
                .dismissals(&channel)
                .await
                .expect("read")
                .contains(&ancient),
            "an age bound reached the inbox overlay and resurrected a message the owner cleared"
        );
        assert_eq!(
            store.cached_summary(&key).await.expect("read"),
            None,
            "the control failed: the age bound is not collecting anything at all, so the \
             assertion above says nothing"
        );
    }

    #[tokio::test]
    async fn a_read_mark_refuses_an_id_it_cannot_order() {
        let dir = TempDir::new("sqlite-badmark");
        let store = store(&dir, Retention::default());
        let error = store
            .mark_read(
                &ChannelId("1111111111".to_owned()),
                &MessageId("newest".to_owned()),
            )
            .await
            .expect_err("must refuse");
        assert_eq!(error.code(), "bad_id", "{error}");
    }

    #[tokio::test]
    async fn purging_erases_both_kinds_of_state_and_leaves_the_store_usable() {
        let dir = TempDir::new("sqlite-purge");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        store
            .append_turn(&id("conv"), &Turn::now(Speaker::You, "hello"))
            .await
            .expect("append");
        store
            .mark_read(&channel, &MessageId("1000000000000000200".to_owned()))
            .await
            .expect("mark");
        store
            .dismiss(&channel, &[MessageId("1000000000000000300".to_owned())])
            .await
            .expect("dismiss");

        store.purge_everything().await.expect("purge");
        assert!(store.conversations().await.expect("list").is_empty());
        assert!(store.read_marks().await.expect("marks").is_empty());
        assert!(
            store.dismissals(&channel).await.expect("read").is_empty(),
            "the operator's erase left the record of what he had dealt with behind"
        );

        store
            .append_turn(&id("conv"), &Turn::now(Speaker::You, "still working"))
            .await
            .expect("a purge must not break the store");
    }

    #[test]
    fn a_database_from_a_newer_server_is_refused_rather_than_written_to() {
        let dir = TempDir::new("sqlite-future");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .pragma_update(None, "user_version", 99_i64)
                .expect("pretend a newer server wrote this");
        }
        let error = SqliteStore::open(&file, Retention::default()).expect_err("must refuse");
        assert_eq!(error.code(), "storage_error", "{error}");
        assert!(
            error.to_string().contains("newer vibe-talk"),
            "the operator has to be told why: {error}"
        );
    }

    #[tokio::test]
    async fn label_groups_round_trip_refuse_a_second_group_and_survive_reopen() {
        let dir = TempDir::new("sqlite-label-groups");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        let store = SqliteStore::open(&file, Retention::default()).expect("open");
        assert!(store.label_groups().await.expect("read").groups.is_empty());

        let made = store
            .create_label_group(
                "benchmarking",
                &["benchmark".to_owned(), "benchmarking".to_owned()],
            )
            .await
            .expect("create");
        assert_eq!(made.groups.len(), 1);
        assert_eq!(made.groups[0].display, "benchmarking");
        assert_eq!(
            made.groups[0].spellings,
            vec!["benchmark".to_owned(), "benchmarking".to_owned()]
        );
        assert!(made.revision > 0);

        // A spelling already grouped refuses a second group, naming the first.
        let refused = store
            .create_label_group("perf", &["benchmark".to_owned(), "perf".to_owned()])
            .await
            .expect_err("a grouped spelling must refuse");
        assert!(refused.to_string().contains("already belongs"), "{refused}");

        // Editing keeps its own spellings, renames, and bumps the revision.
        let edited = store
            .update_label_group(
                made.groups[0].id,
                "benchmarking",
                &[
                    "bench".to_owned(),
                    "benchmark".to_owned(),
                    "benchmarking".to_owned(),
                ],
            )
            .await
            .expect("edit");
        assert_eq!(edited.groups[0].spellings.len(), 3);
        assert!(edited.revision > made.revision);

        // Persistence across reopen, and the ensure step is idempotent: opening
        // the same file again neither fails nor loses the group.
        drop(store);
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        let held = reopened.label_groups().await.expect("read back");
        assert_eq!(held.groups.len(), 1);
        assert_eq!(held.groups[0].spellings.len(), 3);

        // Dissolve: the spellings are plain labels again.
        let gone = reopened
            .dissolve_label_group(held.groups[0].id)
            .await
            .expect("dissolve");
        assert!(gone.groups.is_empty());
    }

    #[tokio::test]
    async fn message_labels_round_trip_bound_and_survive_reopen_without_moving_the_ladder() {
        // `#2279 vibe-talk-post-facto-labels`: menu labels keyed by (channel, message, name),
        // idempotent both ways, bounded per message, kept across a reopen, outside the ladder.
        let dir = TempDir::new("sqlite-message-labels");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        let store = SqliteStore::open(&file, Retention::default()).expect("open");
        let channel = ChannelId("C1".to_owned());
        let other = ChannelId("C2".to_owned());
        let message = MessageId("1700000000.000100".to_owned());
        assert!(store.message_labels().await.expect("read").rows.is_empty());

        let added = store
            .set_message_label(&channel, &message, "#kvm", true)
            .await
            .expect("add");
        assert!(added.changed);
        assert_eq!(added.names, vec!["#kvm".to_owned()]);
        assert!(added.revision > 0);
        let again = store
            .set_message_label(&channel, &message, "#kvm", true)
            .await
            .expect("add again");
        assert!(!again.changed, "an add is idempotent");
        assert_eq!(again.revision, added.revision);
        let plain = store
            .set_message_label(&channel, &message, "merge queue", true)
            .await
            .expect("add plain");
        assert_eq!(
            plain.names,
            vec!["#kvm".to_owned(), "merge queue".to_owned()]
        );
        assert!(plain.revision > added.revision);
        // Message ids are per channel: the same id in another channel is another message.
        let elsewhere = store
            .set_message_label(&other, &message, "#perf", true)
            .await
            .expect("other channel");
        assert_eq!(elsewhere.names, vec!["#perf".to_owned()]);

        // The per-message bound.
        let crowded = MessageId("1700000000.000200".to_owned());
        for n in 0..crate::labels::MAX_MANUAL_LABELS_PER_MESSAGE {
            store
                .set_message_label(&channel, &crowded, &format!("#l{n}"), true)
                .await
                .expect("within the bound");
        }
        let refused = store
            .set_message_label(&channel, &crowded, "#onemore", true)
            .await
            .expect_err("past the bound");
        assert!(matches!(refused, StoreError::TooLarge(_)), "{refused}");

        // Reopen: kept, and the ensure step neither fails nor moves `user_version`.
        drop(store);
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        let held = reopened.message_labels().await.expect("read back");
        let ours: Vec<&str> = held
            .rows
            .iter()
            .filter(|row| row.channel_id == "C1" && row.message_id == message.as_str())
            .map(|row| row.name.as_str())
            .collect();
        assert_eq!(ours, ["#kvm", "merge queue"]);
        {
            let guard = reopened
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let version: i64 = guard
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("version");
            assert_eq!(
                usize::try_from(version).expect("version"),
                MIGRATIONS.len(),
                "the menu-label tables must not move user_version"
            );
        }

        // Remove: idempotent, and only that name of that message.
        let removed = reopened
            .set_message_label(&channel, &message, "#kvm", false)
            .await
            .expect("remove");
        assert!(removed.changed);
        assert_eq!(removed.names, vec!["merge queue".to_owned()]);
        let removed_again = reopened
            .set_message_label(&channel, &message, "#kvm", false)
            .await
            .expect("remove again");
        assert!(!removed_again.changed);

        // The purge takes them, revision and all.
        reopened.purge_everything().await.expect("purge");
        let after = reopened.message_labels().await.expect("read");
        assert!(after.rows.is_empty());
        assert_eq!(after.revision, 0);
    }

    #[test]
    fn a_v26_database_with_the_label_tables_already_present_opens_and_serves() {
        // Rollback compatibility (coordb, #1825): the tables live outside the
        // ladder, so a database at the current ladder version that already
        // holds them opens under this build, and `user_version` never moved.
        let dir = TempDir::new("sqlite-label-rollback");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let version: i64 = guard
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("version");
            assert_eq!(
                usize::try_from(version).expect("version"),
                MIGRATIONS.len(),
                "the ensure step must not move user_version"
            );
            let tables: i64 = guard
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'table' \
                     AND name IN ('label_groups', 'label_group_spellings', 'label_group_state')",
                    [],
                    |row| row.get(0),
                )
                .expect("tables");
            assert_eq!(tables, 3, "a fresh database gets the tables");
        }
        // Open twice: the ensure step is idempotent.
        SqliteStore::open(&file, Retention::default()).expect("second open");
    }

    #[tokio::test]
    async fn a_cached_summary_is_returned_only_for_the_exact_key_it_was_filed_under() {
        let dir = TempDir::new("sqlite-summaries");
        let store = store(&dir, Retention::default());
        let key = SummaryKey {
            channel: ChannelId("1111111111".to_owned()),
            message: MessageId("1000000000000000200".to_owned()),
            content_hash: 0xdead_beef_dead_beef,
            version: "v1-elevenlabs-agent-w3-c160-aaaa".to_owned(),
        };
        assert_eq!(store.cached_summary(&key).await.expect("miss"), None);

        store
            .cache_summary(&key, "the runner stalled overnight", None)
            .await
            .expect("cache");
        assert_eq!(
            store
                .cached_summary(&key)
                .await
                .expect("hit")
                .map(|hit| hit.text)
                .as_deref(),
            Some("the runner stalled overnight")
        );

        // Each part of the key is asserted separately, because a lookup that ignored one of them
        // would serve a stale summary for exactly one reason and pass every other check here.
        let edited = SummaryKey {
            content_hash: 0x0bad_c0de_0bad_c0de,
            ..key.clone()
        };
        assert_eq!(
            store.cached_summary(&edited).await.expect("miss"),
            None,
            "an edited message must not be served the old summary"
        );
        let repolicied = SummaryKey {
            version: "v1-elevenlabs-agent-w3-c200-bbbb".to_owned(),
            ..key.clone()
        };
        assert_eq!(
            store.cached_summary(&repolicied).await.expect("miss"),
            None,
            "a changed policy must not be served a summary produced under the old one"
        );
        let elsewhere = SummaryKey {
            message: MessageId("1000000000000000201".to_owned()),
            ..key.clone()
        };
        assert_eq!(store.cached_summary(&elsewhere).await.expect("miss"), None);
    }

    #[tokio::test]
    async fn summaries_with_a_prefix_answer_newest_first_under_their_limit() {
        // `#3510 discord-short-links`: the startup preload of filed
        // thread names reads the real table, not only the fake.
        let dir = TempDir::new("sqlite-prefix");
        let store = store(&dir, Retention::default());
        let key = |channel: &str, message: &str, version: &str| SummaryKey {
            channel: ChannelId(channel.to_owned()),
            message: MessageId(message.to_owned()),
            content_hash: 0,
            version: version.to_owned(),
        };
        for (held, text) in [
            (
                key("c1", "thread-name:t1", super::super::KEPT_VERSION),
                "one",
            ),
            (
                key("c2", "thread-name:t2", super::super::KEPT_VERSION),
                "two",
            ),
            (
                key("c1", "thread-sentence:t1", super::super::KEPT_VERSION),
                "sentence",
            ),
            (key("c1", "thread-name:t3", "current"), "other version"),
        ] {
            store.cache_summary(&held, text, None).await.expect("cache");
        }
        // Touch t1's row into the past, so newest-first is measured
        // rather than hoped for from write order inside one millisecond.
        store
            .with_connection(|connection| {
                connection
                    .execute(
                        "UPDATE summaries SET made_at_ms = made_at_ms - 1000
                         WHERE message_id = 'thread-name:t1'",
                        [],
                    )
                    .map_err(backend)?;
                Ok(())
            })
            .await
            .expect("age t1");
        let held = store
            .summaries_with_prefix(super::super::KEPT_VERSION, "thread-name:", 10)
            .await
            .expect("prefix");
        assert_eq!(
            held.iter()
                .map(|(key, hit)| (
                    key.channel.as_str(),
                    key.message.as_str(),
                    hit.text.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("c2", "thread-name:t2", "two"),
                ("c1", "thread-name:t1", "one")
            ]
        );
        let limited = store
            .summaries_with_prefix(super::super::KEPT_VERSION, "thread-name:", 1)
            .await
            .expect("limited");
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].1.text, "two", "the newest survives the limit");
    }

    #[tokio::test]
    async fn the_sweep_collects_every_summary_from_an_older_policy_and_nothing_else() {
        let dir = TempDir::new("sqlite-sweep");
        let store = store(&dir, Retention::default());
        let base = SummaryKey {
            channel: ChannelId("1111111111".to_owned()),
            message: MessageId("1000000000000000200".to_owned()),
            content_hash: 1,
            version: String::new(),
        };
        for version in ["old-a", "old-b", "current"] {
            store
                .cache_summary(
                    &SummaryKey {
                        version: version.to_owned(),
                        ..base.clone()
                    },
                    version,
                    None,
                )
                .await
                .expect("cache");
        }

        assert_eq!(
            store
                .forget_summaries_except("current")
                .await
                .expect("sweep"),
            2,
            "the sweep must collect exactly the entries produced under an older policy"
        );
        assert_eq!(
            store
                .cached_summary(&SummaryKey {
                    version: "current".to_owned(),
                    ..base.clone()
                })
                .await
                .expect("hit")
                .map(|hit| hit.text)
                .as_deref(),
            Some("current"),
            "the sweep took the current policy's entries with it"
        );
        assert_eq!(
            store
                .forget_summaries_except("current")
                .await
                .expect("sweep"),
            0,
            "a second sweep must find nothing left to do"
        );
    }

    /// Count the rows the summary cache is actually holding.
    ///
    /// Straight SQL rather than a trait method, because what is under test is the TABLE — an
    /// entry the key can no longer reach still occupies a row, and a count that went through
    /// `cached_summary` could not see one.
    fn summary_rows(store: &SqliteStore) -> i64 {
        let guard = store
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .query_row("SELECT COUNT(*) FROM summaries", [], |row| row.get(0))
            .expect("count")
    }

    fn summary_key(message: &str, content_hash: u64) -> SummaryKey {
        SummaryKey {
            channel: ChannelId("1111111111".to_owned()),
            message: MessageId(message.to_owned()),
            content_hash,
            version: "current".to_owned(),
        }
    }

    #[tokio::test]
    async fn the_summary_cache_is_bounded_by_count_and_evicts_the_oldest_first() {
        // Without this the table is the one thing in the store with no bound at all: every edit
        // of a message adds a row and orphans the last one, and nothing ever collects it.
        let dir = TempDir::new("sqlite-summary-count");
        let store = store(
            &dir,
            Retention {
                max_summaries: 3,
                retain_days: 0,
                summary_retain_days: 0,
                ..Retention::default()
            },
        );
        for n in 0..5_u64 {
            store
                .cache_summary(
                    &summary_key(&format!("100000000000000000{n}"), n),
                    &format!("summary {n}"),
                    None,
                )
                .await
                .expect("cache");
            // The bound is on made_at_ms, which comes from the clock; without a gap the five
            // writes can share a millisecond and the eviction order would be decided by the
            // rowid tie-break alone.
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert_eq!(
            summary_rows(&store),
            3,
            "the summary table grew past its ceiling"
        );
        for n in 0..2_u64 {
            assert_eq!(
                store
                    .cached_summary(&summary_key(&format!("100000000000000000{n}"), n))
                    .await
                    .expect("read"),
                None,
                "entry {n} is the oldest and must have been evicted first"
            );
        }
        for n in 2..5_u64 {
            assert_eq!(
                store
                    .cached_summary(&summary_key(&format!("100000000000000000{n}"), n))
                    .await
                    .expect("read")
                    .map(|hit| hit.text)
                    .as_deref(),
                Some(format!("summary {n}").as_str()),
                "the newest entries must be the ones kept"
            );
        }
    }

    #[tokio::test]
    async fn a_kept_entry_outlives_the_policy_sweep_and_a_flood_of_summaries_and_is_bounded_alone()
    {
        // `#233 llm-summarizer`. A thread's display name is chosen once. Filed in this table, it
        // used to be evicted by ordinary summary traffic and swept by any policy change, and the
        // thread was then given a different name.
        let dir = TempDir::new("sqlite-summary-kept");
        let store = store(
            &dir,
            Retention {
                max_summaries: 3,
                retain_days: 0,
                summary_retain_days: 0,
                ..Retention::default()
            },
        );
        let kept = SummaryKey {
            version: super::super::KEPT_VERSION.to_owned(),
            ..summary_key("thread-name:spaces/A/threads/runner", 0)
        };
        store
            .cache_summary(&kept, "runner-wedged", None)
            .await
            .expect("cache");
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        for n in 0..10_u64 {
            store
                .cache_summary(
                    &summary_key(&format!("100000000000000000{n}"), n),
                    &format!("summary {n}"),
                    None,
                )
                .await
                .expect("cache");
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert_eq!(
            store
                .cached_summary(&kept)
                .await
                .expect("read")
                .map(|hit| hit.text)
                .as_deref(),
            Some("runner-wedged"),
            "ten newer summaries under a ceiling of three evicted the kept entry"
        );
        assert_eq!(
            summary_rows(&store),
            4,
            "three summaries plus the kept entry"
        );
        assert_eq!(
            store
                .forget_summaries_except("a-new-policy")
                .await
                .expect("sweep"),
            3,
            "the sweep collects the summaries of the old policy..."
        );
        assert_eq!(
            store
                .cached_summary(&kept)
                .await
                .expect("read")
                .map(|hit| hit.text)
                .as_deref(),
            Some("runner-wedged"),
            "...and never the entry that belongs to no policy"
        );
        // Kept entries are bounded too, on their own.
        for n in 0..5_u64 {
            store
                .cache_summary(
                    &SummaryKey {
                        version: super::super::KEPT_VERSION.to_owned(),
                        ..summary_key(&format!("thread-name:{n}"), 0)
                    },
                    &format!("name-{n}"),
                    None,
                )
                .await
                .expect("cache");
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert_eq!(
            summary_rows(&store),
            3,
            "kept entries grew past their own ceiling"
        );
        assert_eq!(store.cached_summary(&kept).await.expect("read"), None);
    }

    #[tokio::test]
    async fn an_orphaned_summary_is_collected_by_the_age_limit_the_sweep_cannot_reach() {
        // The exact shape of the leak: a message is EDITED upstream, so the entry under the old
        // content hash is unreachable by key and stays under the CURRENT policy version — which
        // is the one thing `forget_summaries_except` will never delete. The age bound is what
        // collects it, and this test is the only thing that says so.
        let dir = TempDir::new("sqlite-summary-orphan");
        let store = store(
            &dir,
            Retention {
                retain_days: 1,
                summary_retain_days: 1,
                ..Retention::default()
            },
        );
        let key = summary_key("1000000000000000200", 0xdead_beef);
        store
            .cache_summary(&key, "the runner stalled overnight", None)
            .await
            .expect("cache");
        // Age it two days, which is what the passage of time would do.
        {
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .execute(
                    "UPDATE summaries SET made_at_ms = ?1",
                    [now_ms() - 2 * 86_400_000],
                )
                .expect("age the row");
        }
        assert_eq!(summary_rows(&store), 1, "the row to be collected is there");
        assert_eq!(
            store
                .forget_summaries_except("current")
                .await
                .expect("sweep"),
            0,
            "the startup sweep must NOT be what collects this; it deletes by policy version, and \
             an orphan is under the current one"
        );
        assert_eq!(summary_rows(&store), 1);

        // The edited message's summary is written under a new content hash — and that write is
        // what collects the orphan.
        store
            .cache_summary(
                &summary_key("1000000000000000200", 0x0bad_c0de),
                "reverted",
                None,
            )
            .await
            .expect("cache");
        assert_eq!(
            summary_rows(&store),
            1,
            "the entry for the message's old text outlived the age limit"
        );
        assert_eq!(
            store
                .cached_summary(&summary_key("1000000000000000200", 0x0bad_c0de))
                .await
                .expect("read")
                .map(|hit| hit.text)
                .as_deref(),
            Some("reverted"),
            "the age limit took the live entry too"
        );
    }

    #[tokio::test]
    async fn a_database_at_an_older_schema_version_is_brought_forward() {
        // The migration ladder is only real once it has been walked. This builds a file with ONLY
        // the first migration applied -- the shape every existing deployment is at -- and requires
        // that opening it with today's code makes the newer tables usable.
        let dir = TempDir::new("sqlite-upgrade");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open");
            connection.execute_batch(MIGRATIONS[0]).expect("v1");
            connection
                .pragma_update(None, "user_version", 1_i64)
                .expect("stamp");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("upgrade");
        let key = SummaryKey {
            channel: ChannelId("1111111111".to_owned()),
            message: MessageId("1000000000000000200".to_owned()),
            content_hash: 7,
            version: "current".to_owned(),
        };
        store
            .cache_summary(&key, "it works", None)
            .await
            .expect("the newer table has to exist after the upgrade");
        assert_eq!(
            store
                .cached_summary(&key)
                .await
                .expect("hit")
                .map(|hit| hit.text)
                .as_deref(),
            Some("it works")
        );
        // ...and so does the one after it, which is the whole point of a LADDER: a file at v1
        // has to arrive at the newest shape, not at the shape of the migration that came next.
        store
            .dismiss(
                &ChannelId("1111111111".to_owned()),
                &[MessageId("1000000000000000200".to_owned())],
            )
            .await
            .expect("the v3 table has to exist after the upgrade too");
        // ...and the v4 one. `#39 channel-alias` added the newest rung, and a ladder is only
        // proven at its top.
        store
            .set_channel_alias(&ChannelId("1111111111".to_owned()), "the build channel")
            .await
            .expect("the v4 table has to exist after the upgrade too");
        // And the older table's data is still reachable, which is the half a DROP-and-recreate
        // migration would silently lose.
        store
            .append_turn(&id("conv"), &Turn::now(Speaker::You, "still here"))
            .await
            .expect("append");
    }

    #[tokio::test]
    async fn a_channel_alias_survives_a_restart_and_replaces_rather_than_accumulates() {
        // `#39 channel-alias`. The point of putting the name in the store instead of in memory:
        // the operator names a channel once and it is still named after a deploy.
        let dir = TempDir::new("sqlite-alias");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        let build = ChannelId("1111111111".to_owned());
        let lead = ChannelId("2222222222".to_owned());
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            store
                .set_channel_alias(&build, "the build channel")
                .await
                .expect("name it");
            store
                .set_channel_alias(&lead, "the team")
                .await
                .expect("name the other one");
            // Renaming REPLACES. Two rows for one channel would make "what is it called" a
            // question with two answers and no tie-break.
            store
                .set_channel_alias(&build, "the noisy one")
                .await
                .expect("rename it");
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        let found = reopened.channel_aliases().await.expect("read back");
        assert_eq!(found.len(), 2, "a rename must replace, not accumulate");
        assert_eq!(found[0].channel, build);
        assert_eq!(found[0].alias, "the noisy one");
        assert_eq!(found[1].channel, lead);
        assert_eq!(found[1].alias, "the team");

        reopened
            .clear_channel_alias(&build)
            .await
            .expect("clear one");
        let error = reopened
            .clear_channel_alias(&build)
            .await
            .expect_err("clearing a name that is gone is not a success");
        assert_eq!(error.code(), "not_found", "{error}");
        let left = reopened.channel_aliases().await.expect("read back");
        assert_eq!(left.len(), 1, "clearing one must not clear the other");
        assert_eq!(left[0].channel, lead);
    }

    #[tokio::test]
    async fn retention_never_renames_a_channel_back_behind_the_operators_back() {
        // Deliberately exempt from `Retention`, and this pins the exemption: an alias collected
        // on age would put the configured label back months later, with nothing on screen saying
        // why. The row is aged a year and every sweep this store runs is provoked.
        let dir = TempDir::new("sqlite-alias-retention");
        let store = store(
            &dir,
            Retention {
                retain_days: 1,
                summary_retain_days: 1,
                max_conversations: 1,
                max_summaries: 1,
                max_dismissals: 1,
                ..Retention::default()
            },
        );
        let channel = ChannelId("1111111111".to_owned());
        store
            .set_channel_alias(&channel, "the build channel")
            .await
            .expect("name it");
        {
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .execute(
                    "UPDATE channel_aliases SET set_at_ms = ?1",
                    [now_ms() - 365 * 86_400_000],
                )
                .expect("age the row");
        }
        // Every kind of write, because each one runs its own sweep and any of them could be the
        // one that reaches this table.
        store
            .append_turn(&id("conv"), &Turn::now(Speaker::You, "anything"))
            .await
            .expect("append");
        store
            .cache_summary(&summary_key("1000000000000000200", 1), "a summary", None)
            .await
            .expect("cache");
        store
            .dismiss(&channel, &[MessageId("1000000000000000200".to_owned())])
            .await
            .expect("dismiss");
        store
            .mark_read(&channel, &MessageId("1000000000000000200".to_owned()))
            .await
            .expect("mark");

        let found = store.channel_aliases().await.expect("read back");
        assert_eq!(
            found.len(),
            1,
            "no sweep may reach the operator's own names, however old they are"
        );
        assert_eq!(found[0].alias, "the build channel");
    }

    #[tokio::test]
    async fn forgetting_everything_forgets_the_names_too() {
        // The other side of the exemption above: "erase everything" has to mean everything, or
        // the one thing left behind is the one nothing on the screen mentions.
        let dir = TempDir::new("sqlite-alias-purge");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        store
            .set_channel_alias(&channel, "the build channel")
            .await
            .expect("name it");
        store.purge_everything().await.expect("purge");
        assert!(
            store.channel_aliases().await.expect("read back").is_empty(),
            "a purge that leaves the aliases behind has not erased everything"
        );
    }

    #[tokio::test]
    async fn thread_class_is_sticky_survives_restart_and_lists_for_transcripts() {
        // `#1608 agent-transcripts-timeline` (design section 2.2).
        let dir = TempDir::new("sqlite-thread-class");
        let file = dir.path().join("vibe-talk.sqlite3");
        let channel = ChannelId("C1".to_owned());
        let class = crate::transcripts::ThreadClass {
            agent: "coordx".to_owned(),
            team: None,
            day: "2026-11-15".to_owned(),
            source: crate::transcripts::ClassSource::Metadata,
        };
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            store
                .set_thread_class(&channel, "1700.0001", &class)
                .await
                .expect("class it");
            // A metadata re-read never unclasses or replaces.
            let other = crate::transcripts::ThreadClass {
                agent: "other".to_owned(),
                ..class.clone()
            };
            store
                .set_thread_class(&channel, "1700.0001", &other)
                .await
                .expect("sticky");
            assert_eq!(
                store
                    .thread_class(&channel, "1700.0001")
                    .await
                    .expect("read")
                    .expect("classed")
                    .agent,
                "coordx"
            );
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("reopen");
        // The class table is additive, outside the ladder (#1825 rule): the
        // file still reports the ladder's own version, so an older binary
        // opens it and simply never reads the table.
        {
            let connection = Connection::open(&file).expect("raw open");
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("version");
            assert_eq!(version, i64::try_from(MIGRATIONS.len()).expect("small"));
        }
        store
            .set_thread_class(&ChannelId("C2".to_owned()), "elsewhere", &class)
            .await
            .expect("another channel");
        assert_eq!(
            store.transcript_thread_ids(&channel).await.expect("scoped"),
            vec!["1700.0001".to_owned()],
            "`#3401`: the noise filter's query is this channel's alone"
        );
        let rows = store.transcript_threads().await.expect("index");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].thread_id, "1700.0001");
        assert_eq!(rows[0].class.day, "2026-11-15");
        // Only the owner's override replaces a class.
        let owned = crate::transcripts::ThreadClass {
            agent: "owner-pick".to_owned(),
            source: crate::transcripts::ClassSource::Owner,
            ..class.clone()
        };
        store
            .set_thread_class(&channel, "1700.0001", &owned)
            .await
            .expect("override");
        assert_eq!(
            store
                .thread_class(&channel, "1700.0001")
                .await
                .expect("read")
                .expect("classed")
                .agent,
            "owner-pick"
        );
    }

    #[tokio::test]
    async fn a_system_thread_survives_restart_inside_the_ladders_own_version() {
        // `#3453`: durability and the untouched `user_version` are the two
        // things only a real file can prove. The merge itself runs against
        // both backends in the lattice checks.
        let dir = TempDir::new("sqlite-system-thread");
        let file = dir.path().join("vibe-talk.sqlite3");
        let channel = ChannelId("C1".to_owned());
        let record = super::super::SystemThreadRecord {
            thread_id: "1700.0001".to_owned(),
            system: crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
            },
            week: Some("2026-12-21".to_owned()),
            root_message_id: Some(MessageId("1700.0001".to_owned())),
        };
        let standing = {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            store
                .record_system_thread(&channel, &record)
                .await
                .expect("record the week's thread");
            store
                .surface_system_thread(&channel, "1700.0001")
                .await
                .expect("surface")
                .expect("a row stands")
        };
        let store = SqliteStore::open(&file, Retention::default()).expect("reopen");
        {
            let connection = Connection::open(&file).expect("raw open");
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("version");
            assert_eq!(
                version,
                i64::try_from(MIGRATIONS.len()).expect("small"),
                "an additive table moved the ladder, so a rolled-back binary can't open this"
            );
            let indexed: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master \
                     WHERE type = 'index' AND name = 'system_thread_kind_week'",
                    [],
                    |row| row.get(0),
                )
                .expect("index");
            assert_eq!(indexed, 1);
        }
        assert_eq!(
            store
                .system_thread(&channel, "1700.0001")
                .await
                .expect("read back"),
            Some(standing.clone()),
            "the row, surfaced instant included, is the one that was written"
        );
        assert_eq!(
            store
                .definition_thread(&channel, "2026-12-21")
                .await
                .expect("ask"),
            Some(standing)
        );
    }

    #[tokio::test]
    async fn composer_drafts_round_trip_expire_and_purge() {
        // `#1840 vibe-talk-draft-sync-across-devices`.
        let dir = TempDir::new("sqlite-composer-drafts");
        let file = dir.path().join("vibe-talk.sqlite3");
        let channel = ChannelId("C1".to_owned());
        let store = SqliteStore::open(&file, Retention::default()).expect("open");
        // A draft typed on device A is stored with its device and version.
        let picks = [
            crate::contract::DraftMention {
                id: "U111".to_owned(),
                name: "Ada Lovelace".to_owned(),
            },
            crate::contract::DraftMention {
                id: "U222".to_owned(),
                name: "Bo".to_owned(),
            },
        ];
        let (stored, replaced) = store
            .put_composer_draft(
                &channel,
                "",
                crate::contract::DraftScope::Main,
                "half written on the phone",
                &picks,
                "dev-a",
                "phone",
            )
            .await
            .expect("put");
        let stored = stored.expect("stored");
        assert_eq!(stored.text, "half written on the phone");
        assert_eq!(stored.device_label, "phone");
        assert_eq!(stored.version, 1);
        // `#2859`: the picks round-trip with the words, in order.
        assert_eq!(stored.mentions, picks);
        assert_eq!(
            store.composer_drafts(&channel).await.expect("list")[0].mentions,
            picks
        );
        assert!(replaced.is_none());
        // Device B's newer words replace them, and the answer names the loss.
        let (stored, replaced) = store
            .put_composer_draft(
                &channel,
                "",
                crate::contract::DraftScope::Main,
                "continued on the laptop",
                &[],
                "dev-b",
                "laptop",
            )
            .await
            .expect("put again");
        let stored = stored.expect("stored");
        assert_eq!(stored.version, 2);
        // `#2859`: the newer words carry their own picks — none, here.
        assert!(stored.mentions.is_empty());
        assert_eq!(
            replaced.expect("replaced").text,
            "half written on the phone"
        );
        // The Discuss scope is its own row beside the main one.
        store
            .put_composer_draft(
                &channel,
                "1700.0001",
                crate::contract::DraftScope::Discuss,
                "a follow-up question",
                &[],
                "dev-a",
                "phone",
            )
            .await
            .expect("discuss put");
        assert_eq!(
            store.composer_drafts(&channel).await.expect("list").len(),
            2
        );
        // Sending clears: an empty write stores nothing.
        let (stored, _) = store
            .put_composer_draft(
                &channel,
                "",
                crate::contract::DraftScope::Main,
                "",
                &[],
                "dev-b",
                "laptop",
            )
            .await
            .expect("clear");
        assert!(stored.is_none());
        assert_eq!(
            store.composer_drafts(&channel).await.expect("list").len(),
            1
        );
        // An expired draft is never offered: age the row past seven days.
        {
            let connection = Connection::open(&file).expect("raw open");
            connection
                .execute(
                    "UPDATE composer_drafts SET updated_ms = ?1",
                    rusqlite::params![now_ms().saturating_sub(8 * 24 * 60 * 60 * 1000)],
                )
                .expect("age");
        }
        assert!(store
            .composer_drafts(&channel)
            .await
            .expect("list")
            .is_empty());
        // The table is outside the ladder: the file still reports its version.
        {
            let connection = Connection::open(&file).expect("raw open");
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("version");
            assert_eq!(version, i64::try_from(MIGRATIONS.len()).expect("small"));
        }
        // The purge drops drafts, and clearing a channel drops only its own.
        store
            .put_composer_draft(
                &channel,
                "",
                crate::contract::DraftScope::Main,
                "purge me",
                &[],
                "dev-a",
                "phone",
            )
            .await
            .expect("put");
        store.purge_everything().await.expect("purge");
        assert!(store
            .composer_drafts(&channel)
            .await
            .expect("list")
            .is_empty());
        store
            .put_composer_draft(
                &channel,
                "",
                crate::contract::DraftScope::Main,
                "channel clear",
                &[],
                "dev-a",
                "phone",
            )
            .await
            .expect("put");
        store.clear_channel_drafts(&channel).await.expect("clear");
        assert!(store
            .composer_drafts(&channel)
            .await
            .expect("list")
            .is_empty());
    }

    #[tokio::test]
    async fn added_channel_provenance_migrates_default_off_and_survives_restart() {
        let dir = TempDir::new("sqlite-added-channel-provenance");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..5] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute(
                    "INSERT INTO added_channels (channel_id, label, writable, added_at_ms)
                     VALUES ('direct-old', 'old direct row', 1, 7)",
                    [],
                )
                .expect("insert old row");
            connection
                .pragma_update(None, "user_version", 5_i64)
                .expect("stamp old schema");
        }

        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        let rows = store.added_channels().await.expect("load migrated row");
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].registration_provider.is_none(),
            "pre-managed rows must remain direct"
        );
        store
            .add_channel(
                &ChannelId("managed-new".to_owned()),
                "managed row",
                false,
                Some("https://bridge.example/v1"),
                8,
            )
            .await
            .expect("store managed row");
        drop(store);

        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        let rows = reopened.added_channels().await.expect("reload rows");
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|row| row.channel.as_str() == "direct-old"
                    && row.registration_provider.is_none())
        );
        assert!(rows.iter().any(|row| row.channel.as_str() == "managed-new"
            && row.registration_provider.as_deref() == Some("https://bridge.example/v1")));
    }

    #[tokio::test]
    async fn hidden_channels_arrive_on_an_existing_file_and_outlast_a_restart_and_a_purge() {
        // `#199 removable-config-channels`. The file in the wild is a v8 file with an owner's
        // list already in it, so that is what is upgraded here rather than a fresh one.
        let dir = TempDir::new("sqlite-hidden-channels");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..8] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute(
                    "INSERT INTO added_channels
                        (channel_id, label, writable, registration_provider, added_at_ms)
                     VALUES ('added-old', 'added before hiding existed', 0, NULL, 7)",
                    [],
                )
                .expect("insert old row");
            connection
                .pragma_update(None, "user_version", 8_i64)
                .expect("stamp old schema");
        }

        let configured = ChannelId("1111111111".to_owned());
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
            assert!(
                store.hidden_channels().await.expect("read").is_empty(),
                "an upgraded file must hide nothing the owner did not hide"
            );
            assert_eq!(
                store.added_channels().await.expect("read").len(),
                1,
                "the upgrade lost an added channel"
            );
            store.hide_channel(&configured, 10).await.expect("hide");
            store
                .hide_channel(&configured, 20)
                .await
                .expect("hiding twice is not an error");
        }

        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        assert_eq!(
            reopened.hidden_channels().await.expect("reload"),
            vec![configured.clone()],
            "a hidden channel came back after a restart"
        );
        reopened.purge_everything().await.expect("purge");
        assert_eq!(
            reopened.hidden_channels().await.expect("after purge"),
            vec![configured.clone()],
            "the purge reshaped the channel list, which it leaves alone like added channels"
        );
        reopened.unhide_channel(&configured).await.expect("show");
        reopened
            .unhide_channel(&configured)
            .await
            .expect("showing one that is not hidden is not an error");
        assert!(reopened.hidden_channels().await.expect("read").is_empty());
    }

    #[test]
    fn every_migration_applies_to_a_fresh_file_and_leaves_the_version_at_the_end() {
        let dir = TempDir::new("sqlite-migrate");
        let file = dir.path().join("vibe-talk.sqlite3");
        let store = SqliteStore::open(&file, Retention::default()).expect("open");
        let guard = store
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let version: i64 = guard
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("version");
        assert_eq!(
            usize::try_from(version).expect("non-negative"),
            MIGRATIONS.len(),
            "a fresh file must end at the newest schema version"
        );
    }

    #[tokio::test]
    async fn noise_rules_start_unsaved_survive_a_restart_and_an_empty_list_stays_empty() {
        // `#196 auto-read-noise`. Three states, and the file has to keep them apart: never saved
        // (the default stands in), a saved list, and a saved EMPTY list — the owner turning the
        // feature off, which must not bring the default back on the next start.
        let dir = TempDir::new("sqlite-noise");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            assert_eq!(
                store.noise_rules().await.expect("read"),
                None,
                "a fresh file must say 'never saved', not seed a list a read could not have written"
            );
            let stored = store
                .set_noise_rules(&[
                    "  Working…  ".to_owned(),
                    "working...".to_owned(),
                    "Thinking…".to_owned(),
                ])
                .await
                .expect("save");
            assert_eq!(stored, vec!["Working…".to_owned(), "Thinking…".to_owned()]);
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        assert_eq!(
            reopened.noise_rules().await.expect("read back"),
            Some(vec!["Working…".to_owned(), "Thinking…".to_owned()])
        );
        reopened.set_noise_rules(&[]).await.expect("turn it off");
        drop(reopened);
        let again = SqliteStore::open(&file, Retention::default()).expect("reopen again");
        assert_eq!(again.noise_rules().await.expect("read"), Some(Vec::new()));

        // A list the validator refuses changes nothing at all.
        let error = again
            .set_noise_rules(&["Working…".to_owned(), "*".to_owned()])
            .await
            .expect_err("a bare star would match everything");
        assert_eq!(error.code(), "bad_id", "{error}");
        assert_eq!(again.noise_rules().await.expect("read"), Some(Vec::new()));

        // The purge is the operator's "erase everything", and for this list that is the default.
        again
            .set_noise_rules(&["Working…".to_owned()])
            .await
            .expect("save");
        again.purge_everything().await.expect("purge");
        assert_eq!(again.noise_rules().await.expect("read"), None);
    }

    #[tokio::test]
    async fn a_not_noise_exemption_survives_a_restart_and_is_bounded_like_a_dismissal() {
        let dir = TempDir::new("sqlite-noise-exempt");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        let channel = ChannelId("1111111111".to_owned());
        let other = ChannelId("2222222222".to_owned());
        let retention = Retention {
            max_dismissals: 2,
            ..Retention::default()
        };
        {
            let store = SqliteStore::open(&file, retention).expect("open");
            // Not a snowflake, on purpose: nothing orders these, so nothing requires one.
            let added = store
                .exempt_from_noise(&channel, &[MessageId("spaces/A/messages/B".to_owned())])
                .await
                .expect("exempt");
            assert_eq!(added, 1);
            let again = store
                .exempt_from_noise(&channel, &[MessageId("spaces/A/messages/B".to_owned())])
                .await
                .expect("exempt again");
            assert_eq!(again, 0, "a repeated tap is not a second exemption");
        }
        let store = SqliteStore::open(&file, retention).expect("reopen");
        assert_eq!(
            store.noise_exemptions(&channel).await.expect("read"),
            vec![MessageId("spaces/A/messages/B".to_owned())]
        );
        assert!(
            store
                .noise_exemptions(&other)
                .await
                .expect("read")
                .is_empty(),
            "one channel's exemption leaked into another"
        );
        for id in ["1000000000000000001", "1000000000000000002"] {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            store
                .exempt_from_noise(&channel, &[MessageId(id.to_owned())])
                .await
                .expect("exempt");
        }
        let held = store.noise_exemptions(&channel).await.expect("read");
        assert_eq!(held.len(), 2, "the exemption table is unbounded");
        assert!(
            !held.contains(&MessageId("spaces/A/messages/B".to_owned())),
            "the ceiling evicted the wrong end: the oldest exemption goes first"
        );
        let error = store
            .exempt_from_noise(&channel, &[MessageId(String::new())])
            .await
            .expect_err("an empty id is not a message");
        assert_eq!(error.code(), "bad_id");
        store.purge_everything().await.expect("purge");
        assert!(store
            .noise_exemptions(&channel)
            .await
            .expect("read")
            .is_empty());
    }

    // --- pins, `#206 pin-message` ------------------------------------------------------------

    /// A pin of message `id`, sent at `sent` (ISO-8601).
    fn pinned(id: &str, sent: &str) -> PinSnapshot {
        PinSnapshot {
            message_id: MessageId(id.to_owned()),
            author: "build-bot".to_owned(),
            author_id: UserId("1000000000000000009".to_owned()),
            author_is_bot: true,
            content: format!("message {id}"),
            truncated: false,
            timestamp: sent.to_owned(),
            thread_id: None,
            thread_root: false,
        }
    }

    fn pin_ids(pins: &Pins) -> Vec<&str> {
        pins.pins
            .iter()
            .map(|pin| pin.snapshot.message_id.as_str())
            .collect()
    }

    #[tokio::test]
    async fn a_pin_is_idempotent_both_ways_and_only_a_real_change_moves_the_revision() {
        let dir = TempDir::new("sqlite-pins-idempotent");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        let other = ChannelId("2222222222".to_owned());
        assert_eq!(store.pins_revision(&channel).await.expect("read"), 0);

        let first = store
            .pin(
                &channel,
                &pinned("1000000000000000200", "2026-10-04T12:00:00Z"),
            )
            .await
            .expect("pin");
        assert!(first.changed && first.unpinned.is_empty());
        assert!(first.revision > 0, "a pin left the revision at zero");

        // THE REPEAT: same message, same snapshot. Not an error, and not a change — the revision
        // stays, so no other device is sent to re-read a list that did not move.
        let again = store
            .pin(
                &channel,
                &pinned("1000000000000000200", "2026-10-04T12:00:00Z"),
            )
            .await
            .expect("pin again");
        assert!(!again.changed, "pinning a pinned message reported a change");
        assert_eq!(again.revision, first.revision);
        let at = |change: &PinChange| change.pin.as_ref().map(|pin| pin.pinned_at_ms);
        assert!(at(&first).is_some());
        assert_eq!(
            at(&again),
            at(&first),
            "a repeat moved the pin in the bound's queue"
        );
        assert_eq!(store.pins(&channel).await.expect("read").pins.len(), 1);

        // A second pin after an EDIT refreshes the snapshot, and that is a change.
        let edited = store
            .pin(
                &channel,
                &PinSnapshot {
                    content: "edited since".to_owned(),
                    ..pinned("1000000000000000200", "2026-10-04T12:00:00Z")
                },
            )
            .await
            .expect("pin the edit");
        assert!(edited.changed && edited.revision > first.revision);
        assert_eq!(
            store.pins(&channel).await.expect("read").pins[0]
                .snapshot
                .content,
            "edited since"
        );

        // One channel's pin is not another's.
        assert!(store.pins(&other).await.expect("read").pins.is_empty());
        assert_eq!(store.pins_revision(&other).await.expect("read"), 0);

        let message = MessageId("1000000000000000200".to_owned());
        let off = store.unpin(&channel, &message).await.expect("unpin");
        assert!(off.changed && off.revision > edited.revision && off.pin.is_none());
        let off_again = store.unpin(&channel, &message).await.expect("unpin again");
        assert!(
            !off_again.changed,
            "unpinning an unpinned message reported a change"
        );
        assert_eq!(off_again.revision, off.revision);
        let list = store.pins(&channel).await.expect("read");
        assert!(list.pins.is_empty());
        assert_eq!(
            list.revision, off.revision,
            "the list and its revision disagree"
        );
    }

    #[tokio::test]
    async fn pins_survive_the_store_being_closed_and_reopened_snapshot_and_all() {
        // The property that makes a pin the server's and not a tab's: it is still there after a
        // restart, on whichever device asks.
        let dir = TempDir::new("sqlite-pins-reopen");
        let channel = ChannelId("1111111111".to_owned());
        let threaded = PinSnapshot {
            thread_id: Some("spaces/A/threads/B".to_owned()),
            thread_root: true,
            content: "é".repeat(2_100),
            ..pinned("1000000000000000300", "2026-10-04T13:00:00Z")
        };
        let revision = {
            let store = store(&dir, Retention::default());
            store
                .pin(
                    &channel,
                    &pinned("1000000000000000200", "2026-10-04T12:00:00Z"),
                )
                .await
                .expect("pin");
            store.pin(&channel, &threaded).await.expect("pin").revision
        };
        let reopened = store(&dir, Retention::default());
        let list = reopened.pins(&channel).await.expect("read");
        assert_eq!(
            pin_ids(&list),
            vec!["1000000000000000200", "1000000000000000300"],
            "the pins did not survive a restart"
        );
        assert_eq!(
            list.revision, revision,
            "the revision did not survive a restart"
        );
        let kept = &list.pins[1].snapshot;
        assert_eq!(kept.thread_id.as_deref(), Some("spaces/A/threads/B"));
        assert!(kept.thread_root && kept.author_is_bot);
        assert_eq!(kept.author_id.as_str(), "1000000000000000009");
        assert_eq!(
            kept.content.chars().count(),
            super::super::MAX_PIN_TEXT_CHARS,
            "the store kept more of the text than its bound"
        );
        assert!(kept.truncated);
        assert!(list.pins[1].pinned_at_ms > 0);
    }

    #[tokio::test]
    async fn pins_come_back_in_the_order_their_messages_were_sent_not_the_order_they_were_pinned() {
        let dir = TempDir::new("sqlite-pins-order");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        // Pinned newest-message first; two zones, so a string sort would get it wrong.
        for (id, sent) in [
            ("1000000000000000300", "2026-10-04T15:00:00+02:00"),
            ("1000000000000000100", "2026-10-04T11:00:00Z"),
            ("1000000000000000200", "2026-10-04T12:30:00Z"),
        ] {
            store.pin(&channel, &pinned(id, sent)).await.expect("pin");
        }
        assert_eq!(
            pin_ids(&store.pins(&channel).await.expect("read")),
            vec![
                "1000000000000000100",
                "1000000000000000200",
                "1000000000000000300"
            ]
        );
    }

    #[tokio::test]
    async fn the_pin_bound_drops_the_oldest_pin_in_that_channel_and_says_which() {
        let dir = TempDir::new("sqlite-pins-bound");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        let quiet = ChannelId("2222222222".to_owned());
        store
            .pin(
                &quiet,
                &pinned("1000000000000009999", "2026-10-04T09:00:00Z"),
            )
            .await
            .expect("the quiet channel's one pin");
        // Pinned in order 0..100, so pin 0 is the oldest PIN; its message is the NEWEST message,
        // so a bound that dropped by message time would pick the wrong one.
        let id = |n: usize| format!("{}", 1_000_000_000_000_001_000_u64 + n as u64);
        let sent = |n: usize| format!("2026-10-04T12:{:02}:{:02}Z", 59 - n / 60, 59 - n % 60);
        for n in 0..MAX_PINS_PER_CHANNEL {
            let change = store
                .pin(&channel, &pinned(&id(n), &sent(n)))
                .await
                .expect("pin");
            assert!(
                change.unpinned.is_empty(),
                "pin {n} unpinned something under the bound"
            );
            // Give this fixture an explicit pin order. Sleeping cannot guarantee increasing
            // wall-clock timestamps when the host adjusts its clock during a parallel suite.
            store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .execute(
                    "UPDATE pins SET pinned_at_ms = ?3 WHERE channel_id = ?1 AND message_id = ?2",
                    rusqlite::params![channel.as_str(), id(n), 1_700_000_000_000_i64 + n as i64],
                )
                .expect("order the fixture's pins");
        }
        // A repeat of the oldest pin at the bound: not a new pin, so nothing is dropped, and it
        // does not move to the back of the queue.
        let repeat = store
            .pin(&channel, &pinned(&id(0), &sent(0)))
            .await
            .expect("repeat");
        assert!(
            repeat.unpinned.is_empty(),
            "a repeat at the bound dropped a pin"
        );

        let over = store
            .pin(
                &channel,
                &pinned("1000000000000000001", "2026-10-01T00:00:00Z"),
            )
            .await
            .expect("one past the bound");
        assert_eq!(
            over.unpinned,
            vec![MessageId(id(0))],
            "the bound did not drop exactly the oldest pin"
        );
        let held = store.pins(&channel).await.expect("read");
        assert_eq!(
            held.pins.len(),
            MAX_PINS_PER_CHANNEL,
            "the bound did not hold"
        );
        assert!(
            pin_ids(&held).contains(&"1000000000000000001"),
            "the new pin was dropped"
        );
        assert!(!pin_ids(&held).contains(&id(0).as_str()));
        assert_eq!(
            pin_ids(&store.pins(&quiet).await.expect("read")),
            vec!["1000000000000009999"],
            "a busy channel's bound reached a quiet channel's pin"
        );
    }

    #[tokio::test]
    async fn no_age_limit_unpins_a_message_and_the_purge_erases_every_pin() {
        let dir = TempDir::new("sqlite-pins-age-purge");
        let store = store(
            &dir,
            Retention {
                retain_days: 1,
                summary_retain_days: 1,
                max_summaries: 1,
                ..Retention::default()
            },
        );
        let channel = ChannelId("1111111111".to_owned());
        store
            .pin(
                &channel,
                &pinned("1000000000000000200", "2025-01-01T00:00:00Z"),
            )
            .await
            .expect("pin");
        {
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .execute(
                    "UPDATE pins SET pinned_at_ms = ?1",
                    [now_ms() - 400 * 86_400_000],
                )
                .expect("age the pin");
        }
        // Every write that runs a sweep.
        store
            .append_turn(&id("conv"), &Turn::now(Speaker::You, "anything"))
            .await
            .expect("append");
        store
            .cache_summary(&summary_key("1000000000000000300", 1), "a summary", None)
            .await
            .expect("cache");
        let before = store.pins(&channel).await.expect("read");
        assert_eq!(before.pins.len(), 1, "an age limit unpinned a message");

        store.purge_everything().await.expect("purge");
        let after = store.pins(&channel).await.expect("read");
        assert!(
            after.pins.is_empty(),
            "the purge left a copy of somebody's words behind"
        );
        assert_eq!(after.revision, 0, "the purge left the revision behind");
        let next = store
            .pin(
                &channel,
                &pinned("1000000000000000400", "2026-10-04T12:00:00Z"),
            )
            .await
            .expect("the store still works");
        assert!(
            next.revision > before.revision,
            "a revision handed out before the purge was handed out again for another list"
        );
    }

    #[tokio::test]
    async fn the_pin_tables_arrive_on_a_file_at_the_previous_schema_with_everything_in_it_kept() {
        // The file in the wild is a v9 file holding a real owner's state. Built here with the v9
        // ladder and a row in every table, then opened with today's code.
        let dir = TempDir::new("sqlite-pins-upgrade");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..9] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch(
                    "INSERT INTO conversations VALUES ('conv', 1, 2, 'hello');
                     INSERT INTO turns VALUES ('conv', 1, 'you', 'hello', 1);
                     INSERT INTO read_marks VALUES ('1111111111', '1000000000000000100',
                                                    1000000000000000100, 5);
                     INSERT INTO dismissals VALUES ('1111111111', '1000000000000000150',
                                                    1000000000000000150, 6);
                     INSERT INTO channel_aliases VALUES ('1111111111', 'the build channel', 7);
                     INSERT INTO added_channels VALUES ('added-old', 'added', 0, 8, NULL);
                     INSERT INTO noise_exemptions VALUES ('1111111111', 'spaces/A/messages/B', 9);
                     INSERT INTO hidden_channels VALUES ('3333333333', 10);",
                )
                .expect("an owner's state");
            connection
                .pragma_update(None, "user_version", 9_i64)
                .expect("stamp old schema");
        }

        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        {
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let version: i64 = guard
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("version");
            assert_eq!(version, i64::try_from(MIGRATIONS.len()).expect("small"));
        }
        let channel = ChannelId("1111111111".to_owned());
        assert!(
            store.pins(&channel).await.expect("read").pins.is_empty(),
            "an upgraded file must pin nothing the owner did not pin"
        );
        store
            .pin(
                &channel,
                &pinned("1000000000000000200", "2026-10-04T12:00:00Z"),
            )
            .await
            .expect("the new tables are usable");
        // Everything that was there is still there.
        assert_eq!(store.conversations().await.expect("read").len(), 1);
        assert_eq!(store.read_marks().await.expect("read").len(), 1);
        assert_eq!(
            store.dismissals(&channel).await.expect("read"),
            vec![MessageId("1000000000000000150".to_owned())]
        );
        assert_eq!(store.channel_aliases().await.expect("read").len(), 1);
        assert_eq!(store.added_channels().await.expect("read").len(), 1);
        assert_eq!(
            store.noise_exemptions(&channel).await.expect("read").len(),
            1
        );
        assert_eq!(store.hidden_channels().await.expect("read").len(), 1);
        drop(store);
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        assert_eq!(reopened.pins(&channel).await.expect("read").pins.len(), 1);
    }

    /// `#602 history-settings-and-limits`: a channel's own history mode is kept across a restart,
    /// a channel set back to the default has no row, and the purge returns every channel to the
    /// server's setting.
    #[tokio::test]
    async fn history_modes_outlast_a_restart_and_a_purge_clears_them() {
        use crate::store::{HistoryMode, HistoryModeSetting};
        let dir = TempDir::new("sqlite-history-modes");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        let a = ChannelId("C0000000A".to_owned());
        let b = ChannelId("C0000000B".to_owned());
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            assert!(store.history_modes().await.expect("read").is_empty());
            store
                .set_history_mode(&a, Some(HistoryMode::Recent), 10)
                .await
                .expect("set");
            store
                .set_history_mode(&b, Some(HistoryMode::Recent), 11)
                .await
                .expect("set");
            store
                .set_history_mode(&b, Some(HistoryMode::Full), 12)
                .await
                .expect("change");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("reopen");
        assert_eq!(
            store.history_modes().await.expect("read"),
            vec![
                HistoryModeSetting {
                    channel: a.clone(),
                    mode: HistoryMode::Recent,
                    updated_ms: 10
                },
                HistoryModeSetting {
                    channel: b.clone(),
                    mode: HistoryMode::Full,
                    updated_ms: 12
                },
            ]
        );
        store.set_history_mode(&a, None, 13).await.expect("default");
        assert_eq!(store.history_modes().await.expect("read").len(), 1);
        store.purge_everything().await.expect("purge");
        assert!(store.history_modes().await.expect("read").is_empty());
    }

    fn clear_attempt(
        id: &str,
        message_ms: i64,
        result: UpstreamClearResult,
        previous: Option<&str>,
    ) -> UpstreamClearAttempt {
        UpstreamClearAttempt {
            at_ms: message_ms + 5_000,
            message: MessageId(id.to_owned()),
            message_ms,
            result,
            target: Some(format!("target-{message_ms}")),
            previous: previous.map(str::to_owned),
            error: (result == UpstreamClearResult::Failed).then(|| "bridge said no".to_owned()),
        }
    }

    #[tokio::test]
    async fn upstream_clear_arrives_on_an_existing_file_outlasts_a_restart_and_a_purge_turns_it_off(
    ) {
        // `#232 upstream-mark-read`. The file in the wild is a v10 file holding an owner's state.
        let dir = TempDir::new("sqlite-upstream-clear");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..10] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch(
                    "INSERT INTO read_marks VALUES ('1111111111', '1000000000000000100',
                                                    1000000000000000100, 5);
                     INSERT INTO hidden_channels VALUES ('3333333333', 10);",
                )
                .expect("an owner's state");
            connection
                .pragma_update(None, "user_version", 10_i64)
                .expect("stamp old schema");
        }
        let channel = ChannelId("1111111111".to_owned());
        let other = ChannelId("2222222222".to_owned());
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
            assert!(
                store
                    .upstream_clear_settings()
                    .await
                    .expect("read")
                    .is_empty(),
                "an upgraded file must clear nothing upstream that the owner did not ask for"
            );
            assert_eq!(store.read_marks().await.expect("read").len(), 1);
            // An attempt never creates a setting.
            store
                .record_upstream_clear(
                    &other,
                    &clear_attempt(
                        "1000000000000000300",
                        3_000,
                        UpstreamClearResult::Advanced,
                        None,
                    ),
                )
                .await
                .expect("record without a setting");
            let set = store
                .set_upstream_clear_mode(&channel, UpstreamClearMode::DryRun, 100)
                .await
                .expect("dry run");
            assert_eq!(set.mode, UpstreamClearMode::DryRun);
            assert_eq!(set.enabled_at_ms, Some(100));
            store
                .record_upstream_clear(
                    &channel,
                    &clear_attempt(
                        "1000000000000000200",
                        2_000,
                        UpstreamClearResult::DryRun,
                        Some("p0"),
                    ),
                )
                .await
                .expect("dry run attempt");
            let on = store
                .set_upstream_clear_mode(&channel, UpstreamClearMode::On, 200)
                .await
                .expect("on");
            assert_eq!(
                on.enabled_at_ms,
                Some(100),
                "dry run to on is not a fresh enable"
            );
            assert_eq!(on.pushed, None, "a dry run pushed nothing");
            for attempt in [
                clear_attempt(
                    "1000000000000000210",
                    2_100,
                    UpstreamClearResult::Failed,
                    None,
                ),
                clear_attempt(
                    "1000000000000000210",
                    2_100,
                    UpstreamClearResult::Failed,
                    None,
                ),
            ] {
                store
                    .record_upstream_clear(&channel, &attempt)
                    .await
                    .expect("failure");
            }
            store
                .record_upstream_clear(
                    &channel,
                    &clear_attempt(
                        "1000000000000000220",
                        2_200,
                        UpstreamClearResult::Advanced,
                        Some("before-any"),
                    ),
                )
                .await
                .expect("advanced");
            // An older attempt arriving late never moves `pushed` back.
            store
                .record_upstream_clear(
                    &channel,
                    &clear_attempt(
                        "1000000000000000215",
                        2_150,
                        UpstreamClearResult::AlreadyRead,
                        Some("target-2200"),
                    ),
                )
                .await
                .expect("late");
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        let settings = reopened.upstream_clear_settings().await.expect("reload");
        assert_eq!(settings.len(), 1, "{settings:?}");
        let setting = &settings[0];
        assert_eq!(setting.channel, channel);
        assert_eq!(setting.mode, UpstreamClearMode::On);
        assert_eq!(setting.failures, 0, "a success resets the failure count");
        let pushed = setting.pushed.as_ref().expect("pushed");
        assert_eq!(pushed.message, MessageId("1000000000000000220".to_owned()));
        assert_eq!(pushed.message_ms, 2_200);
        assert_eq!(pushed.target.as_deref(), Some("target-2200"));
        assert_eq!(pushed.at_ms, 7_200);
        assert_eq!(setting.previous_cursor.as_deref(), Some("before-any"));
        let last = setting.last.as_ref().expect("last");
        assert_eq!(last.result, UpstreamClearResult::AlreadyRead);
        assert_eq!(last.message, MessageId("1000000000000000215".to_owned()));

        // Off keeps what was pushed, so turning it on again cannot move the cursor back.
        let off = reopened
            .set_upstream_clear_mode(&channel, UpstreamClearMode::Off, 300)
            .await
            .expect("off");
        assert_eq!(off.enabled_at_ms, None);
        assert_eq!(off.pushed.as_ref().map(|p| p.message_ms), Some(2_200));

        reopened.purge_everything().await.expect("purge");
        assert!(
            reopened
                .upstream_clear_settings()
                .await
                .expect("after purge")
                .is_empty(),
            "the purge erases the setting, which leaves every channel off"
        );
        assert_eq!(reopened.hidden_channels().await.expect("read").len(), 1);
    }

    #[tokio::test]
    async fn upstream_clear_failures_count_up_and_a_mode_change_resets_them() {
        let dir = TempDir::new("sqlite-upstream-clear-failures");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        store
            .set_upstream_clear_mode(&channel, UpstreamClearMode::On, 1)
            .await
            .expect("on");
        for _ in 0..3 {
            store
                .record_upstream_clear(
                    &channel,
                    &clear_attempt(
                        "1000000000000000200",
                        2_000,
                        UpstreamClearResult::Failed,
                        None,
                    ),
                )
                .await
                .expect("failure");
        }
        let setting = &store.upstream_clear_settings().await.expect("read")[0];
        assert_eq!(setting.failures, 3);
        assert_eq!(
            setting.last.as_ref().and_then(|last| last.error.as_deref()),
            Some("bridge said no")
        );
        assert_eq!(setting.pushed, None);
        // A skipped message neither counts as a failure nor clears the count.
        store
            .record_upstream_clear(
                &channel,
                &clear_attempt(
                    "1000000000000000201",
                    2_001,
                    UpstreamClearResult::Skipped,
                    None,
                ),
            )
            .await
            .expect("skipped");
        assert_eq!(
            store.upstream_clear_settings().await.expect("read")[0].failures,
            3
        );
        let dry = store
            .set_upstream_clear_mode(&channel, UpstreamClearMode::DryRun, 2)
            .await
            .expect("dry run");
        assert_eq!(dry.failures, 0);
    }

    // --- `#240 reading-bookmark` ---------------------------------------------------------------

    fn mark_at(id: &str, place: BookmarkPlace) -> BookmarkAnchor {
        BookmarkAnchor {
            message_id: MessageId(id.to_owned()),
            place,
            timestamp: "2026-10-12T12:00:00Z".to_owned(),
            thread_id: (place == BookmarkPlace::Above).then(|| "spaces/A/threads/B".to_owned()),
        }
    }

    #[tokio::test]
    async fn a_bookmark_survives_a_restart_and_a_cleared_one_keeps_its_revision_growing() {
        let dir = TempDir::new("sqlite-bookmark-restart");
        let channel = ChannelId("1111111111".to_owned());
        let other = ChannelId("2222222222".to_owned());
        let first;
        {
            let store = store(&dir, Retention::default());
            assert_eq!(
                store.bookmark(&channel).await.expect("read"),
                Bookmark::unset()
            );
            let set = store
                .set_bookmark(
                    &channel,
                    Some(&mark_at("1000000000000000100", BookmarkPlace::Above)),
                    None,
                )
                .await
                .expect("set");
            assert!(set.applied && set.changed);
            first = set.bookmark.revision;
            assert!(first > 0);
        }
        let store = store(&dir, Retention::default());
        let held = store
            .bookmark(&channel)
            .await
            .expect("read after a restart");
        assert_eq!(held.revision, first);
        assert_eq!(
            held.anchor,
            Some(mark_at("1000000000000000100", BookmarkPlace::Above)),
            "the anchor came back changed: its thread or its place was lost"
        );
        assert_eq!(
            store.bookmark(&other).await.expect("read"),
            Bookmark::unset(),
            "one channel's bookmark showed up in another"
        );
        let cleared = store
            .set_bookmark(&channel, None, Some(first))
            .await
            .expect("clear");
        assert!(cleared.applied && cleared.changed);
        assert_eq!(cleared.bookmark.anchor, None);
        assert!(cleared.bookmark.revision > first);
        drop(store);
        let store = super::SqliteStore::open(
            &dir.path().join("state").join("vibe-talk.sqlite3"),
            Retention::default(),
        )
        .expect("reopen");
        assert_eq!(
            store.bookmark(&channel).await.expect("read"),
            cleared.bookmark,
            "a cleared bookmark lost its revision across a restart, so an old page's write would pass"
        );
        let stale = store
            .set_bookmark(
                &channel,
                Some(&mark_at("1000000000000000200", BookmarkPlace::Below)),
                Some(first),
            )
            .await
            .expect("a stale write is an answer, not an error");
        assert!(!stale.applied && !stale.changed);
        assert_eq!(stale.bookmark, cleared.bookmark);
    }

    #[tokio::test]
    async fn the_purge_erases_every_bookmark_and_the_next_revision_starts_past_the_old_ones() {
        let dir = TempDir::new("sqlite-bookmark-purge");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        let set = store
            .set_bookmark(
                &channel,
                Some(&mark_at("1000000000000000100", BookmarkPlace::Above)),
                None,
            )
            .await
            .expect("set");
        store.purge_everything().await.expect("purge");
        assert_eq!(
            store.bookmark(&channel).await.expect("read"),
            Bookmark::unset()
        );
        let again = store
            .set_bookmark(
                &channel,
                Some(&mark_at("1000000000000000100", BookmarkPlace::Above)),
                None,
            )
            .await
            .expect("set again");
        assert!(
            again.bookmark.revision > set.bookmark.revision,
            "a revision was issued twice across a purge"
        );
    }

    #[tokio::test]
    async fn the_bookmark_table_arrives_on_a_file_at_the_previous_schema_with_everything_kept() {
        let dir = TempDir::new("sqlite-bookmark-migrate");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..11] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch(
                    "INSERT INTO read_marks VALUES ('1111111111', '1000000000000000100',
                                                    1000000000000000100, 5);
                     INSERT INTO dismissals VALUES ('1111111111', '1000000000000000100',
                                                    1000000000000000100, 6);",
                )
                .expect("an owner's state");
            connection
                .pragma_update(None, "user_version", 11_i64)
                .expect("stamp old schema");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        let channel = ChannelId("1111111111".to_owned());
        assert_eq!(store.read_marks().await.expect("read").len(), 1);
        assert_eq!(store.dismissals(&channel).await.expect("read").len(), 1);
        assert_eq!(
            store.bookmark(&channel).await.expect("read"),
            Bookmark::unset(),
            "an upgraded file arrived with a bookmark nobody set"
        );
        store
            .set_bookmark(
                &channel,
                Some(&mark_at("1000000000000000100", BookmarkPlace::Above)),
                None,
            )
            .await
            .expect("the new table takes a row");
    }

    #[tokio::test]
    async fn an_anchor_no_provider_could_have_served_is_refused_before_anything_is_written() {
        let dir = TempDir::new("sqlite-bookmark-refuse");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("1111111111".to_owned());
        for (what, broken) in [
            (
                "an empty id",
                BookmarkAnchor {
                    message_id: MessageId(String::new()),
                    ..mark_at("1", BookmarkPlace::Above)
                },
            ),
            (
                "a control character",
                BookmarkAnchor {
                    message_id: MessageId("12\n34".to_owned()),
                    ..mark_at("1", BookmarkPlace::Above)
                },
            ),
            (
                "an oversized timestamp",
                BookmarkAnchor {
                    timestamp: "2".repeat(super::super::MAX_PIN_TIMESTAMP_BYTES + 1),
                    ..mark_at("1", BookmarkPlace::Above)
                },
            ),
            (
                "an empty thread id",
                BookmarkAnchor {
                    thread_id: Some(String::new()),
                    ..mark_at("1", BookmarkPlace::Above)
                },
            ),
        ] {
            let error = store
                .set_bookmark(&channel, Some(&broken), None)
                .await
                .expect_err(what);
            assert_eq!(error.code(), "bad_id", "{what}: {error}");
        }
        assert_eq!(
            store.bookmark(&channel).await.expect("read"),
            Bookmark::unset()
        );
    }

    /// A small deterministic generator, so a property test is the same test on every run and a
    /// failure names the seed and the step that reproduce it.
    struct Steps(u64);

    impl Steps {
        fn next(&mut self) -> u64 {
            // xorshift64*: plenty for choosing operations, and no dependency for it.
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[tokio::test]
    async fn the_bookmark_agrees_with_a_one_slot_model_under_random_writes_and_restarts() {
        // `#240 reading-bookmark`. Property-style: random set, conditional set (with the revision
        // held, and with a stale one) and clear, across two channels, with the store closed and
        // reopened now and then, against the simplest model there is: one optional anchor and one
        // number per channel. The model's rule is written out here rather than borrowed from
        // `decide_bookmark`, so the two have to agree rather than being the same code.
        for seed in [1_u64, 7, 42, 2_026, 99_991] {
            let dir = TempDir::new("sqlite-bookmark-property");
            let path = dir.path().join("state").join("vibe-talk.sqlite3");
            let mut store = SqliteStore::open(&path, Retention::default()).expect("open");
            let channels = [
                ChannelId("1111111111".to_owned()),
                ChannelId("2222222222".to_owned()),
            ];
            let mut model: [(i64, Option<BookmarkAnchor>); 2] = [(0, None), (0, None)];
            let mut steps = Steps(seed);
            for step in 0..300 {
                let which = usize::try_from(steps.below(2)).expect("small");
                let channel = &channels[which];
                let (held_revision, held_anchor) = model[which].clone();
                let anchor = (steps.below(4) != 0).then(|| {
                    mark_at(
                        &format!("10000000000000{:05}", steps.below(6)),
                        if steps.below(3) == 0 {
                            BookmarkPlace::Below
                        } else {
                            BookmarkPlace::Above
                        },
                    )
                });
                let condition = match steps.below(3) {
                    0 => None,
                    1 => Some(held_revision),
                    _ => Some(held_revision - 1 - i64::try_from(steps.below(3)).expect("small")),
                };
                let change = store
                    .set_bookmark(channel, anchor.as_ref(), condition)
                    .await
                    .expect("write");
                let context = format!("seed {seed}, step {step}");
                let refused = condition.is_some_and(|c| c != held_revision);
                assert_eq!(change.applied, !refused, "{context}");
                if refused || anchor == held_anchor {
                    assert!(!change.changed, "{context}: nothing should have changed");
                    assert_eq!(change.bookmark.revision, held_revision, "{context}");
                } else {
                    assert!(change.changed, "{context}");
                    assert!(change.bookmark.revision > held_revision, "{context}");
                    model[which] = (change.bookmark.revision, anchor.clone());
                }
                assert_eq!(change.bookmark.anchor, model[which].1, "{context}");
                if steps.below(25) == 0 {
                    drop(store);
                    store = SqliteStore::open(&path, Retention::default()).expect("reopen");
                }
                for (at, held) in channels.iter().enumerate() {
                    let read = store.bookmark(held).await.expect("read");
                    assert_eq!(
                        (read.revision, read.anchor),
                        model[at].clone(),
                        "{context}: channel {at} disagrees with the model"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn done_marks_agree_with_a_set_model_under_random_batches_and_restarts() {
        // `#240 reading-bookmark` raised one batch to a thousand ids. Property-style: random
        // dismissals and restorations of up to a thousand ids at once, overlapping, across
        // restarts, against a set; each answer's count is how many really changed.
        for seed in [3_u64, 11, 4_096] {
            let dir = TempDir::new("sqlite-dismiss-property");
            let path = dir.path().join("state").join("vibe-talk.sqlite3");
            let mut store = SqliteStore::open(&path, Retention::default()).expect("open");
            let channel = ChannelId("1111111111".to_owned());
            let mut model = std::collections::BTreeSet::new();
            let mut steps = Steps(seed);
            for step in 0..40 {
                let size = if steps.below(5) == 0 {
                    1_000
                } else {
                    1 + steps.below(60)
                };
                let start = steps.below(1_500);
                let ids: Vec<MessageId> = (start..start + size)
                    .map(|n| MessageId(format!("{}", 1_000_000_000_000_000_000_u64 + n)))
                    .collect();
                let context = format!("seed {seed}, step {step}");
                if steps.below(3) == 0 {
                    let expected = ids.iter().filter(|id| model.remove(id.as_str())).count();
                    let removed = store.restore(&channel, &ids).await.expect("restore");
                    assert_eq!(removed, expected as u64, "{context}");
                } else {
                    let expected = ids
                        .iter()
                        .filter(|id| model.insert(id.as_str().to_owned()))
                        .count();
                    let added = store.dismiss(&channel, &ids).await.expect("dismiss");
                    assert_eq!(added, expected as u64, "{context}");
                }
                if steps.below(8) == 0 {
                    drop(store);
                    store = SqliteStore::open(&path, Retention::default()).expect("reopen");
                }
                let held: std::collections::BTreeSet<String> = store
                    .dismissals(&channel)
                    .await
                    .expect("read")
                    .into_iter()
                    .map(|id| id.0)
                    .collect();
                assert_eq!(held, model, "{context}");
            }
        }
    }

    #[test]
    fn a_migration_step_that_fails_leaves_the_file_at_the_version_before_it() {
        // Why `migrate` wraps each step in a transaction with its stamp. Without that, the failure
        // below would leave `half` created under version 1, and every later start would fail on
        // "table half already exists" for a step that never finished.
        let dir = TempDir::new("sqlite-migrate-atomic");
        let connection = Connection::open(dir.path().join("vibe-talk.sqlite3")).expect("open");
        let steps = [
            "CREATE TABLE first (x INTEGER) STRICT;",
            "CREATE TABLE half (x INTEGER) STRICT; CREATE TABLE broken (",
        ];
        let error = migrate_through(&connection, &steps).expect_err("the second step is broken");
        assert!(error.to_string().contains("migration 2 failed"), "{error}");
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("version");
        assert_eq!(version, 1, "the failed step moved the version");
        let tables: Vec<String> = connection
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .expect("prepare")
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(
            tables,
            vec!["first".to_owned()],
            "half of the failed step was kept"
        );
        // ...and once the step is fixed, the same file takes it.
        migrate_through(
            &connection,
            &[steps[0], "CREATE TABLE half (x INTEGER) STRICT;"],
        )
        .expect("the fixed ladder applies");
    }

    #[tokio::test]
    async fn the_voice_send_choice_starts_unmade_survives_a_restart_and_the_purge_unmakes_it() {
        // `#264 voice-send-approval`. Two states the file must keep apart: never chosen (the
        // configured default applies) and chosen — including chosen to ask, which is the default's
        // value but not "never chosen".
        let dir = TempDir::new("sqlite-voice-settings");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            assert_eq!(store.ask_before_send().await.expect("read"), None);
            assert!(!store.set_ask_before_send(false).await.expect("save"));
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        assert_eq!(
            reopened.ask_before_send().await.expect("read back"),
            Some(false),
            "the owner's choice did not survive a restart"
        );
        assert!(reopened.set_ask_before_send(true).await.expect("save"));
        assert_eq!(reopened.ask_before_send().await.expect("read"), Some(true));
        reopened.purge_everything().await.expect("purge");
        assert_eq!(
            reopened.ask_before_send().await.expect("read"),
            None,
            "the purge left a choice behind instead of restoring the configured default"
        );
    }

    #[tokio::test]
    async fn synced_settings_seed_once_overwrite_stamp_and_forget() {
        // `#457 settings-server-side`. The whole contract of the table in one walk: a
        // seed fills a key nobody holds and never moves one somebody does (first
        // writer wins, so a stale device cannot clobber), a set overwrites and is
        // stamped by this server, a forget removes the row (the default's turn), and
        // all of it survives a restart and dies with the purge.
        let dir = TempDir::new("sqlite-client-settings");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        let key = "vibe-talk.voice.combine".to_owned();
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            assert!(store.client_settings().await.expect("read").is_empty());
            let (seeded, seeded_changed) = store
                .apply_client_settings(&[], &[(key.clone(), "0".into())])
                .await
                .expect("seed");
            assert_eq!(
                seeded_changed.len(),
                1,
                "the seed was not the change it made"
            );
            assert_eq!(seeded.len(), 1);
            assert_eq!(seeded[0].value.as_deref(), Some("0"));
            assert!(seeded[0].updated_ms > 0, "the server stamped the seed");
            let (reseeded, reseeded_changed) = store
                .apply_client_settings(&[], &[(key.clone(), "1".into())])
                .await
                .expect("reseed");
            assert!(reseeded_changed.is_empty(), "a seed that lost was a change");
            assert_eq!(
                reseeded[0].value.as_deref(),
                Some("0"),
                "a second device's seed moved a held value"
            );
            assert_eq!(reseeded[0].updated_ms, seeded[0].updated_ms);
            let (set, _) = store
                .apply_client_settings(&[(key.clone(), Some("1".into()))], &[])
                .await
                .expect("set");
            assert_eq!(set[0].value.as_deref(), Some("1"));
            assert!(
                set[0].updated_ms >= seeded[0].updated_ms,
                "a later write carries an older stamp"
            );
            let (_, forgotten) = store
                .apply_client_settings(&[(key.clone(), None)], &[])
                .await
                .expect("forget");
            assert_eq!(forgotten.len(), 1);
            assert_eq!(forgotten[0].value, None);
            assert!(
                forgotten[0].updated_ms > set[0].updated_ms,
                "a forget is not stamped past the value it forgets"
            );
            assert!(
                store.client_settings().await.expect("read").is_empty(),
                "a forgotten key kept its row"
            );
            store
                .apply_client_settings(&[], &[(key.clone(), "0".into())])
                .await
                .expect("seed again");
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        let held = reopened.client_settings().await.expect("read back");
        assert_eq!(held.len(), 1, "the choice did not survive a restart");
        assert_eq!(held[0].value.as_deref(), Some("0"));
        reopened.purge_everything().await.expect("purge");
        assert!(
            reopened.client_settings().await.expect("read").is_empty(),
            "the purge left a synced setting behind"
        );
    }

    #[tokio::test]
    async fn client_settings_answers_from_memory_while_the_connection_is_held() {
        // `#2066 vibe-talk-page-freeze`: the read on the owner's interactive path must
        // never queue behind the one connection. With the connection's lock held by
        // this test, a read that needed it could not finish at all; the held copy
        // answers on its first poll. Condition-based: one poll, no clock.
        use std::future::Future as _;
        use std::task::{Context, Poll};
        let dir = TempDir::new("sqlite-client-settings-held");
        let store = store(&dir, Retention::default());
        let key = "vibe-talk.voice.combine".to_owned();
        store
            .apply_client_settings(&[(key.clone(), Some("1".into()))], &[])
            .await
            .expect("set");
        let held_connection = store
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut read = std::pin::pin!(store.client_settings());
        let waker = std::task::Waker::noop().clone();
        let answered = read.as_mut().poll(&mut Context::from_waker(&waker));
        drop(held_connection);
        let Poll::Ready(Ok(document)) = answered else {
            panic!("the settings read waited on the held connection: {answered:?}");
        };
        assert_eq!(document.len(), 1);
        assert_eq!(document[0].value.as_deref(), Some("1"));
        // A later write replaces the held copy, and the purge empties it with its rows.
        store
            .apply_client_settings(&[(key.clone(), Some("0".into()))], &[])
            .await
            .expect("set again");
        assert_eq!(
            store.client_settings().await.expect("read")[0]
                .value
                .as_deref(),
            Some("0"),
            "the held copy did not follow the write"
        );
        store.purge_everything().await.expect("purge");
        assert!(
            store.client_settings().await.expect("read").is_empty(),
            "the held copy survived the purge"
        );
    }

    #[tokio::test]
    async fn the_client_settings_table_arrives_on_a_file_at_the_previous_schema_empty() {
        // The step found by what it does, like its neighbours: a file one step behind
        // opens with no settings held — every choice still the shipped default's.
        let dir = TempDir::new("sqlite-client-settings-migrate");
        let file = dir.path().join("vibe-talk.sqlite3");
        let at = MIGRATIONS
            .iter()
            .position(|step| step.contains("CREATE TABLE client_settings"))
            .expect("the step exists");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..at] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .pragma_update(None, "user_version", i64::try_from(at).expect("small"))
                .expect("stamp old version");
        }
        let upgraded = SqliteStore::open(&file, Retention::default()).expect("upgrade");
        assert!(
            upgraded.client_settings().await.expect("read").is_empty(),
            "the upgrade invented a choice"
        );
    }

    #[tokio::test]
    async fn the_voice_settings_table_arrives_on_a_file_at_the_previous_schema_unchosen() {
        let dir = TempDir::new("sqlite-voice-settings-migrate");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..12] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch(
                    "INSERT INTO read_marks VALUES ('1111111111', '1000000000000000100',
                                                    1000000000000000100, 5);",
                )
                .expect("an owner's state");
            connection
                .pragma_update(None, "user_version", 12_i64)
                .expect("stamp old schema");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        assert_eq!(store.read_marks().await.expect("read").len(), 1);
        assert_eq!(
            store.ask_before_send().await.expect("read"),
            None,
            "an upgraded file arrived with a choice nobody made"
        );
        assert!(!store.set_ask_before_send(false).await.expect("save"));
    }

    fn edited(text: &str, from_version: u32) -> OwnerPrompt {
        OwnerPrompt {
            instructions: "Call me Sam.\nBe brief.".to_owned(),
            system_prompt: Some(EditedPrompt {
                text: text.to_owned(),
                from_version,
            }),
        }
    }

    #[tokio::test]
    async fn the_owners_prompt_starts_unsaved_survives_a_restart_and_the_purge_forgets_it() {
        // `#272 voice-agent-instructions`. Never saved (the shipped prompt) and saved are two
        // states; so are an edited base and none, and the version an edit was made from is kept
        // with it.
        let dir = TempDir::new("sqlite-voice-prompt");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            assert_eq!(store.owner_prompt().await.expect("read"), None);
            let saved = store
                .set_owner_prompt(&edited("You read me the chat.", 8))
                .await
                .expect("save");
            assert_eq!(saved, edited("You read me the chat.", 8));
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        assert_eq!(
            reopened.owner_prompt().await.expect("read back"),
            Some(edited("You read me the chat.", 8)),
            "the owner's words did not survive a restart"
        );
        // Back to the shipped base, keeping his instructions: the edit and its version both go.
        let shipped_base = OwnerPrompt {
            instructions: "Be brief.".to_owned(),
            system_prompt: None,
        };
        reopened
            .set_owner_prompt(&shipped_base)
            .await
            .expect("save");
        assert_eq!(
            reopened.owner_prompt().await.expect("read"),
            Some(shipped_base)
        );
        reopened.purge_everything().await.expect("purge");
        assert_eq!(
            reopened.owner_prompt().await.expect("read"),
            None,
            "the purge left the owner's words behind instead of the shipped prompt"
        );
    }

    #[tokio::test]
    async fn the_voice_prompt_table_arrives_on_a_file_at_the_previous_schema_unsaved() {
        // Found by what it does rather than by its index, so a step landed meanwhile can go before
        // it without this test numbering the ladder.
        let at = MIGRATIONS
            .iter()
            .position(|step| step.contains("CREATE TABLE voice_prompt"))
            .expect("the voice_prompt step");
        let dir = TempDir::new("sqlite-voice-prompt-migrate");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..at] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch("INSERT INTO voice_settings VALUES (1, 0, 5);")
                .expect("an owner's choice");
            connection
                .pragma_update(None, "user_version", i64::try_from(at).expect("small"))
                .expect("stamp old schema");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        assert_eq!(
            store.ask_before_send().await.expect("read"),
            Some(false),
            "the upgrade lost the send choice"
        );
        assert_eq!(
            store.owner_prompt().await.expect("read"),
            None,
            "an upgraded file arrived with instructions nobody wrote"
        );
        store
            .set_owner_prompt(&edited("Be brief.", PROMPT_VERSION_FOR_TEST))
            .await
            .expect("save");
    }

    /// Any version will do for a stored edit; this one reads as the build's own.
    const PROMPT_VERSION_FOR_TEST: u32 = crate::voice_agent::PROMPT_VERSION;

    #[test]
    fn the_voice_prompt_table_refuses_an_edit_without_its_version() {
        let connection = Connection::open_in_memory().expect("open");
        migrate(&connection).expect("schema");
        for (text, from) in [("'mine'", "NULL"), ("NULL", "8")] {
            assert!(
                connection
                    .execute_batch(&format!(
                        "INSERT INTO voice_prompt VALUES (1, '', {text}, {from}, 5);"
                    ))
                    .is_err(),
                "an edit and its version must be present together ({text}, {from})"
            );
        }
    }

    // --- #303 voice-post-prefix ----------------------------------------------------------------

    #[tokio::test]
    async fn the_post_tag_starts_unset_keeps_an_empty_choice_apart_and_the_purge_forgets_it() {
        // Never set (the shipped default) and set to nothing (tagging off) are two states, and both
        // survive a restart.
        let dir = TempDir::new("sqlite-post-prefix");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            assert_eq!(store.post_prefix().await.expect("read"), None);
            assert_eq!(
                store.set_post_prefix(Some("")).await.expect("save"),
                Some(String::new())
            );
        }
        let reopened = SqliteStore::open(&file, Retention::default()).expect("reopen");
        assert_eq!(
            reopened.post_prefix().await.expect("read back"),
            Some(String::new()),
            "an empty tag did not survive a restart as a choice"
        );
        reopened
            .set_post_prefix(Some("[voice] "))
            .await
            .expect("save");
        assert_eq!(
            reopened.post_prefix().await.expect("read"),
            Some("[voice] ".to_owned()),
            "the trailing space was not kept"
        );
        // Reset: back to no row, which is the default.
        assert_eq!(reopened.set_post_prefix(None).await.expect("reset"), None);
        assert_eq!(reopened.post_prefix().await.expect("read"), None);
        reopened.set_post_prefix(Some("")).await.expect("save");
        reopened.purge_everything().await.expect("purge");
        assert_eq!(
            reopened.post_prefix().await.expect("read"),
            None,
            "the purge left the owner's tag behind instead of the default"
        );
    }

    #[tokio::test]
    async fn the_post_tag_table_arrives_on_a_file_at_the_previous_schema_unset() {
        // Found by what it does rather than by its index, so a step landed meanwhile can go before
        // it without this test numbering the ladder.
        let at = MIGRATIONS
            .iter()
            .position(|step| step.contains("CREATE TABLE voice_post_prefix"))
            .expect("the voice_post_prefix step");
        let dir = TempDir::new("sqlite-post-prefix-migrate");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..at] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch("INSERT INTO voice_prompt VALUES (1, 'Be brief.', NULL, NULL, 5);")
                .expect("the owner's instructions");
            connection
                .pragma_update(None, "user_version", i64::try_from(at).expect("small"))
                .expect("stamp old schema");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        assert_eq!(
            store
                .owner_prompt()
                .await
                .expect("read")
                .map(|p| p.instructions),
            Some("Be brief.".to_owned()),
            "the upgrade lost the owner's instructions"
        );
        assert_eq!(
            store.post_prefix().await.expect("read"),
            None,
            "an upgraded file arrived with a tag nobody chose"
        );
        store.set_post_prefix(Some("")).await.expect("save");
    }

    #[test]
    fn the_post_tag_table_holds_one_row() {
        let connection = Connection::open_in_memory().expect("open");
        migrate(&connection).expect("schema");
        connection
            .execute_batch("INSERT INTO voice_post_prefix VALUES (1, '', 5);")
            .expect("the one row");
        assert!(
            connection
                .execute_batch("INSERT INTO voice_post_prefix VALUES (2, 'x', 5);")
                .is_err(),
            "a second tag row was accepted"
        );
    }

    // --- #208 persistent-cache, milestone summary-keep ---------------------------------------

    /// Where the `cut_at` step sits in the ladder, found by what it does rather than by its index,
    /// so a step landed before it moves nothing here.
    fn cut_at_step() -> usize {
        MIGRATIONS
            .iter()
            .position(|step| step.contains("ADD COLUMN cut_at"))
            .expect("the cut_at step is in the ladder")
    }

    /// Every summary row as `(version, channel, message, summary, cut_at)`, in a stable order.
    fn summary_table(store: &SqliteStore) -> Vec<(String, String, String, String, Option<i64>)> {
        let guard = store
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut statement = guard
            .prepare(
                "SELECT version, channel_id, message_id, summary, cut_at FROM summaries
                 ORDER BY version, channel_id, message_id",
            )
            .expect("prepare");
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .expect("query");
        rows.collect::<Result<_, _>>().expect("rows")
    }

    #[tokio::test]
    async fn the_first_start_re_keys_the_previous_versions_rows_and_marks_the_cut_ones() {
        // A file at the schema before `cut_at`, holding what a deployment really holds: whole
        // summaries, summaries cut with "…", thread sentences (JSON) cut and not, thread names, and
        // rows of an older version that no longer applies.
        let dir = TempDir::new("sqlite-summary-rekey");
        let file = dir.path().join("vibe-talk.sqlite3");
        let previous = "v1-elevenlabs-agent-w3-c160-75ba8b1506ab0af4";
        let older = "v1-elevenlabs-agent-w3-c160-0000000000000000";
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..cut_at_step()] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            let row = |version: &str, message: &str, summary: &str| {
                connection
                    .execute(
                        "INSERT INTO summaries
                         VALUES (?1, '1111111111', ?2, '0000000000000007', ?3, 5)",
                        [version, message, summary],
                    )
                    .expect("a row");
            };
            row(previous, "1000000000000000100", "A whole answer.");
            row(previous, "1000000000000000101", "An answer cut at the cap…");
            row(
                previous,
                "thread-sentence:spaces/A/threads/one",
                r#"{"summary":"A sentence cut at the cap…","at":4}"#,
            );
            row(
                previous,
                "thread-sentence:spaces/A/threads/two",
                r#"{"summary":"A whole sentence.","at":2}"#,
            );
            row(
                KEPT_VERSION_FOR_TESTS,
                "thread-name:spaces/A/threads/one",
                r#"{"name":"runner-wedged","touched":1}"#,
            );
            row(
                older,
                "1000000000000000102",
                "Under a wording that no longer applies.",
            );
            connection
                .pragma_update(
                    None,
                    "user_version",
                    i64::try_from(cut_at_step()).expect("small"),
                )
                .expect("stamp old schema");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        assert!(
            summary_table(&store).iter().all(|row| row.4.is_none()),
            "the new column reads whole until the re-key says otherwise"
        );

        let current = "v2-elevenlabs-agent-w3-c160-1111111111111111";
        assert_eq!(
            store
                .rekey_summaries(previous, current, 640)
                .await
                .expect("re-key"),
            4,
            "every row of the previous version moves"
        );
        assert_eq!(
            store.forget_summaries_except(current).await.expect("sweep"),
            1,
            "only the row of the older wording is swept"
        );
        let cut_of = |message: &str| {
            summary_table(&store)
                .into_iter()
                .find(|row| row.2 == message)
                .unwrap_or_else(|| panic!("{message} is gone"))
        };
        assert_eq!(cut_of("1000000000000000100").0, current);
        assert_eq!(
            cut_of("1000000000000000100").4,
            None,
            "a whole answer is whole"
        );
        assert_eq!(
            cut_of("1000000000000000101").4,
            Some(640),
            "a cut answer says where"
        );
        assert_eq!(cut_of("thread-sentence:spaces/A/threads/one").4, Some(640));
        assert_eq!(cut_of("thread-sentence:spaces/A/threads/two").4, None);
        let name = cut_of("thread-name:spaces/A/threads/one");
        assert_eq!(
            name.0, KEPT_VERSION_FOR_TESTS,
            "a thread name is not re-keyed"
        );
        assert_eq!(name.4, None);
        assert_eq!(summary_rows(&store), 5);
        // The text itself is untouched, and reachable under the new version.
        let hit = store
            .cached_summary(&SummaryKey {
                channel: ChannelId("1111111111".to_owned()),
                message: MessageId("1000000000000000101".to_owned()),
                content_hash: 7,
                version: current.to_owned(),
            })
            .await
            .expect("read")
            .expect("re-keyed");
        assert_eq!(hit.text, "An answer cut at the cap…");
        assert_eq!(hit.cut_at, Some(640));
        assert_eq!(hit.made_at_ms, 5, "the age is kept, not restarted");

        // Every later start finds nothing to move and nothing to sweep.
        assert_eq!(
            store
                .rekey_summaries(previous, current, 640)
                .await
                .expect("re-key"),
            0
        );
        assert_eq!(
            store.forget_summaries_except(current).await.expect("sweep"),
            0
        );
        assert_eq!(summary_rows(&store), 5);
    }

    #[tokio::test]
    async fn a_file_past_the_voice_settings_step_takes_the_cut_at_step_with_the_choice_kept() {
        // `#264 voice-send-approval` and `#208 persistent-cache` each wrote a step after the
        // bookmarks; the voice-settings one landed first, so the `cut_at` one follows it. A file a
        // deployment already moved past the voice-settings step must take the `cut_at` step and
        // keep the owner's choice, and a fresh file must arrive with both.
        let voice_step = MIGRATIONS
            .iter()
            .position(|step| step.contains("CREATE TABLE voice_settings"))
            .expect("the voice settings step is in the ladder");
        assert!(
            voice_step < cut_at_step(),
            "the cut_at step must follow the voice settings step a deployment may already hold"
        );

        let dir = TempDir::new("sqlite-voice-then-cut-at");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..cut_at_step()] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch(
                    "INSERT INTO voice_settings VALUES (1, 0, 5);
                     INSERT INTO summaries
                     VALUES ('v1-old', '1111111111', '1000000000000000100', '0000000000000007',
                             'A whole answer.', 5);",
                )
                .expect("an owner's choice and a summary");
            connection
                .pragma_update(
                    None,
                    "user_version",
                    i64::try_from(cut_at_step()).expect("small"),
                )
                .expect("stamp old schema");
        }
        let upgraded = SqliteStore::open(&file, Retention::default()).expect("migrate");
        assert_eq!(
            upgraded.ask_before_send().await.expect("read"),
            Some(false),
            "the cut_at step lost the owner's choice"
        );
        assert_eq!(
            summary_table(&upgraded),
            vec![(
                "v1-old".to_owned(),
                "1111111111".to_owned(),
                "1000000000000000100".to_owned(),
                "A whole answer.".to_owned(),
                None,
            )],
            "a summary filed before the step reads whole"
        );
        {
            let guard = upgraded
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let version: i64 = guard
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("version");
            assert_eq!(version, i64::try_from(MIGRATIONS.len()).expect("small"));
        }

        let fresh_dir = TempDir::new("sqlite-voice-and-cut-at-fresh");
        let fresh = store(&fresh_dir, Retention::default());
        assert_eq!(fresh.ask_before_send().await.expect("read"), None);
        assert!(!fresh.set_ask_before_send(false).await.expect("save"));
        let key = summary_key("1000000000000000100", 7);
        fresh
            .cache_summary(&key, "An answer cut…", Some(640))
            .await
            .expect("file");
        let hit = fresh
            .cached_summary(&key)
            .await
            .expect("read")
            .expect("filed");
        assert_eq!(hit.cut_at, Some(640));
        assert_eq!(fresh.ask_before_send().await.expect("read"), Some(false));
    }

    const KEPT_VERSION_FOR_TESTS: &str = super::super::KEPT_VERSION;

    #[tokio::test]
    async fn a_row_already_filed_under_the_new_version_wins_over_the_old_one() {
        let dir = TempDir::new("sqlite-summary-rekey-collide");
        let store = store(&dir, Retention::default());
        let old = SummaryKey {
            version: "v1-old".to_owned(),
            ..summary_key("1000000000000000100", 7)
        };
        let new = SummaryKey {
            version: "v2-new".to_owned(),
            ..old.clone()
        };
        store.cache_summary(&old, "old…", None).await.expect("file");
        store.cache_summary(&new, "new", None).await.expect("file");
        assert_eq!(
            store
                .rekey_summaries("v1-old", "v2-new", 640)
                .await
                .expect("re-key"),
            0
        );
        assert_eq!(summary_rows(&store), 1);
        let hit = store
            .cached_summary(&new)
            .await
            .expect("read")
            .expect("kept");
        assert_eq!((hit.text.as_str(), hit.cut_at), ("new", None));
    }

    /// Age one row by hand.
    fn age(store: &SqliteStore, message: &str, made_at_ms: i64) {
        let guard = store
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .execute(
                "UPDATE summaries SET made_at_ms = ?1 WHERE message_id = ?2",
                rusqlite::params![made_at_ms, message],
            )
            .expect("age it");
    }

    #[tokio::test]
    async fn keeping_a_summary_alive_rewrites_only_one_more_than_a_day_old() {
        let dir = TempDir::new("sqlite-summary-touch");
        let store = store(&dir, Retention::default());
        let fresh = summary_key("1000000000000000100", 1);
        let stale = summary_key("1000000000000000101", 2);
        store
            .cache_summary(&fresh, "fresh", None)
            .await
            .expect("file");
        store
            .cache_summary(&stale, "stale", None)
            .await
            .expect("file");
        let hour_ago = now_ms() - 3_600_000;
        let two_days_ago = now_ms() - 2 * 86_400_000;
        age(&store, "1000000000000000100", hour_ago);
        age(&store, "1000000000000000101", two_days_ago);

        assert!(!store.touch_summary(&fresh).await.expect("touch"));
        assert!(store.touch_summary(&stale).await.expect("touch"));
        let made = |key: &SummaryKey| {
            let store = &store;
            let key = key.clone();
            async move {
                store
                    .cached_summary(&key)
                    .await
                    .expect("read")
                    .expect("there")
                    .made_at_ms
            }
        };
        assert_eq!(
            made(&fresh).await,
            hour_ago,
            "a row used within the day is not rewritten"
        );
        assert!(
            made(&stale).await > now_ms() - 60_000,
            "an old row in use is kept alive"
        );
        assert!(
            !store
                .touch_summary(&summary_key("1000000000000000199", 3))
                .await
                .expect("touch"),
            "nothing is written for a key with no entry"
        );
        assert_eq!(summary_rows(&store), 2);
    }

    #[tokio::test]
    async fn the_summary_age_limit_is_its_own_setting_and_counts_from_the_last_use() {
        let dir = TempDir::new("sqlite-summary-retain");
        let store = store(
            &dir,
            Retention {
                retain_days: 365,
                summary_retain_days: 2,
                ..Retention::default()
            },
        );
        let used = summary_key("1000000000000000100", 1);
        let unused = summary_key("1000000000000000101", 2);
        store
            .cache_summary(&used, "used", None)
            .await
            .expect("file");
        store
            .cache_summary(&unused, "unused", None)
            .await
            .expect("file");
        let three_days_ago = now_ms() - 3 * 86_400_000;
        age(&store, "1000000000000000100", three_days_ago);
        age(&store, "1000000000000000101", three_days_ago);
        // A write-scope hit keeps the used one alive; the next write prunes the other.
        assert!(store.touch_summary(&used).await.expect("touch"));
        store
            .cache_summary(&summary_key("1000000000000000102", 3), "new", None)
            .await
            .expect("file");
        assert!(store.cached_summary(&used).await.expect("read").is_some());
        assert_eq!(
            store.cached_summary(&unused).await.expect("read"),
            None,
            "past summary_retain_days, though well within retain_days"
        );
    }

    #[tokio::test]
    async fn taking_a_channel_off_the_list_forgets_its_summaries_and_keeps_its_thread_names() {
        let dir = TempDir::new("sqlite-summary-forget-channel");
        let store = store(&dir, Retention::default());
        let elsewhere = SummaryKey {
            channel: ChannelId("2222222222".to_owned()),
            ..summary_key("1000000000000000100", 1)
        };
        let name = SummaryKey {
            version: KEPT_VERSION_FOR_TESTS.to_owned(),
            ..summary_key("thread-name:t", 0)
        };
        let sentence = summary_key("thread-sentence:t", 0);
        let older = SummaryKey {
            version: "an-older-version".to_owned(),
            ..summary_key("1000000000000000101", 2)
        };
        for key in [
            &summary_key("1000000000000000100", 1),
            &sentence,
            &older,
            &name,
            &elsewhere,
        ] {
            store.cache_summary(key, "text", None).await.expect("file");
        }
        assert_eq!(
            store
                .forget_channel_summaries(&ChannelId("1111111111".to_owned()))
                .await
                .expect("forget"),
            3,
            "the summary, the sentence and the row of an older version"
        );
        assert!(
            store.cached_summary(&name).await.expect("read").is_some(),
            "the name is kept"
        );
        assert!(
            store
                .cached_summary(&elsewhere)
                .await
                .expect("read")
                .is_some(),
            "another channel is untouched"
        );
        assert_eq!(summary_rows(&store), 2);
    }

    #[tokio::test]
    async fn the_purge_leaves_no_copy_of_a_summary_in_the_file() {
        // `secure_delete`: what is deleted is overwritten, not left in a free page for anyone who
        // reads the file. THE CONTROL first: the same steps on a connection with it turned off
        // leave the text in the file, so the assertion after it can fail.
        let unique = "a-summary-nobody-else-would-write-7f3a9c";
        for secure in [false, true] {
            let dir = TempDir::new("sqlite-secure-delete");
            let file = dir.path().join("vibe-talk.sqlite3");
            let store = SqliteStore::open(&file, Retention::default()).expect("open");
            if !secure {
                store
                    .connection
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pragma_update(None, "secure_delete", "OFF")
                    .expect("turn it off");
            }
            store
                .cache_summary(&summary_key("1000000000000000100", 1), unique, None)
                .await
                .expect("file");
            store.purge_everything().await.expect("purge");
            drop(store);
            let bytes = std::fs::read(&file).expect("read the file");
            let present = bytes
                .windows(unique.len())
                .any(|window| window == unique.as_bytes());
            assert_eq!(
                present,
                !secure,
                "secure_delete {secure}: the purged summary is {} the file",
                if present { "still in" } else { "absent from" }
            );
        }
    }

    #[tokio::test]
    async fn the_fake_store_agrees_with_the_real_one_on_the_summary_methods() {
        // One script, both stores, the same answers: a test that passes against the fake must mean
        // the same thing against the file a deployment runs.
        async fn script(store: &dyn StateStore) -> Vec<String> {
            let mut said = Vec::new();
            let key = |message: &str, version: &str| SummaryKey {
                version: version.to_owned(),
                ..summary_key(message, 7)
            };
            let sentence = r#"{"summary":"cut…","at":1}"#;
            for (message, version, text) in [
                ("1000000000000000100", "v1", "whole"),
                ("1000000000000000101", "v1", "cut…"),
                ("thread-sentence:t", "v1", sentence),
                ("thread-name:t", KEPT_VERSION_FOR_TESTS, "{}"),
                ("1000000000000000102", "v0", "older"),
            ] {
                store
                    .cache_summary(&key(message, version), text, None)
                    .await
                    .expect("file");
            }
            said.push(format!(
                "{:?}",
                store.rekey_summaries("v1", "v2", 640).await
            ));
            said.push(format!(
                "{:?}",
                store.rekey_summaries("v1", "v2", 640).await
            ));
            said.push(format!("{:?}", store.forget_summaries_except("v2").await));
            for (message, version) in [
                ("1000000000000000100", "v2"),
                ("1000000000000000101", "v2"),
                ("thread-sentence:t", "v2"),
                ("thread-name:t", KEPT_VERSION_FOR_TESTS),
                ("1000000000000000100", "v1"),
            ] {
                let hit = store
                    .cached_summary(&key(message, version))
                    .await
                    .expect("read");
                said.push(format!(
                    "{message} {version} {:?}",
                    hit.map(|h| (h.text, h.cut_at))
                ));
            }
            // `#3510`: the filed-name preload's read, instants aside.
            said.push(format!(
                "{:?}",
                store
                    .summaries_with_prefix(KEPT_VERSION_FOR_TESTS, "thread-name:", 10)
                    .await
                    .map(|held| held
                        .into_iter()
                        .map(|(key, hit)| (key, hit.text, hit.cut_at))
                        .collect::<Vec<_>>())
            ));
            said.push(format!(
                "{:?}",
                store.touch_summary(&key("1000000000000000100", "v2")).await
            ));
            said.push(format!(
                "{:?}",
                store
                    .forget_channel_summaries(&ChannelId("1111111111".to_owned()))
                    .await
            ));
            said.push(format!(
                "{:?}",
                store
                    .cached_summary(&key("thread-name:t", KEPT_VERSION_FOR_TESTS))
                    .await
                    .map(|hit| hit.map(|h| h.text))
            ));
            said
        }
        let dir = TempDir::new("sqlite-summary-parity");
        let real = store(&dir, Retention::default());
        let fake = crate::store::fake::FakeStore::new();
        assert_eq!(script(&real).await, script(&fake).await);
        // And the store with nothing configured refuses every one of them by name.
        let disabled = crate::store::disabled::DisabledStore;
        let key = summary_key("1000000000000000100", 7);
        assert!(matches!(
            disabled.touch_summary(&key).await,
            Err(StoreError::Unavailable(_))
        ));
        assert!(matches!(
            disabled.rekey_summaries("v1", "v2", 640).await,
            Err(StoreError::Unavailable(_))
        ));
        assert!(matches!(
            disabled
                .summaries_with_prefix(KEPT_VERSION_FOR_TESTS, "thread-name:", 10)
                .await,
            Err(StoreError::Unavailable(_))
        ));
        assert!(matches!(
            disabled
                .forget_channel_summaries(&ChannelId("1111111111".to_owned()))
                .await,
            Err(StoreError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn the_stores_agree_on_forgetting_one_messages_summaries_but_the_live_text() {
        // One script, every store. The message edited is `...100`: under the current version it
        // has a summary of its old text and one of its new; under an older version, one of the old.
        // Another message, another channel, and a thread sentence and name sit beside it.
        async fn script(store: &dyn StateStore) -> Vec<String> {
            let channel = ChannelId("1111111111".to_owned());
            let edited = MessageId("1000000000000000100".to_owned());
            let deleted = MessageId("1000000000000000101".to_owned());
            let keys = [
                summary_key("1000000000000000100", 1),
                summary_key("1000000000000000100", 2),
                SummaryKey {
                    version: "older".to_owned(),
                    ..summary_key("1000000000000000100", 1)
                },
                summary_key("1000000000000000101", 1),
                summary_key("1000000000000000101", 3),
                SummaryKey {
                    channel: ChannelId("2222222222".to_owned()),
                    ..summary_key("1000000000000000100", 1)
                },
                summary_key("thread-sentence:1000000000000000100", 0),
                SummaryKey {
                    version: KEPT_VERSION_FOR_TESTS.to_owned(),
                    ..summary_key("thread-name:1000000000000000100", 0)
                },
            ];
            for key in &keys {
                store.cache_summary(key, "text", None).await.expect("file");
            }
            let mut said = vec![
                // Edited to the text whose hash is 2: the summary of 1 goes.
                format!(
                    "{:?}",
                    store
                        .forget_summaries_for("current", &channel, &edited, Some(2))
                        .await
                ),
                // Again: nothing left to forget.
                format!(
                    "{:?}",
                    store
                        .forget_summaries_for("current", &channel, &edited, Some(2))
                        .await
                ),
                // Deleted: every summary of it under the version goes.
                format!(
                    "{:?}",
                    store
                        .forget_summaries_for("current", &channel, &deleted, None)
                        .await
                ),
                // A message nothing was filed for.
                format!(
                    "{:?}",
                    store
                        .forget_summaries_for(
                            "current",
                            &channel,
                            &MessageId("1000000000000000999".to_owned()),
                            None
                        )
                        .await
                ),
            ];
            for key in &keys {
                let kept = store.cached_summary(key).await.expect("read").is_some();
                said.push(format!(
                    "{} {} {} {:x} {kept}",
                    key.version,
                    key.channel.as_str(),
                    key.message.as_str(),
                    key.content_hash
                ));
            }
            said
        }
        let dir = TempDir::new("sqlite-summary-forget-one");
        let real = script(&store(&dir, Retention::default())).await;
        assert_eq!(
            real,
            [
                "Ok(1)",
                "Ok(0)",
                "Ok(2)",
                "Ok(0)",
                "current 1111111111 1000000000000000100 1 false",
                "current 1111111111 1000000000000000100 2 true",
                "older 1111111111 1000000000000000100 1 true",
                "current 1111111111 1000000000000000101 1 false",
                "current 1111111111 1000000000000000101 3 false",
                "current 2222222222 1000000000000000100 1 true",
                "current 1111111111 thread-sentence:1000000000000000100 0 true",
                "kept 1111111111 thread-name:1000000000000000100 0 true",
            ]
        );
        assert_eq!(
            real,
            script(&crate::store::fake::FakeStore::new()).await,
            "the fake answers as the real store does"
        );
        assert!(matches!(
            crate::store::disabled::DisabledStore
                .forget_summaries_for(
                    "current",
                    &ChannelId("1111111111".to_owned()),
                    &MessageId("1000000000000000100".to_owned()),
                    None
                )
                .await,
            Err(StoreError::Unavailable(_))
        ));
    }

    // --- #270 voice-transcript-markers ---------------------------------------------------------

    use super::super::{NotSentWhy, Recap, RecapNone, StartRecord, TurnDetail};

    /// A row the voice page records about its own conversation, as the server would store it.
    fn marker(detail: TurnDetail) -> Turn {
        Turn::record(Speaker::Marker, "", Some(detail))
    }

    fn sent(serial: u64, text: &str) -> Turn {
        let mut record = super::super::tests::sent_record(serial);
        record.text_chars = u32::try_from(text.chars().count()).expect("short");
        Turn::record(
            Speaker::Sent,
            text,
            Some(TurnDetail::Sent(Box::new(record))),
        )
    }

    fn start(why: RecapNone) -> TurnDetail {
        TurnDetail::ConversationStart(StartRecord {
            recap: Recap::NotSent { why, dropped: 0 },
            previous_end: None,
        })
    }

    #[tokio::test]
    async fn the_detail_step_arrives_on_a_file_at_the_previous_schema_with_every_turn_ordinary() {
        let at = MIGRATIONS
            .iter()
            .position(|step| step.contains("ADD COLUMN detail"))
            .expect("the detail step");
        let dir = TempDir::new("sqlite-detail-migrate");
        let file = dir.path().join("vibe-talk.sqlite3");
        {
            let connection = Connection::open(&file).expect("open old database");
            for migration in &MIGRATIONS[..at] {
                connection
                    .execute_batch(migration)
                    .expect("apply old schema");
            }
            connection
                .execute_batch(
                    "INSERT INTO conversations VALUES ('conv', 1, 2, 'what happened?');
                     INSERT INTO turns VALUES ('conv', 1, 'you', 'what happened?', 1);
                     INSERT INTO turns VALUES ('conv', 2, 'agent', 'the runner stalled', 2);",
                )
                .expect("a conversation");
            connection
                .pragma_update(None, "user_version", i64::try_from(at).expect("small"))
                .expect("stamp old schema");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("migrate");
        let turns = store.turns(&id("conv")).await.expect("turns");
        assert_eq!(turns.len(), 2, "the upgrade lost a turn");
        assert!(turns.iter().all(|turn| turn.detail.is_none()));
        store
            .append_turn(&id("conv"), &sent(3, "ship it"))
            .await
            .expect("a record row on the upgraded file");
        assert_eq!(
            store.turns(&id("conv")).await.expect("turns")[2].detail,
            sent(3, "ship it").detail
        );
    }

    /// The same script against any store, so the real one and the fake can be held to one answer.
    async fn record_script(store: &dyn StateStore) -> Vec<String> {
        let mut said = Vec::new();
        let rows = [
            marker(start(RecapNone::Unsupported)),
            Turn::now(Speaker::Agent, "To lead team: ship it. Send it?"),
            Turn::record(Speaker::You, "yes", Some(TurnDetail::Answer { serial: 7 })),
            Turn::now(Speaker::Agent, "One moment."),
            sent(7, "ship it"),
            marker(TurnDetail::NotSent {
                why: NotSentWhy::Lapsed,
                serial: 8,
            }),
            Turn::now(Speaker::Note, "the call ended"),
        ];
        for row in &rows {
            store.append_turn(&id("conv"), row).await.expect("append");
        }
        // Round trip: everything as written, detail included.
        let back = store.turns(&id("conv")).await.expect("turns");
        said.push(format!("{back:?}").replace(char::is_numeric, "#"));
        for (stored, written) in back.iter().zip(&rows) {
            assert_eq!(stored.speaker, written.speaker);
            assert_eq!(stored.text, written.text);
            assert_eq!(stored.detail, written.detail, "{:?}", written.speaker);
        }
        // The preview is the first thing said, never the marker that opened the conversation.
        let listed = store.conversations().await.expect("list");
        said.push(listed[0].preview.clone());
        assert_eq!(listed[0].preview, "To lead team: ship it. Send it?");
        assert_eq!(
            listed[0].turns, 7,
            "record rows are turns, and count as turns"
        );

        // Without records: one row at a time, so every page boundary is crossed, and no row is
        // a record or carries a detail.
        let mut walked = Vec::new();
        let mut cursor = None;
        loop {
            let page = store
                .transcript(1, cursor.as_ref(), false)
                .await
                .expect("page");
            for entry in &page.turns {
                assert!(!entry.turn.speaker.is_record(), "{entry:?}");
                assert_eq!(entry.turn.detail, None, "a detail reached an old page");
                walked.push(entry.turn.text.clone());
            }
            if !page.has_more {
                break;
            }
            cursor = page.next;
        }
        assert_eq!(
            walked,
            [
                "the call ended",
                "One moment.",
                "yes",
                "To lead team: ship it. Send it?"
            ],
            "the walk without records lost or reordered a turn"
        );
        said.push(walked.join("|"));
        // With records: all seven, details whole.
        let page = store.transcript(50, None, true).await.expect("page");
        assert_eq!(page.turns.len(), 7);
        assert_eq!(page.turns[2].turn.detail, rows[4].detail);
        said.push(format!("{}", page.turns.len()));

        // Forgetting the conversation takes its record rows with it.
        store
            .forget_conversation(&id("conv"))
            .await
            .expect("forget");
        assert!(store
            .transcript(50, None, true)
            .await
            .expect("page")
            .turns
            .is_empty());
        store
            .append_turn(&id("again"), &marker(start(RecapNone::Off)))
            .await
            .expect("append");
        let listed = store.conversations().await.expect("list");
        assert_eq!(listed[0].preview, "", "a marker became the preview");
        store.purge_everything().await.expect("purge");
        assert!(store
            .transcript(50, None, true)
            .await
            .expect("page")
            .turns
            .is_empty());
        said
    }

    /// The first page of a walk without records, when the newest rows ARE records: the read must
    /// leave them out itself, not hand back a page of them.
    async fn newest_rows_are_records(store: &dyn StateStore) -> Vec<String> {
        for row in [
            Turn::now(Speaker::You, "ship it"),
            sent(7, "ship it"),
            marker(TurnDetail::NotSent {
                why: NotSentWhy::Withdrawn,
                serial: 8,
            }),
        ] {
            store.append_turn(&id("conv"), &row).await.expect("append");
        }
        let first = store.transcript(1, None, false).await.expect("page");
        let all = store.transcript(10, None, false).await.expect("page");
        for page in [&first, &all] {
            for entry in &page.turns {
                assert!(!entry.turn.speaker.is_record(), "{entry:?}");
                assert_eq!(entry.turn.detail, None);
            }
        }
        assert!(
            !first.has_more,
            "a page of one spoken turn says more is held"
        );
        all.turns
            .iter()
            .map(|entry| entry.turn.text.clone())
            .chain(first.turns.iter().map(|entry| entry.turn.text.clone()))
            .collect()
    }

    #[tokio::test]
    async fn a_walk_without_records_leaves_them_out_even_when_they_are_the_newest_rows() {
        let dir = TempDir::new("sqlite-newest-records");
        let real = store(&dir, Retention::default());
        let fake = crate::store::fake::FakeStore::new();
        let said = newest_rows_are_records(&real).await;
        assert_eq!(said, ["ship it", "ship it"]);
        assert_eq!(said, newest_rows_are_records(&fake).await);
    }

    /// Rows filed late into an older conversation, as the voice page files them: a send and a lapse
    /// on a card kept through a dropped call, answered during the next one. Every row at a rising
    /// instant, as the server stamps them, because at one shared instant the walk's order is the
    /// conversation ids' and hides what this is about.
    async fn late_records_script(store: &dyn StateStore) -> Vec<String> {
        let base = now_ms() - 60_000;
        let at = |row: Turn, at_ms: i64| Turn { at_ms, ..row };
        let filed = [
            ("conv_one", said(Speaker::You, "how is the runner", base)),
            (
                "conv_one",
                said(
                    Speaker::Agent,
                    "To lead team: ship it. Send it?",
                    base + 1_000,
                ),
            ),
            ("conv_two", at(marker(start(RecapNone::Off)), base + 5_000)),
            (
                "conv_two",
                said(Speaker::You, "and the nightly?", base + 6_000),
            ),
            ("conv_two", said(Speaker::Agent, "it passed", base + 7_000)),
            // Late: the card from conv_one, tapped during conv_two; then one lapsing.
            ("conv_one", at(sent(7, "ship it"), base + 8_000)),
            (
                "conv_one",
                at(
                    marker(TurnDetail::NotSent {
                        why: NotSentWhy::Lapsed,
                        serial: 8,
                    }),
                    base + 9_000,
                ),
            ),
            ("conv_two", said(Speaker::You, "thanks", base + 10_000)),
            // A record in the conversation under way keeps its own time.
            ("conv_two", at(sent(9, "on it"), base + 11_000)),
        ];
        let mut stamped = Vec::new();
        for (conversation, row) in &filed {
            let at_ms = store
                .append_turn(&id(conversation), row)
                .await
                .expect("append");
            stamped.push(at_ms - base);
        }
        assert_eq!(
            stamped,
            [0, 1_000, 5_000, 6_000, 7_000, 1_000, 1_000, 10_000, 11_000],
            "a late record left its conversation's span, or a row on time was moved"
        );
        let page = store.transcript(50, None, true).await.expect("page");
        let walk: Vec<String> = page
            .turns
            .iter()
            .rev()
            .map(|entry| {
                format!(
                    "{} {}",
                    entry.conversation.as_str(),
                    entry.turn.speaker.as_str()
                )
            })
            .collect();
        assert_eq!(
            walk,
            [
                "conv_one you",
                "conv_one agent",
                "conv_one sent",
                "conv_one marker",
                "conv_two marker",
                "conv_two you",
                "conv_two agent",
                "conv_two you",
                "conv_two sent",
            ],
            "a late record was read back inside the newer conversation"
        );
        let listed = store.conversations().await.expect("list");
        let order: Vec<&str> = listed.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            order,
            ["conv_two", "conv_one"],
            "a late record moved its conversation to the head of the listing"
        );
        assert_eq!(listed[1].last_at_ms - base, 1_000);

        // At one shared millisecond the two cannot be told apart: the listing keeps its order.
        let tied = base + 20_000;
        store
            .append_turn(&id("conv_x"), &said(Speaker::You, "x", tied))
            .await
            .expect("append");
        store
            .append_turn(&id("conv_y"), &said(Speaker::You, "y", tied))
            .await
            .expect("append");
        let late = store
            .append_turn(&id("conv_x"), &at(sent(10, "tied"), tied + 5))
            .await
            .expect("append");
        assert_eq!(late, tied, "a tie was broken by a late record");
        let listed = store.conversations().await.expect("list");
        assert_eq!(listed[0].id.as_str(), "conv_y");

        // Something SAID in an older conversation is never moved: carried on, it is the newest.
        let carried = store
            .append_turn(
                &id("conv_one"),
                &said(Speaker::You, "back to it", base + 30_000),
            )
            .await
            .expect("append");
        assert_eq!(carried - base, 30_000);
        let listed = store.conversations().await.expect("list");
        assert_eq!(listed[0].id.as_str(), "conv_one");
        let mut seen = walk;
        seen.extend(stamped.iter().map(i64::to_string));
        seen
    }

    #[tokio::test]
    async fn a_record_filed_late_into_an_older_conversation_stays_inside_its_span() {
        let dir = TempDir::new("sqlite-late-records");
        let real = store(&dir, Retention::default());
        let fake = crate::store::fake::FakeStore::new();
        assert_eq!(
            late_records_script(&real).await,
            late_records_script(&fake).await
        );
    }

    #[tokio::test]
    async fn record_rows_round_trip_stay_out_of_an_old_pages_walk_and_go_with_their_conversation() {
        let dir = TempDir::new("sqlite-record-rows");
        let real = store(&dir, Retention::default());
        let fake = crate::store::fake::FakeStore::new();
        assert_eq!(record_script(&real).await, record_script(&fake).await);
    }

    #[tokio::test]
    async fn a_stored_detail_that_does_not_parse_reads_as_none_and_the_row_survives() {
        let dir = TempDir::new("sqlite-detail-unreadable");
        let store = store(&dir, Retention::default());
        store
            .append_turn(&id("conv"), &sent(1, "ship it"))
            .await
            .expect("append");
        {
            let guard = store
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .execute(
                    "UPDATE turns SET detail = '{\"kind\":\"from_a_later_version\"}'",
                    [],
                )
                .expect("rewrite");
        }
        let turns = store.turns(&id("conv")).await.expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].speaker, Speaker::Sent);
        assert_eq!(turns[0].text, "ship it");
        assert_eq!(turns[0].detail, None);
        let page = store.transcript(5, None, true).await.expect("page");
        assert_eq!(page.turns[0].turn.detail, None);
    }

    /// The README's rollback for the detail step, exactly as an operator would paste it: the
    /// lines between `<<'SQL'` and `SQL` in the block after "Step 17".
    fn readme_rollback() -> Vec<String> {
        let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))
            .expect("the README");
        let step = readme
            .find("**Step 17 (`#270 voice-transcript-markers`)**")
            .expect("the README describes undoing the detail step");
        let after = &readme[step..];
        let open = after
            .find("<<'SQL'\n")
            .expect("the rollback is a here-document")
            + 8;
        let body = &after[open..];
        let close = body.find("\nSQL\n").expect("the here-document ends");
        body[..close].lines().map(str::to_owned).collect()
    }

    /// Every table, index and trigger of a file, as SQLite wrote their definitions.
    fn schema_of(connection: &Connection) -> Vec<String> {
        let mut statement = connection
            .prepare("SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name")
            .expect("schema query");
        statement
            .query_map([], |row| {
                Ok(format!(
                    "{} {} {}",
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?.unwrap_or_default()
                ))
            })
            .expect("schema rows")
            .collect::<Result<_, _>>()
            .expect("schema")
    }

    #[tokio::test]
    async fn the_readme_rollback_stops_before_changing_anything_and_restores_the_previous_schema() {
        // An older sqlite3 refuses the `DROP COLUMN` (and cannot read the STRICT tables at all).
        // Without `.bail on` the tool carried on: it stamped the old version and committed with the
        // column still there, leaving a file this build could not open again (the column its
        // upgrade adds already existed). So the script stops at the first refusal, and that
        // refusal comes before its first change.
        let script = readme_rollback();
        assert_eq!(
            script.first().map(String::as_str),
            Some(".bail on"),
            "{script:?}"
        );
        let statements: Vec<&String> = script
            .iter()
            .filter(|line| !line.starts_with('.'))
            .collect();
        assert_eq!(statements[0], "BEGIN IMMEDIATE;", "{script:?}");
        assert!(
            statements[1].starts_with("ALTER TABLE turns DROP COLUMN detail"),
            "the first change is not the one an older sqlite3 refuses: {script:?}"
        );
        assert_eq!(statements.last().map(|line| line.as_str()), Some("COMMIT;"));

        let at = MIGRATIONS
            .iter()
            .position(|step| step.contains("ADD COLUMN detail"))
            .expect("the detail step");
        let dir = TempDir::new("sqlite-detail-rollback");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        {
            let store =
                SqliteStore::open(&file, Retention::default()).expect("a file at this step");
            for row in [
                Turn::now(Speaker::Agent, "To lead team: ship it. Send it?"),
                Turn::record(Speaker::You, "yes", Some(TurnDetail::Answer { serial: 7 })),
                sent(7, "ship it"),
            ] {
                store
                    .append_turn(&id("spoken"), &row)
                    .await
                    .expect("append");
            }
            // A conversation that holds nothing but a marker goes with it.
            store
                .append_turn(&id("marked"), &marker(start(RecapNone::Off)))
                .await
                .expect("append");
        }
        // The bundled SQLite is new enough for `DROP COLUMN`, as the README requires.
        let connection = Connection::open(&file).expect("open for the rollback");
        // Newest first, as the README has it: a file at this build is past the detail step, and
        // each later step is undone by its own note before this one is reached. The later steps
        // there are add tables, dropped here as their notes say.
        connection
            .execute_batch(
                "DROP TABLE IF EXISTS tool_journal; DROP TABLE IF EXISTS composer_drafts; DROP TABLE IF EXISTS system_thread; DROP TABLE IF EXISTS thread_class; DROP TABLE IF EXISTS thread_pins; DROP TABLE IF EXISTS thread_pin_revisions; DROP TABLE IF EXISTS discuss_records; DROP TABLE IF EXISTS reply_pointers; DROP TABLE IF EXISTS history_modes;
                 DROP TABLE IF EXISTS own_decided; ALTER TABLE dismissals DROP COLUMN own;
                 DROP TABLE IF EXISTS post_keys; DROP TABLE IF EXISTS thread_hue_tombstones;
                 DROP TABLE IF EXISTS read_mark_epochs; DROP TABLE IF EXISTS client_settings;
                 DROP TABLE IF EXISTS thread_hues;
                 DROP TABLE IF EXISTS label_group_spellings; DROP TABLE IF EXISTS label_groups; DROP TABLE IF EXISTS label_group_state;
                 DROP TABLE IF EXISTS message_labels; DROP TABLE IF EXISTS message_label_state;",
            )
            .expect("undo the later steps");
        let pasted: String = statements.iter().map(|line| format!("{line}\n")).collect();
        connection
            .execute_batch(&pasted)
            .expect("the rollback runs");
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("version");
        assert_eq!(
            version,
            i64::try_from(at).expect("small"),
            "the file is not at the previous step"
        );
        let fresh_dir = TempDir::new("sqlite-detail-rollback-fresh");
        let fresh = Connection::open(fresh_dir.path().join("fresh.sqlite3")).expect("fresh");
        for migration in &MIGRATIONS[..at] {
            fresh.execute_batch(migration).expect("previous schema");
        }
        assert_eq!(
            schema_of(&connection),
            schema_of(&fresh),
            "the rollback left another schema"
        );
        let speakers: Vec<(String, String)> = connection
            .prepare("SELECT conversation_id, speaker FROM turns ORDER BY conversation_id, seq")
            .expect("rows")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("rows")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(
            speakers,
            [
                ("spoken".to_owned(), "agent".to_owned()),
                ("spoken".to_owned(), "you".to_owned())
            ],
            "a record row survived, or a spoken one went"
        );
        let conversations: i64 = connection
            .query_row("SELECT COUNT(*) FROM conversations", [], |row| row.get(0))
            .expect("count");
        assert_eq!(conversations, 1, "a conversation of markers alone survived");
        let broken: i64 = connection
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .expect("foreign keys");
        assert_eq!(broken, 0);
        drop(connection);

        // And this build upgrades the rolled-back file again.
        let store = SqliteStore::open(&file, Retention::default()).expect("upgrade again");
        let turns = store.turns(&id("spoken")).await.expect("turns");
        assert_eq!(turns.len(), 2);
        assert_eq!(
            turns[1].text, "yes",
            "the tagged yes is an ordinary turn now"
        );
        store
            .append_turn(&id("spoken"), &sent(8, "and again"))
            .await
            .expect("a record row after upgrading again");
    }

    // --- `#427 server-thread-hues` -----------------------------------------------------------

    fn hue_ref(id: &str, root_at_ms: Option<i64>) -> crate::thread_hues::HueRef {
        crate::thread_hues::HueRef {
            thread_id: id.to_owned(),
            root_at_ms,
        }
    }

    #[tokio::test]
    async fn thread_hues_survive_a_restart_and_are_never_recoloured() {
        let dir = TempDir::new("thread-hues-restart");
        let channel = ChannelId("chan".to_owned());
        let first = {
            let store = store(&dir, Retention::default());
            let given = store
                .ensure_thread_hues(
                    &channel,
                    &[hue_ref("t1", Some(100)), hue_ref("t2", Some(200))],
                )
                .await
                .expect("colour");
            assert_eq!(given.len(), 2);
            given
        };
        // Reopened — a restart — the colours stand, and asking again colours only the new one.
        let store = store(&dir, Retention::default());
        let again = store
            .ensure_thread_hues(
                &channel,
                &[
                    hue_ref("t2", Some(200)),
                    hue_ref("t1", Some(100)),
                    hue_ref("t3", Some(300)),
                ],
            )
            .await
            .expect("colour again");
        assert_eq!(again.len(), 3);
        assert_eq!(
            again[..2],
            first[..],
            "a restart or a re-ask recoloured a thread"
        );
        // Another channel's colours are its own, from the first hue.
        let other = store
            .ensure_thread_hues(
                &ChannelId("elsewhere".to_owned()),
                &[hue_ref("t1", Some(100))],
            )
            .await
            .expect("other channel");
        assert_eq!(other[0].hue, crate::thread_hues::FIRST_HUE);
        // A root time learnt late is filled in without touching the colour.
        let filled = store
            .ensure_thread_hues(&channel, &[hue_ref("t3", Some(300))])
            .await
            .expect("fill");
        assert_eq!(filled[2], again[2]);
    }

    #[tokio::test]
    async fn seeded_hues_are_taken_once_and_the_purge_takes_them_back() {
        let dir = TempDir::new("thread-hues-seed");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("chan".to_owned());
        let taken = store
            .seed_thread_hues(
                &channel,
                &[
                    (hue_ref("t1", Some(100)), 12),
                    (hue_ref("t2", Some(200)), 200),
                ],
            )
            .await
            .expect("seed");
        assert_eq!(taken, 2);
        // A second offer — another device's different memory — takes nothing already decided,
        // and files only what is new.
        let taken = store
            .seed_thread_hues(
                &channel,
                &[(hue_ref("t1", Some(100)), 99), (hue_ref("t3", None), 300)],
            )
            .await
            .expect("seed again");
        assert_eq!(taken, 1);
        let held = store.thread_hues(&channel).await.expect("read");
        assert_eq!(held[0].hue, 12, "the second seeding recoloured a thread");
        assert_eq!(held[2].hue, 300);
        assert_eq!(
            held[2].seq, 3,
            "seeds take assignment order in the order given"
        );
        // A hue outside the wheel is refused whole.
        assert!(matches!(
            store
                .seed_thread_hues(&channel, &[(hue_ref("t4", None), 360)])
                .await,
            Err(StoreError::BadId(_))
        ));
        store.purge_everything().await.expect("purge");
        assert!(store.thread_hues(&channel).await.expect("read").is_empty());
    }

    #[tokio::test]
    async fn the_oldest_assignment_goes_first_at_the_bound() {
        let dir = TempDir::new("thread-hues-bound");
        let store = store(&dir, Retention::default());
        let channel = ChannelId("chan".to_owned());
        let total = super::super::MAX_THREAD_HUES_PER_CHANNEL + 5;
        let seeds: Vec<(crate::thread_hues::HueRef, u16)> = (0..total)
            .map(|i| {
                (
                    hue_ref(&format!("t{i}"), Some(i64::try_from(i).expect("small"))),
                    u16::try_from(i % 360).expect("small"),
                )
            })
            .collect();
        store
            .seed_thread_hues(&channel, &seeds)
            .await
            .expect("seed many");
        let held = store.thread_hues(&channel).await.expect("read");
        assert_eq!(held.len(), super::super::MAX_THREAD_HUES_PER_CHANNEL);
        assert_eq!(
            held[0].thread_id, "t5",
            "the five oldest assignments were not the ones dropped"
        );
        assert_eq!(
            held.last().map(|row| row.thread_id.as_str()),
            Some(format!("t{}", total - 1).as_str())
        );
    }

    #[tokio::test]
    async fn evicted_hues_come_back_and_a_stale_mark_cannot_undo_a_forget() {
        let dir = TempDir::new("c9-lattice");
        let store = store(&dir, Retention::default());
        super::super::lattice_checks::evicted_hues_come_back(&store).await;
        super::super::lattice_checks::a_stale_mark_cannot_undo_a_forget(&store).await;
        super::super::lattice_checks::post_keys_are_kept_and_bounded(&store).await;
        super::super::lattice_checks::reply_pointers_are_kept_in_order(&store).await;
        super::super::lattice_checks::system_threads_stick_and_surface_for_good(&store).await;
        // Both survive a restart: they are rows, not memory.
        let channel = ChannelId("1111111111".to_owned());
        store
            .mark_read(&channel, &MessageId("1000000000000000300".to_owned()))
            .await
            .expect("mark");
        let epoch = store
            .read_mark(&channel)
            .await
            .expect("read")
            .expect("mark")
            .epoch;
        drop(store);
        let store = self::store(&dir, Retention::default());
        assert_eq!(
            store
                .read_mark(&channel)
                .await
                .expect("read")
                .expect("mark")
                .epoch,
            epoch
        );
    }

    #[tokio::test]
    async fn a_file_from_before_thread_hues_upgrades_with_none() {
        // A database at the version before the thread_hues step opens, upgrades, and colours
        // from the first hue: the step adds an empty table and touches nothing else.
        let dir = TempDir::new("thread-hues-upgrade");
        let file = dir.path().join("state").join("vibe-talk.sqlite3");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        let at = MIGRATIONS
            .iter()
            .position(|step| step.contains("CREATE TABLE thread_hues"))
            .expect("the step exists");
        {
            let connection = Connection::open(&file).expect("open");
            migrate_through(&connection, &MIGRATIONS[..at]).expect("migrate to before hues");
        }
        let store = SqliteStore::open(&file, Retention::default()).expect("upgrade");
        let channel = ChannelId("chan".to_owned());
        assert!(store.thread_hues(&channel).await.expect("read").is_empty());
        let given = store
            .ensure_thread_hues(&channel, &[hue_ref("t1", Some(1))])
            .await
            .expect("colour");
        assert_eq!(given[0].hue, crate::thread_hues::FIRST_HUE);
    }

    #[tokio::test]
    async fn a_tool_journal_is_capped_cascades_and_purges() {
        // `voice-full-context-restore`.
        let dir = TempDir::new("sqlite-tool-journal");
        let store = store(&dir, Retention::default());
        let entry = |n: i64, result: String| ToolJournalEntry {
            tool: "read_page".to_owned(),
            arguments: "{}".to_owned(),
            result,
            is_error: false,
            at_ms: n,
            result_cut: false,
            shown: Vec::new(),
        };
        // Before any turn: the conversation row is made, not the result dropped.
        store
            .append_tool_journal(&id("conv"), &entry(0, "x".repeat(40_000)))
            .await
            .expect("journal");
        let held = store.tool_journal(&id("conv")).await.expect("read");
        assert_eq!(held[0].result.len(), super::super::MAX_TOOL_RESULT_BYTES);
        assert!(held[0].result_cut);
        for n in 1..80 {
            store
                .append_tool_journal(&id("conv"), &entry(n, "y".repeat(20_000)))
                .await
                .expect("journal");
        }
        let held = store.tool_journal(&id("conv")).await.expect("read");
        assert!(held.len() <= super::super::MAX_TOOL_JOURNAL_ENTRIES);
        assert!(
            held.iter().map(ToolJournalEntry::bytes).sum::<usize>()
                <= super::super::MAX_TOOL_JOURNAL_BYTES,
            "{} entries over the byte ceiling",
            held.len()
        );
        assert_eq!(held.last().expect("newest").at_ms, 79, "oldest shed first");
        store
            .forget_conversation(&id("conv"))
            .await
            .expect("forget");
        assert!(store
            .tool_journal(&id("conv"))
            .await
            .expect("read")
            .is_empty());
        store
            .append_tool_journal(&id("conv2"), &entry(1, "kept".to_owned()))
            .await
            .expect("journal");
        store.purge_everything().await.expect("purge");
        assert!(store
            .tool_journal(&id("conv2"))
            .await
            .expect("read")
            .is_empty());
        let disabled = crate::store::disabled::DisabledStore;
        assert!(disabled.tool_journal(&id("conv")).await.is_err());
        assert!(disabled
            .append_tool_journal(&id("conv"), &entry(1, "x".to_owned()))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn the_disabled_store_refuses_record_rows_like_any_other() {
        let disabled = crate::store::disabled::DisabledStore;
        assert!(matches!(
            disabled.append_turn(&id("conv"), &sent(1, "ship it")).await,
            Err(StoreError::Unavailable(_))
        ));
        assert!(matches!(
            disabled.transcript(5, None, true).await,
            Err(StoreError::Unavailable(_))
        ));
    }
}
