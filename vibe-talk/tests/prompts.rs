//! `vibe-talk prompts`: owner-only messages from the local cache, cache-only. `#1529`.
//!
//! The fixture is a real cache at the current schema (`#3468`), as
//! `tests/read_cli.rs` builds one. `prompts` classes nothing and would have
//! gone on answering the hand-built imitation that stood here, which is
//! exactly why the imitation was worth retiring: a green run against a file
//! no writer makes says less than it looks like it says. The reply in a
//! hidden system thread lives beside the other cache commands in
//! `tests/read_cli.rs`, where the same fixture can show that an ordinary
//! search won't return it.

use vibe_talk::prompts::{channel_matches, read_at, render, HEADER};

const HOUR: i64 = 3_600_000;

fn base_ms() -> i64 {
    vibe_talk::clock::instant_ms("2026-09-20T00:00:00Z").expect("base instant")
}

fn config() -> vibe_talk::prompts::PromptsConfig {
    // No provider token anywhere: a cache-only command must not need one.
    let text = format!(
        r#"
[[channels]]
id = "{}"
label = "lead team"

[owner]
user_ids = ["UOWNER"]
"#,
        vibe_talk::testing::WRITE_CHANNEL
    );
    vibe_talk::prompts::parse_lenient(&text).expect("lenient config parses")
}

#[test]
fn prompts_cli_runs_with_a_tokenless_config_file() {
    let (dir, cache) = fixture_cache();
    let config_path = dir.path().join("app.toml");
    std::fs::write(
        &config_path,
        format!(
            "[[channels]]\nid = \"{}\"\nlabel = \"lead team\"\n\n[owner]\nuser_ids = [\"UOWNER\"]\n",
            vibe_talk::testing::WRITE_CHANNEL
        ),
    )
    .expect("write config");
    let options = vibe_talk::prompts::Options {
        config: Some(config_path),
        cache: Some(cache),
        hours: None,
        since: None,
        channel: Some("#lead team".to_owned()),
        json: false,
        overlays: Vec::new(),
    };
    let out = vibe_talk::prompts::run_at(options, base_ms() + 20 * HOUR).expect("run");
    assert!(out.starts_with(vibe_talk::prompts::HEADER), "{out}");
    assert!(out.contains("first reply"), "{out}");
    assert!(out.contains("second reply"), "{out}");
}

fn fixture_cache() -> (vibe_talk::testing::TempDir, std::path::PathBuf) {
    let dir = vibe_talk::testing::TempDir::new("prompts");
    let path = dir.path().join("cache.sqlite3");
    let connection = rusqlite::Connection::open(&path).expect("create cache");
    vibe_talk::cache::schema::migrate(&connection, vibe_talk::cache::schema::STEPS)
        .expect("the real cache schema");
    let channel = vibe_talk::testing::WRITE_CHANNEL;
    connection
        .execute(
            "INSERT INTO channel (chan, provider_key, channel_id) VALUES (1, 'test', ?1)",
            [channel],
        )
        .expect("channel");
    // Old thread root (owner, +6h), in-window owner replies (+11h, +12h), an agent
    // message in window (+11h), and an owner standalone before the window (+9h).
    type Row = (
        &'static str,
        i64,
        &'static str,
        &'static str,
        Option<&'static str>,
        bool,
    );
    let rows: [Row; 5] = [
        ("m-root", 6, "UOWNER", "old root", Some("thread-A"), true),
        ("m-r1", 11, "UOWNER", "first reply", Some("thread-A"), false),
        (
            "m-r2",
            12,
            "UOWNER",
            "second reply",
            Some("thread-A"),
            false,
        ),
        (
            "m-agent",
            11,
            "UAGENT",
            "agent note",
            Some("thread-A"),
            false,
        ),
        ("m-old", 9, "UOWNER", "before window", None, false),
    ];
    for (index, (id, hours, author, content, thread, is_root)) in rows.iter().enumerate() {
        // `extra` in the writer's shape, `timestamp` included, and the
        // folded haystack the trigram index holds: a row missing either is
        // one the resolver in `read_cli` couldn't class, however happily
        // `prompts` itself reads it.
        let extra = match thread {
            Some(thread) => serde_json::json!({
                "timestamp": "2026-09-20T00:00:00Z",
                "thread": {
                    "id": thread,
                    "root_message_id": "m-root",
                    "is_root": is_root,
                    "reply_count": 3,
                    "reply_count_exact": true,
                },
            }),
            None => serde_json::json!({"timestamp": "2026-09-20T00:00:00Z"}),
        }
        .to_string();
        let search_text = vibe_talk::cache::search_text::build(
            "Owner",
            &vibe_talk::cache::Rendered {
                text: (*content).to_owned(),
                hrefs: Vec::new(),
            },
        );
        connection
            .execute(
                "INSERT INTO message (row_id, chan, message_id, numeric_id, created_ms, \
                 observed_ms, home_scope, thread_id, is_root, author_id, author, \
                 author_is_bot, content, content_hash, content_partial, search_text, extra) \
                 VALUES (?1, 1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, 'Owner', 0, ?9, \
                 '0000000000000000', 0, ?10, ?11)",
                rusqlite::params![
                    index as i64 + 1,
                    id,
                    index as i64 + 1,
                    base_ms() + hours * HOUR,
                    if thread.is_some() && !is_root {
                        "thread"
                    } else {
                        "main"
                    },
                    thread,
                    i64::from(*is_root),
                    author,
                    content,
                    search_text,
                    extra,
                ],
            )
            .expect("message");
    }
    // The thread record the writer derives from a reply, root and a reply
    // count that is true of the rows above, since `prompts` checks its
    // window's completeness against that count.
    connection
        .execute(
            "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact, \
             last_activity_ms, verified_ms) VALUES (1, 'thread-A', 'm-root', 3, 1, ?1, ?1)",
            [base_ms() + 12 * HOUR],
        )
        .expect("thread");
    (dir, path)
}
#[test]
fn prompts_returns_only_owner_messages_oldest_first_with_thread_replies() {
    let config = config();
    let (_dir, cache) = fixture_cache();
    let answer = read_at(
        &config,
        &cache,
        Some("#lead team"),
        base_ms() + 10 * HOUR,
        base_ms() + 20 * HOUR,
    )
    .expect("read");
    let contents: Vec<&str> = answer
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    assert_eq!(contents, ["first reply", "second reply"]);
    assert!(answer
        .messages
        .iter()
        .all(|m| m.thread_id.as_deref() == Some("thread-A")));
    // 2026-09-20 11:00 UTC is 07:00 EDT.
    assert_eq!(answer.messages[0].et, "2026-09-20 07:00 ET");
    let text = render(&answer);
    assert!(text.starts_with(HEADER), "{text}");
    assert!(text.contains("#lead team"), "{text}");
    assert!(!text.contains("agent note"), "{text}");
    assert!(!text.contains("before window"), "{text}");
}

#[test]
fn a_bare_owner_root_earns_the_incomplete_note_its_missing_reply_owes() {
    // `#3468`: selection by author drops no root, but completeness gathered
    // threads from the column alone. A bare root joined only by its thread
    // record therefore earned no note, and simply gathering it wouldn't
    // have been enough here, since the root carries no root flag and an
    // `is_root = 0` count would let it cover the one reply that's missing.
    // The extra-only root beside it covers the other placement; neither
    // row gains a thread in the answer, which keeps displaying the column.
    let config = config();
    let (_dir, cache) = fixture_cache();
    let connection = rusqlite::Connection::open(&cache).expect("reopen cache");
    let rows = [
        (
            101_i64,
            "m-bare",
            13_i64,
            "bare root the owner wrote",
            serde_json::json!({"timestamp": "2026-09-20T13:00:00Z"}),
            0_i64,
        ),
        (
            102,
            "m-extra",
            14,
            "extra root the owner wrote",
            serde_json::json!({
                "timestamp": "2026-09-20T14:00:00Z",
                "thread": {
                    "id": "extra-thread",
                    "root_message_id": "m-extra",
                    "is_root": true,
                    "reply_count": 1,
                    "reply_count_exact": true,
                },
            }),
            1,
        ),
    ];
    for (row_id, id, hours, content, extra, is_root) in rows {
        let search_text = vibe_talk::cache::search_text::build(
            "Owner",
            &vibe_talk::cache::Rendered {
                text: content.to_owned(),
                hrefs: Vec::new(),
            },
        );
        connection
            .execute(
                "INSERT INTO message (row_id, chan, message_id, numeric_id, created_ms, \
                 observed_ms, home_scope, thread_id, is_root, author_id, author, \
                 author_is_bot, content, content_hash, content_partial, search_text, extra) \
                 VALUES (?1, 1, ?2, ?1, ?3, ?3, 'main', NULL, ?4, 'UOWNER', 'Owner', 0, ?5, \
                 '0000000000000000', 0, ?6, ?7)",
                rusqlite::params![
                    row_id,
                    id,
                    base_ms() + hours * HOUR,
                    is_root,
                    content,
                    search_text,
                    extra.to_string(),
                ],
            )
            .expect("root");
    }
    for (thread, root, hours) in [
        ("bare-thread", "m-bare", 13_i64),
        ("extra-thread", "m-extra", 14),
    ] {
        connection
            .execute(
                "INSERT INTO thread (chan, thread_id, root_id, reply_count, \
                 reply_count_exact, last_activity_ms, verified_ms) \
                 VALUES (1, ?1, ?2, 1, 1, ?3, ?3)",
                rusqlite::params![thread, root, base_ms() + hours * HOUR],
            )
            .expect("thread record");
    }
    drop(connection);

    let answer = read_at(
        &config,
        &cache,
        Some("#lead team"),
        base_ms() + 10 * HOUR,
        base_ms() + 20 * HOUR,
    )
    .expect("read");
    let roots: Vec<_> = answer
        .messages
        .iter()
        .filter(|message| message.content.contains("root the owner wrote"))
        .collect();
    assert_eq!(roots.len(), 2, "{answer:?}");
    assert!(
        roots.iter().all(|message| message.thread_id.is_none()),
        "display stopped carrying the column: {roots:?}"
    );
    assert_eq!(
        answer.incomplete,
        [
            "thread bare-thread: cache holds 0 of 1 replies".to_owned(),
            "thread extra-thread: cache holds 0 of 1 replies".to_owned(),
        ],
        "a placed root covered its own missing reply, or thread-A lost one"
    );
}

#[test]
fn prompts_channel_matching_accepts_name_hash_and_id() {
    let config = config();
    let channel = &config.channels[0];
    assert!(channel_matches("lead team", channel));
    assert!(channel_matches("#lead team", channel));
    assert!(channel_matches(channel.id.as_str(), channel));
    assert!(!channel_matches("#other", channel));
}
