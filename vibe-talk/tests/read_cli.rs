//! `vibe-talk search` / `threads` / `thread`: the unified cache-only read
//! CLI. `#2106 vibe-talk-unified-cache-read-cli`.
//!
//! Every test runs against a synthetic fixture cache (invented channels,
//! authors and text) and a tokenless config: no server is configured, no
//! token exists, and the reader's only door is the cache file opened
//! read-only, so a green run is itself the no-network/no-server evidence.
//!
//! The cache is the real one (`#3468`): [`vibe_talk::cache::schema::migrate`]
//! builds it at the current schema, where a hand-built imitation sat at
//! `user_version` 0 and every run that classes threads refused it. The
//! system-traffic tests at the end read that file through the commands a
//! caller types, numbers and all; the unit tests in `src/read_cli.rs` own
//! the resolver's own edges (forum names, joined threads, schema floors,
//! a store that won't answer), and these don't re-try them.

use vibe_talk::read_cli::{message_matches, split_query, Term};

const HOUR: i64 = 3_600_000;
const THREAD_A: &str = "1730000000.000100";
const THREAD_B: &str = "1730000100.000200";

fn base_ms() -> i64 {
    vibe_talk::clock::instant_ms("2026-09-20T00:00:00Z").expect("base instant")
}

fn term(text: &str) -> Term {
    Term {
        text: text.to_owned(),
        phrase: false,
    }
}

#[test]
fn matching_is_message_granular_and_phrase_aware() {
    // foo and bar on different lines of ONE message: an AND hit, which
    // line grep and paragraph grep both miss.
    let split = "foo at the top\nand bar down here";
    assert!(message_matches(
        "Owner",
        split,
        &[term("foo"), term("bar")],
        false
    ));
    assert!(!message_matches(
        "Owner",
        "only foo",
        &[term("foo"), term("bar")],
        false
    ));
    assert!(message_matches(
        "Owner",
        "only foo",
        &[term("foo"), term("bar")],
        true
    ));
    // A quoted phrase must be contiguous; its words apart do not hit.
    let phrase = split_query("\"foo at\"");
    assert_eq!(phrase.len(), 1);
    assert!(message_matches("Owner", split, &phrase, false));
    assert!(!message_matches(
        "Owner",
        split,
        &split_query("\"foo bar\""),
        false
    ));
    // Case folds; the author is searched too.
    assert!(message_matches("Owner", "nothing", &[term("OWNER")], false));
    assert!(message_matches("x", "a BAR none", &[term("bar")], false));
    // No terms matches everything (the --mine-with-no-terms case).
    assert!(message_matches("x", "y", &[], false));
}

#[test]
fn an_edge_space_asks_for_a_word_boundary() {
    // `#3364 search-spaces`: the whole query's edges, and a phrase's own.
    assert!(!message_matches(
        "Ada",
        "the gate refused it",
        &split_query(" fused"),
        false
    ));
    assert!(message_matches(
        "Ada",
        "the gate fused it",
        &split_query(" fused"),
        false
    ));
    assert!(message_matches(
        "Ada",
        "(fused)",
        &split_query(" fused "),
        false
    ));
    assert!(!message_matches(
        "Ada",
        "fusedness",
        &split_query("fused "),
        false
    ));
    assert!(message_matches(
        "Ada",
        "it fused",
        &split_query("fused "),
        false
    ));
    assert!(!message_matches(
        "Ada",
        "gate refused",
        &split_query("gate \" fused\""),
        false
    ));
    // Internal spaces still separate substrings, and no space is no boundary.
    assert!(message_matches(
        "Ada",
        "the coordinator refused",
        &split_query("coord fused"),
        false
    ));
    assert_eq!(split_query("   ").len(), 0);
}

#[test]
fn server_flags_are_refused_so_no_path_reaches_a_server() {
    for flag in ["--server", "--token-file", "--base-url"] {
        let err = vibe_talk::read_cli::parse_search(vec![
            "foo".to_owned(),
            flag.to_owned(),
            "http://127.0.0.1:1".to_owned(),
        ])
        .expect_err("server flag refused");
        assert!(err.to_string().contains("cache-only"), "{flag}: {err}");
    }
}

/// The `extra` a threaded row carries, in the shape the writer serialises.
///
/// `timestamp` isn't decoration: the cache's own `Extra` wants it, and a row
/// without one deserialises to nothing whole, thread record included, so a
/// title candidate seeded that way names no thread and classes nothing.
fn threaded_extra(
    thread: &str,
    root: &str,
    is_root: bool,
    replies: i64,
    slug: Option<&str>,
) -> String {
    let mut held = serde_json::json!({
        "id": thread,
        "root_message_id": root,
        "is_root": is_root,
        "reply_count": replies,
        "reply_count_exact": true,
    });
    if let Some(slug) = slug {
        held["display_name"] = serde_json::json!(slug);
    }
    serde_json::json!({"timestamp": "2026-09-20T00:00:00Z", "thread": held}).to_string()
}

/// The `extra` a top-level row with no thread carries.
fn plain_extra() -> String {
    serde_json::json!({"timestamp": "2026-09-20T00:00:00Z"}).to_string()
}

/// One message to seed: id, hours after base, author id, author name,
/// content, the thread COLUMN (NULL for a root nobody has answered, whose
/// thread only its `extra` names), whether it's a root, and its `extra`.
type Seed = (
    &'static str,
    i64,
    &'static str,
    &'static str,
    String,
    Option<&'static str>,
    bool,
    String,
);

/// A cache file at the real schema, holding the one configured channel and
/// the account the server posts as (`UBOT`, which surfacing excludes before
/// it looks at anybody else).
fn create_cache(cache: &std::path::Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(cache).expect("create cache");
    vibe_talk::cache::schema::migrate(&connection, vibe_talk::cache::schema::STEPS)
        .expect("the real cache schema");
    connection
        .execute(
            "INSERT INTO account (provider_key, account_id, verified_ms) \
             VALUES ('test', 'UBOT', 1)",
            [],
        )
        .expect("account");
    connection
        .execute(
            "INSERT INTO channel (chan, provider_key, channel_id) VALUES (1, 'test', ?1)",
            [vibe_talk::testing::WRITE_CHANNEL],
        )
        .expect("channel");
    connection
}

fn seed_messages(connection: &rusqlite::Connection, rows: &[Seed]) {
    seed_messages_in(connection, 1, rows);
}

fn seed_messages_in(connection: &rusqlite::Connection, chan: i64, rows: &[Seed]) {
    for (index, (id, hours, author_id, author, content, thread, is_root, extra)) in
        rows.iter().enumerate()
    {
        // The column the trigram index holds, built the writer's way: the
        // title candidates a classification judges come from that index, so
        // a row whose `search_text` isn't the folded haystack is a row the
        // resolver never meets, however fixed its title is.
        let search_text = vibe_talk::cache::search_text::build(
            author,
            &vibe_talk::cache::Rendered {
                text: content.clone(),
                hrefs: Vec::new(),
            },
        );
        connection
            .execute(
                "INSERT INTO message (chan, message_id, numeric_id, created_ms, \
                 observed_ms, home_scope, thread_id, is_root, author_id, author, \
                 author_is_bot, content, content_hash, content_partial, search_text, extra) \
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, \
                 '0000000000000000', 0, ?12, ?13)",
                rusqlite::params![
                    chan,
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
                    author_id,
                    author,
                    i64::from(*author_id == "UBOT"),
                    content,
                    search_text,
                    extra,
                ],
            )
            .expect("message");
    }
}

/// The thread record the writer derives from a reply. `root_id` is the join
/// that places a root whose own column is still NULL, and the reply count is
/// what `prompts` checks its window's completeness against, so both have to
/// be true of the rows seeded beside it.
fn seed_thread(
    connection: &rusqlite::Connection,
    thread: &str,
    root: &str,
    replies: i64,
    last_hours: i64,
) {
    seed_thread_in(connection, 1, thread, root, replies, last_hours);
}

fn seed_thread_in(
    connection: &rusqlite::Connection,
    chan: i64,
    thread: &str,
    root: &str,
    replies: i64,
    last_hours: i64,
) {
    connection
        .execute(
            "INSERT INTO thread (chan, thread_id, root_id, reply_count, reply_count_exact, \
             last_activity_ms, verified_ms) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)",
            rusqlite::params![chan, thread, root, replies, base_ms() + last_hours * HOUR],
        )
        .expect("thread record");
}

/// A synthetic cache + config + short-refs file in a scratch directory.
/// Returns (dir guard, config path, cache path, short-refs path).
fn fixture() -> (
    vibe_talk::testing::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let dir = vibe_talk::testing::TempDir::new("readcli");
    let cache = dir.path().join("cache.sqlite3");
    let connection = create_cache(&cache);
    let channel = vibe_talk::testing::WRITE_CHANNEL;
    let rows: [Seed; 9] = [
        (
            "m-old",
            2,
            "UOWNER",
            "Owner",
            "old foo bar note".into(),
            None,
            false,
            plain_extra(),
        ),
        (
            "m-root",
            6,
            "UOWNER",
            "Owner",
            "kickoff foo notes".into(),
            Some(THREAD_A),
            true,
            threaded_extra(THREAD_A, "m-root", true, 2, Some("alpha-launch-plan")),
        ),
        (
            "m-r1",
            11,
            "UAGENT",
            "Agent",
            "agent reply about bar charts".into(),
            Some(THREAD_A),
            false,
            threaded_extra(THREAD_A, "m-root", false, 2, None),
        ),
        (
            "m-mine",
            12,
            "UOWNER",
            "Owner",
            "foo at the top\nand bar down here".into(),
            Some(THREAD_A),
            false,
            threaded_extra(THREAD_A, "m-root", false, 2, None),
        ),
        (
            "m-foo",
            13,
            "UOTHER",
            "Other",
            "only foo here".into(),
            None,
            false,
            plain_extra(),
        ),
        (
            "m-bar",
            13,
            "UOTHER",
            "Other",
            "only Bar here".into(),
            None,
            false,
            plain_extra(),
        ),
        (
            "m-phrase",
            14,
            "UOTHER",
            "Other",
            "the deploy freeze starts now".into(),
            None,
            false,
            plain_extra(),
        ),
        (
            "m-root2",
            15,
            "UOTHER",
            "Other",
            "another topic entirely".into(),
            Some(THREAD_B),
            true,
            threaded_extra(THREAD_B, "m-root2", true, 1, Some("beta-review-thread")),
        ),
        (
            "m-r9",
            16,
            "UOTHER",
            "Other",
            "foo again in thread b".into(),
            Some(THREAD_B),
            false,
            threaded_extra(THREAD_B, "m-root2", false, 1, None),
        ),
    ];
    seed_messages(&connection, &rows);
    seed_thread(&connection, THREAD_A, "m-root", 2, 12);
    seed_thread(&connection, THREAD_B, "m-root2", 1, 16);
    drop(connection);

    let refs = dir.path().join("short-refs.json");
    std::fs::write(
        &refs,
        format!(
            r#"{{"schema":"agentctl-short-refs/v1","threads":[{{"n":60,"channel":"{channel}","root_ts":"{THREAD_A}","root_message":"{THREAD_A}"}},{{"n":61,"channel":"{channel}","root_ts":"{THREAD_B}","root_message":"{THREAD_B}"}}],"messages":[]}}"#
        ),
    )
    .expect("short refs");
    let config_path = dir.path().join("app.toml");
    std::fs::write(
        &config_path,
        format!(
            "[[channels]]\nid = \"{channel}\"\nlabel = \"lead team\"\n\n[owner]\nuser_ids = [\"UOWNER\"]\n\n[render]\nshort_refs_files = [\"{}\"]\n",
            refs.display()
        ),
    )
    .expect("config");
    (dir, config_path, cache, refs)
}

/// `now` for the fixture runs: 20h after base, so the default 24h window
/// holds every fixture row.
fn now() -> i64 {
    base_ms() + 20 * HOUR
}

async fn search(args: &[&str]) -> String {
    let (_dir, config, cache, _refs) = fixture();
    let mut full: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    full.push("--config".to_owned());
    full.push(config.display().to_string());
    full.push("--cache".to_owned());
    full.push(cache.display().to_string());
    // Keep the scratch dir alive until the run is done: leak it (tests are
    // short-lived; the dir is under the test tmp root).
    std::mem::forget(_dir);
    let options = vibe_talk::read_cli::parse_search(full)
        .expect("parse")
        .expect("options");
    vibe_talk::read_cli::search_at(options, now())
        .await
        .expect("search")
}

#[tokio::test]
async fn search_and_phrase_any_and_case() {
    // AND at message granularity: foo+bar across lines hits only m-mine
    // (m-old also holds both but sits outside the --since window below;
    // widen with --hours 24 from now=+20h: window starts -4h, so it hits).
    let and = search(&["foo", "bar", "--hours", "24"]).await;
    assert!(and.contains("foo at the top"), "{and}");
    assert!(and.contains("old foo bar note"), "{and}");
    assert!(!and.contains("only foo here"), "{and}");
    assert!(!and.contains("only Bar here"), "{and}");
    // A quoted phrase needs contiguity.
    let phrase = search(&["\"foo at the top\"", "--hours", "24"]).await;
    assert!(phrase.contains("foo at the top"), "{phrase}");
    let apart = search(&["\"foo bar\"", "--hours", "24"]).await;
    assert!(!apart.contains("foo at the top"), "{apart}");
    // OR and case-insensitivity.
    let any = search(&["--any", "FOO", "bar", "--hours", "24"]).await;
    assert!(any.contains("only foo here"), "{any}");
    assert!(any.contains("only Bar here"), "{any}");
    // Whole message by default; --brief is one line.
    let brief = search(&["foo", "--brief", "--hours", "24"]).await;
    assert!(
        brief.lines().filter(|l| l.contains("foo")).count() >= 3,
        "{brief}"
    );
    assert!(!brief.contains("and bar down here"), "{brief}");
}

#[tokio::test]
async fn mine_with_no_terms_is_prompts() {
    let (_dir, config, cache, _refs) = fixture();
    std::mem::forget(_dir);
    let prompts_options = vibe_talk::prompts::Options {
        config: Some(config.clone()),
        cache: Some(cache.clone()),
        hours: Some(10),
        since: None,
        channel: None,
        json: false,
        overlays: Vec::new(),
    };
    let prompts = vibe_talk::prompts::run_at(prompts_options, now()).expect("prompts");

    let options = vibe_talk::read_cli::parse_search(vec![
        "--mine".to_owned(),
        "--hours".to_owned(),
        "10".to_owned(),
        "--config".to_owned(),
        config.display().to_string(),
        "--cache".to_owned(),
        cache.display().to_string(),
    ])
    .expect("parse")
    .expect("options");
    let found = vibe_talk::read_cli::search_at(options, now())
        .await
        .expect("search --mine");
    assert_eq!(found, prompts, "prompts == search --mine with no terms");
    assert!(found.contains("foo at the top"), "{found}");
    assert!(!found.contains("only foo here"), "{found}");
}

#[tokio::test]
async fn time_windows_since_until_range_in_et() {
    // m-r1 is at +11h = 2026-09-20 07:00 ET exactly.
    let at_since = search(&["charts", "--since", "2026-09-20 07:00"]).await;
    assert!(
        at_since.contains("bar charts"),
        "since is inclusive: {at_since}"
    );
    let before = search(&["charts", "--until", "2026-09-20 07:00"]).await;
    assert!(
        !before.contains("bar charts"),
        "until instant is exclusive: {before}"
    );
    let whole_day = search(&["charts", "--until", "2026-09-20"]).await;
    assert!(
        whole_day.contains("bar charts"),
        "date-only until covers its day: {whole_day}"
    );
    let ranged = search(&["bar", "--range", "2026-09-20 06:00..2026-09-20 08:00"]).await;
    assert!(ranged.contains("bar charts"), "{ranged}");
    assert!(!ranged.contains("foo again in thread b"), "{ranged}");
    // Conflicting windows refuse.
    assert!(vibe_talk::read_cli::parse_search(vec![
        "x".into(),
        "--hours".into(),
        "2".into(),
        "--since".into(),
        "2026-09-20".into()
    ])
    .is_err());
    assert!(vibe_talk::read_cli::parse_search(vec![
        "x".into(),
        "--range".into(),
        "2026-09-20..2026-09-21".into(),
        "--until".into(),
        "2026-09-22".into()
    ])
    .is_err());
}

#[tokio::test]
async fn channel_json_brief_and_thread_identity() {
    let json_text = search(&["foo", "--hours", "24", "--json"]).await;
    let value: serde_json::Value = serde_json::from_str(&json_text).expect("json");
    let hits = value["hits"].as_array().expect("hits");
    let mine = hits
        .iter()
        .find(|h| h["message_id"] == "m-mine")
        .expect("m-mine hit");
    assert_eq!(mine["thread_id"], THREAD_A);
    assert_eq!(mine["thread_slug"], "alpha-launch-plan");
    assert_eq!(mine["thread_short"], ":thread:60");
    assert!(mine["et"].as_str().expect("et").ends_with(" ET"), "{mine}");
    assert_eq!(mine["channel"], "lead team");
    // Channel filter by #name and by unknown name.
    let only = search(&["foo", "--hours", "24", "--channel", "#lead team"]).await;
    assert!(only.contains("only foo here"), "{only}");
    let none = search(&["foo", "--hours", "24", "--channel", "#elsewhere"]).await;
    assert!(!none.contains("only foo here"), "{none}");
    // Text hits carry the thread triple too.
    let text = search(&["charts", "--hours", "24"]).await;
    assert!(
        text.contains(THREAD_A)
            && text.contains("alpha-launch-plan")
            && text.contains(":thread:60"),
        "{text}"
    );
}

#[tokio::test]
async fn threads_listing_and_thread_read_by_each_name() {
    let (_dir, config, cache, _refs) = fixture();
    std::mem::forget(_dir);
    let base_args = |extra: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
        v.push("--config".to_owned());
        v.push(config.display().to_string());
        v.push("--cache".to_owned());
        v.push(cache.display().to_string());
        v
    };
    let listed = vibe_talk::read_cli::threads_at(
        vibe_talk::read_cli::parse_threads(base_args(&["--hours", "24"]))
            .expect("parse")
            .expect("options"),
        now(),
    )
    .await
    .expect("threads");
    assert!(
        listed.contains(THREAD_A) && listed.contains(THREAD_B),
        "{listed}"
    );
    assert!(
        listed.contains("alpha-launch-plan") && listed.contains(":thread:60"),
        "{listed}"
    );
    assert!(
        listed.contains("beta-review-thread") && listed.contains(":thread:61"),
        "{listed}"
    );
    // Newest activity first: thread B (+16h) before thread A (+12h).
    assert!(listed.find(THREAD_B) < listed.find(THREAD_A), "{listed}");

    for reference in [THREAD_A, "alpha-launch-plan", ":thread:60", "60"] {
        let read = vibe_talk::read_cli::thread_at(
            vibe_talk::read_cli::parse_thread(base_args(&[reference]))
                .expect("parse")
                .expect("options"),
            now(),
        )
        .await
        .expect("thread read");
        assert!(read.contains("kickoff foo notes"), "{reference}: {read}");
        assert!(read.contains("foo at the top"), "{reference}: {read}");
        assert!(
            !read.contains("foo again in thread b"),
            "{reference}: {read}"
        );
    }
    // Searching inside one thread.
    let searched = vibe_talk::read_cli::thread_at(
        vibe_talk::read_cli::parse_thread(base_args(&[THREAD_A, "charts"]))
            .expect("parse")
            .expect("options"),
        now(),
    )
    .await
    .expect("thread search");
    assert!(
        searched.contains("bar charts") && !searched.contains("kickoff"),
        "{searched}"
    );
    // Unknown thread refuses.
    assert!(vibe_talk::read_cli::thread_at(
        vibe_talk::read_cli::parse_thread(base_args(&["no-such-thread"]))
            .expect("parse")
            .expect("options"),
        now(),
    )
    .await
    .is_err());
}

// --- System traffic at the command surface (`#3468`) -----------------------

const THREAD_SYS: &str = "1730000200.000300";
const THREAD_OWNER: &str = "1730000300.000400";
const THREAD_ALONE: &str = "1730000400.000500";
const THREAD_SURFACED: &str = "1730000500.000600";
const THREAD_TRACE: &str = "1730000600.000700";
const THREAD_ORDINARY: &str = "1730000700.000800";

/// One channel holding everything the cache commands have to tell apart,
/// seeded once so every number below is a number about the same file.
///
/// - Ordinary work and an agent transcript, root and two entries. The trace
///   carries no class in its rows, so its fixed title is what classes it,
///   as a Discord trace's does.
/// - An answered weekly thread nobody has recorded anywhere. Its title is
///   the whole evidence, it has the slug and the `:thread:` number a notice
///   mustn't leak, and its newest answer is the newest row in the channel,
///   which is where a cap gets spent if a filter stands behind it.
/// - A second weekly thread holding the owner's own reply, and an unanswered
///   weekly root whose thread column is still NULL and which has no thread
///   record at all.
/// - A weekly thread the store recorded as surfaced, which is ordinary
///   everywhere and carries no mark.
///
/// The owner reply needs saying twice, because seeded carelessly this
/// fixture proves nothing. Surfacing is re-derived from held replies here,
/// so a reply the strict inbound test calls the owner's would surface its
/// thread and every `--mine` assertion below would pass over an ordinary
/// thread. The store's synced who-is-who choice therefore calls the
/// configured owner `"human"` rather than `"me"`: `prompts` and `--mine`
/// still select him by the configured owner ids, while
/// `Choice::is_owner_inbound` follows the synced choice first and surfaces
/// nothing. Each test that relies on it also asserts the thread really is
/// hidden to an ordinary search in this same fixture, so the trick can't rot
/// quietly into a surfaced thread.
struct SystemFixture {
    _dir: vibe_talk::testing::TempDir,
    config: std::path::PathBuf,
    storeless: std::path::PathBuf,
    cache: std::path::PathBuf,
}

impl SystemFixture {
    fn new() -> Self {
        let dir = vibe_talk::testing::TempDir::new("readcli-system");
        let cache = dir.path().join("cache.sqlite3");
        let connection = create_cache(&cache);
        let weekly = vibe_talk::system_threads::glossary_definition_title;
        let rows: [Seed; 14] = [
            (
                "ord-root",
                1,
                "UOTHER",
                "Other",
                "quokka kickoff ordinary".into(),
                Some(THREAD_ORDINARY),
                true,
                threaded_extra(THREAD_ORDINARY, "ord-root", true, 1, None),
            ),
            (
                "ord-r1",
                2,
                "UOTHER",
                "Other",
                "ordinary reply".into(),
                Some(THREAD_ORDINARY),
                false,
                threaded_extra(THREAD_ORDINARY, "ord-root", false, 1, None),
            ),
            (
                "trace-root",
                3,
                "UAGENT",
                "Agent",
                "mu main session trace, 2026-09-20 ET".into(),
                Some(THREAD_TRACE),
                true,
                threaded_extra(THREAD_TRACE, "trace-root", true, 2, None),
            ),
            (
                "trace-r1",
                4,
                "UAGENT",
                "Agent",
                "quokka trace entry one".into(),
                Some(THREAD_TRACE),
                false,
                threaded_extra(THREAD_TRACE, "trace-root", false, 2, None),
            ),
            (
                "trace-r2",
                5,
                "UAGENT",
                "Agent",
                "trace entry two".into(),
                Some(THREAD_TRACE),
                false,
                threaded_extra(THREAD_TRACE, "trace-root", false, 2, None),
            ),
            (
                "sys-root",
                6,
                "UBOT",
                "Bot",
                weekly("2026-09-14"),
                Some(THREAD_SYS),
                true,
                threaded_extra(
                    THREAD_SYS,
                    "sys-root",
                    true,
                    2,
                    Some("weekly-definition-thread"),
                ),
            ),
            (
                "sys-answer",
                7,
                "UBOT",
                "Bot",
                "quokka definition answer".into(),
                Some(THREAD_SYS),
                false,
                threaded_extra(THREAD_SYS, "sys-root", false, 2, None),
            ),
            (
                "owner-root",
                9,
                "UBOT",
                "Bot",
                weekly("2026-09-07"),
                Some(THREAD_OWNER),
                true,
                threaded_extra(THREAD_OWNER, "owner-root", true, 2, None),
            ),
            (
                "owner-answer",
                10,
                "UBOT",
                "Bot",
                "definition answer beside the owner".into(),
                Some(THREAD_OWNER),
                false,
                threaded_extra(THREAD_OWNER, "owner-root", false, 2, None),
            ),
            (
                "owner-reply",
                11,
                "UOWNER",
                "Owner",
                "quokka owner intent inside definitions".into(),
                Some(THREAD_OWNER),
                false,
                threaded_extra(THREAD_OWNER, "owner-root", false, 2, None),
            ),
            (
                "alone-root",
                12,
                "UBOT",
                "Bot",
                weekly("2026-08-31"),
                None,
                true,
                threaded_extra(THREAD_ALONE, "alone-root", true, 0, None),
            ),
            (
                "surfaced-root",
                13,
                "UBOT",
                "Bot",
                weekly("2026-08-24"),
                Some(THREAD_SURFACED),
                true,
                threaded_extra(THREAD_SURFACED, "surfaced-root", true, 1, None),
            ),
            (
                "surfaced-r1",
                14,
                "UBOT",
                "Bot",
                "quokka surfaced answer".into(),
                Some(THREAD_SURFACED),
                false,
                threaded_extra(THREAD_SURFACED, "surfaced-root", false, 1, None),
            ),
            (
                "sys-late",
                18,
                "UBOT",
                "Bot",
                "quokka definition late answer".into(),
                Some(THREAD_SYS),
                false,
                threaded_extra(THREAD_SYS, "sys-root", false, 2, None),
            ),
        ];
        seed_messages(&connection, &rows);
        // The index really offers both fixed titles as candidates. A
        // transcript the resolver never met would look exactly like one it
        // classed and then kept, so without this the trace assertions below
        // could pass over ordinary work and say nothing at all.
        for (phrase, root) in [
            ("vibe-talk glossary definitions", "sys-root"),
            ("main session trace", "trace-root"),
        ] {
            let found: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM (SELECT rowid AS r FROM message_fts \
                     WHERE message_fts MATCH ?1) AS f \
                     CROSS JOIN message AS m ON m.row_id = f.r WHERE m.message_id = ?2",
                    rusqlite::params![
                        vibe_talk::cache::search::fts_query(&[phrase.to_owned()]),
                        root
                    ],
                    |row| row.get(0),
                )
                .expect("title candidates");
            assert_eq!(found, 1, "{root} isn't a candidate for {phrase:?}");
        }
        assert!(
            vibe_talk::transcripts::class_of_title("mu main session trace, 2026-09-20 ET")
                .is_some()
        );
        seed_thread(&connection, THREAD_ORDINARY, "ord-root", 1, 2);
        seed_thread(&connection, THREAD_TRACE, "trace-root", 2, 5);
        seed_thread(&connection, THREAD_SYS, "sys-root", 2, 18);
        seed_thread(&connection, THREAD_OWNER, "owner-root", 2, 11);
        seed_thread(&connection, THREAD_SURFACED, "surfaced-root", 1, 14);
        drop(connection);

        // The store knows one thing the copy can't say — a weekly thread
        // already surfaced — beside the synced identity choice above. The
        // answered and unanswered weekly threads have no row here at all.
        let store = dir.path().join("state.sqlite3");
        let connection = rusqlite::Connection::open(&store).expect("store");
        connection
            .execute_batch(
                "CREATE TABLE system_thread (channel_id TEXT NOT NULL, \
                 thread_id TEXT NOT NULL, kind TEXT NOT NULL, source TEXT NOT NULL, \
                 week TEXT, root_message_id TEXT, decided_ms INTEGER NOT NULL, \
                 surfaced_ms INTEGER, PRIMARY KEY (channel_id, thread_id)) STRICT;
                 CREATE TABLE client_settings (key TEXT PRIMARY KEY, \
                 value TEXT NOT NULL, updated_ms INTEGER NOT NULL) STRICT;",
            )
            .expect("store tables");
        connection
            .execute(
                "INSERT INTO system_thread VALUES (?1, ?2, 'glossary_definitions', \
                 'own_record', '2026-08-24', 'surfaced-root', ?3, ?4)",
                rusqlite::params![
                    vibe_talk::testing::WRITE_CHANNEL,
                    THREAD_SURFACED,
                    base_ms() + 13 * HOUR,
                    base_ms() + 15 * HOUR,
                ],
            )
            .expect("surfaced row");
        connection
            .execute(
                "INSERT INTO client_settings VALUES (?1, ?2, 1)",
                rusqlite::params![vibe_talk::own_read::IDENTITY_KEY, r#"{"UOWNER":"human"}"#],
            )
            .expect("identity choice");
        drop(connection);

        let channel = vibe_talk::testing::WRITE_CHANNEL;
        let refs = dir.path().join("short-refs.json");
        std::fs::write(
            &refs,
            format!(
                r#"{{"schema":"agentctl-short-refs/v1","threads":[{{"n":70,"channel":"{channel}","root_ts":"{THREAD_SYS}","root_message":"{THREAD_SYS}"}},{{"n":71,"channel":"{channel}","root_ts":"{THREAD_TRACE}","root_message":"{THREAD_TRACE}"}}],"messages":[]}}"#
            ),
        )
        .expect("short refs");
        let shared = format!(
            "[[channels]]\nid = \"{channel}\"\nlabel = \"lead team\"\n\n\
             [owner]\nuser_ids = [\"UOWNER\"]\n\n\
             [[providers]]\nkey = \"test\"\ncoding_agent_user_ids = [\"UAGENT\"]\n\n\
             [render]\nshort_refs_files = [\"{}\"]\n",
            refs.display()
        );
        let config = dir.path().join("app.toml");
        std::fs::write(
            &config,
            format!("{shared}\n[storage]\npath = \"{}\"\n", store.display()),
        )
        .expect("config");
        let storeless = dir.path().join("storeless.toml");
        std::fs::write(&storeless, &shared).expect("storeless config");
        Self {
            _dir: dir,
            config,
            storeless,
            cache,
        }
    }

    fn args(&self, config: &std::path::Path, extra: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = extra.iter().map(|arg| (*arg).to_owned()).collect();
        out.push("--config".to_owned());
        out.push(config.display().to_string());
        out.push("--cache".to_owned());
        out.push(self.cache.display().to_string());
        out
    }

    async fn search_in(&self, config: &std::path::Path, extra: &[&str]) -> String {
        let options = vibe_talk::read_cli::parse_search(self.args(config, extra))
            .expect("parse search")
            .expect("options");
        vibe_talk::read_cli::search_at(options, now())
            .await
            .expect("search")
    }

    async fn search(&self, extra: &[&str]) -> String {
        self.search_in(&self.config, extra).await
    }

    async fn threads_in(&self, config: &std::path::Path, extra: &[&str]) -> String {
        let common = vibe_talk::read_cli::parse_threads(self.args(config, extra))
            .expect("parse threads")
            .expect("options");
        vibe_talk::read_cli::threads_at(common, now())
            .await
            .expect("threads")
    }

    async fn threads(&self, extra: &[&str]) -> String {
        self.threads_in(&self.config, extra).await
    }

    async fn thread_in(&self, config: &std::path::Path, extra: &[&str]) -> String {
        let options = vibe_talk::read_cli::parse_thread(self.args(config, extra))
            .expect("parse thread")
            .expect("options");
        vibe_talk::read_cli::thread_at(options, now())
            .await
            .expect("thread")
    }

    async fn thread(&self, extra: &[&str]) -> String {
        self.thread_in(&self.config, extra).await
    }

    fn prompts(&self, extra: &[&str]) -> String {
        let options = vibe_talk::prompts::parse(self.args(&self.config, extra))
            .expect("parse prompts")
            .expect("options");
        vibe_talk::prompts::run_at(options, now()).expect("prompts")
    }
}

/// The message ids a JSON answer holds, in the order it printed them.
fn hit_ids(answer: &serde_json::Value) -> Vec<&str> {
    answer["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|hit| hit["message_id"].as_str().expect("message id"))
        .collect()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("json answer")
}

#[tokio::test]
async fn search_hides_system_rows_before_the_limit_and_marks_them_shown() {
    let fixture = SystemFixture::new();

    // Six rows say "quokka" and three of them are infrastructure, the
    // owner's reply included. Hidden, the answer is the other three —
    // a recorded surfaced thread, a transcript entry and ordinary work —
    // in that order, and nothing in it carries a mark.
    let hidden = fixture.search(&["quokka", "--hours", "24"]).await;
    assert!(hidden.contains("· 3 hit(s)\n"), "{hidden}");
    assert!(!hidden.contains("[system:"), "{hidden}");
    let hidden_json = json(&fixture.search(&["quokka", "--hours", "24", "--json"]).await);
    assert_eq!(
        hit_ids(&hidden_json),
        ["surfaced-r1", "trace-r1", "ord-root"]
    );
    assert_eq!(hidden_json["truncated"], false);
    assert!(hidden_json["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .all(|hit| hit["system"].is_null()));

    // Shown, all six stand where they stood and exactly the three system
    // rows are marked, in the whole-message form and in --brief alike.
    let shown = fixture
        .search(&["quokka", "--hours", "24", "--include-system"])
        .await;
    assert!(shown.contains("· 6 hit(s)\n"), "{shown}");
    assert_eq!(
        shown.matches("[system: glossary_definitions]").count(),
        3,
        "{shown}"
    );
    let shown_json = json(
        &fixture
            .search(&["quokka", "--hours", "24", "--include-system", "--json"])
            .await,
    );
    assert_eq!(
        hit_ids(&shown_json),
        [
            "sys-late",
            "surfaced-r1",
            "owner-reply",
            "sys-answer",
            "trace-r1",
            "ord-root"
        ]
    );
    // The stamp comes from the title, since no store row names either
    // weekly thread; the surfaced thread and the transcript aren't system,
    // and JSON says so with the null every absent field here reads as.
    for hit in shown_json["hits"].as_array().expect("hits") {
        let id = hit["message_id"].as_str().expect("id");
        if ["sys-late", "owner-reply", "sys-answer"].contains(&id) {
            assert_eq!(hit["system"]["kind"], "glossary_definitions", "{hit}");
            assert_eq!(hit["system"]["source"], "title", "{hit}");
        } else {
            assert!(hit["system"].is_null(), "{id} isn't system: {hit}");
        }
    }
    let brief = fixture
        .search(&["quokka", "--hours", "24", "--include-system", "--brief"])
        .await;
    assert_eq!(
        brief
            .lines()
            .filter(|line| line.contains("[system: glossary_definitions]"))
            .count(),
        3,
        "{brief}"
    );
    assert!(
        brief
            .lines()
            .any(|line| line.contains("quokka trace entry one") && !line.contains("[system:")),
        "{brief}"
    );

    // The cap is where a filter's place shows. The newest "quokka" row is
    // infrastructure and so are two of the four below it, so a filter
    // behind --limit 3 would answer with one row and call itself
    // truncated. Hidden, the ordinary root at the bottom is in the answer
    // and nothing the caller asked for was left out; shown, the same cap
    // really does cut, which is what makes the first half mean anything.
    let capped = json(
        &fixture
            .search(&["quokka", "--hours", "24", "--limit", "3", "--json"])
            .await,
    );
    assert_eq!(hit_ids(&capped), ["surfaced-r1", "trace-r1", "ord-root"]);
    assert_eq!(capped["truncated"], false);
    let capped_shown = json(
        &fixture
            .search(&[
                "quokka",
                "--hours",
                "24",
                "--limit",
                "3",
                "--include-system",
                "--json",
            ])
            .await,
    );
    assert_eq!(
        hit_ids(&capped_shown),
        ["sys-late", "surfaced-r1", "owner-reply"]
    );
    assert_eq!(capped_shown["truncated"], true);
    let capped_text = fixture
        .search(&["quokka", "--hours", "24", "--limit", "3"])
        .await;
    assert!(
        capped_text.contains("· 3 hit(s)\n") && capped_text.contains("quokka kickoff ordinary"),
        "{capped_text}"
    );

    // Four weekly roots, of which one has surfaced. The unanswered one has
    // no thread column and no thread record, and it hides on the same terms
    // as the answered threads beside it rather than leaking in the shape a
    // weekly root most often takes.
    let titles = json(
        &fixture
            .search(&["glossary", "--hours", "24", "--json"])
            .await,
    );
    assert_eq!(hit_ids(&titles), ["surfaced-root"]);
    let titles_shown = json(
        &fixture
            .search(&["glossary", "--hours", "24", "--include-system", "--json"])
            .await,
    );
    assert_eq!(
        hit_ids(&titles_shown),
        ["surfaced-root", "alone-root", "owner-root", "sys-root"]
    );
    let alone = titles_shown["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .find(|hit| hit["message_id"] == "alone-root")
        .expect("the unanswered root");
    assert!(alone["thread_id"].is_null(), "{alone}");
    assert_eq!(alone["system"]["kind"], "glossary_definitions", "{alone}");
}

#[tokio::test]
async fn threads_lists_a_hidden_thread_nowhere_and_counts_it_shown() {
    let fixture = SystemFixture::new();

    // Five threads have a reply, so five could be listed; the unanswered
    // weekly root isn't one of them in either state, by shape rather than
    // by class.
    let hidden = fixture.threads(&["--hours", "24"]).await;
    assert!(hidden.starts_with("3 thread(s)\n"), "{hidden}");
    for gone in [
        THREAD_SYS,
        THREAD_OWNER,
        THREAD_ALONE,
        "weekly-definition-thread",
    ] {
        assert!(!hidden.contains(gone), "{gone} listed: {hidden}");
    }
    assert!(!hidden.contains("[system:"), "{hidden}");

    // Shown, a weekly thread counts and dates like any other: three
    // messages, the newest of them at 14:00 ET, its slug and short id back
    // where they belong, and one mark on the line. The transcript lists in
    // both states with its own count and time, and never with a mark.
    let shown = fixture
        .threads(&["--hours", "24", "--include-system"])
        .await;
    assert!(shown.starts_with("5 thread(s)\n"), "{shown}");
    assert!(
        shown.contains(&format!(
            "- {THREAD_SYS} · #lead team · 3 message(s) · last 2026-09-20 14:00 ET \
             · weekly-definition-thread · :thread:70 [system: glossary_definitions]\n"
        )),
        "{shown}"
    );
    assert_eq!(
        shown.matches("[system: glossary_definitions]").count(),
        2,
        "{shown}"
    );
    for (label, answer) in [("hidden", &hidden), ("shown", &shown)] {
        assert!(
            answer.contains(&format!(
                "- {THREAD_TRACE} · #lead team · 3 message(s) · last 2026-09-20 01:00 ET \
                 · :thread:71\n"
            )),
            "the trace under {label}: {answer}"
        );
        assert!(!answer.contains(THREAD_ALONE), "{label}: {answer}");
    }

    // Newest activity first in both, with the counts beside the ids, since
    // a list that greps clean can still be counting infrastructure.
    let listed = |answer: &serde_json::Value| -> Vec<(String, i64, bool)> {
        answer["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .map(|row| {
                (
                    row["thread_id"].as_str().expect("id").to_owned(),
                    row["message_count"].as_i64().expect("count"),
                    !row["system"].is_null(),
                )
            })
            .collect()
    };
    let hidden_json = json(&fixture.threads(&["--hours", "24", "--json"]).await);
    assert_eq!(
        listed(&hidden_json),
        [
            (THREAD_SURFACED.to_owned(), 2, false),
            (THREAD_TRACE.to_owned(), 3, false),
            (THREAD_ORDINARY.to_owned(), 2, false),
        ]
    );
    assert_eq!(hidden_json["truncated"], false);
    let shown_json = json(
        &fixture
            .threads(&["--hours", "24", "--include-system", "--json"])
            .await,
    );
    assert_eq!(
        listed(&shown_json),
        [
            (THREAD_SYS.to_owned(), 3, true),
            (THREAD_SURFACED.to_owned(), 2, false),
            (THREAD_OWNER.to_owned(), 3, true),
            (THREAD_TRACE.to_owned(), 3, false),
            (THREAD_ORDINARY.to_owned(), 2, false),
        ]
    );
    let sys = &shown_json["threads"][0];
    assert_eq!(sys["last_activity_ms"], base_ms() + 18 * HOUR);
    assert_eq!(sys["last_et"], "2026-09-20 14:00 ET");
    assert_eq!(sys["slug"], "weekly-definition-thread");
    assert_eq!(sys["short_id"], ":thread:70");
    assert_eq!(sys["system"]["kind"], "glossary_definitions");
    assert_eq!(sys["system"]["source"], "title");

    // A hidden thread spends no place under the cap either. The weekly
    // thread is the most recently active of the five, so --limit 3 hidden
    // holds every thread the caller asked for and isn't truncated, while
    // the same cap shown cuts the transcript and ordinary work off.
    let capped = json(
        &fixture
            .threads(&["--hours", "24", "--limit", "3", "--json"])
            .await,
    );
    assert_eq!(listed(&capped), listed(&hidden_json));
    assert_eq!(capped["truncated"], false);
    let capped_shown = json(
        &fixture
            .threads(&[
                "--hours",
                "24",
                "--limit",
                "3",
                "--include-system",
                "--json",
            ])
            .await,
    );
    assert_eq!(
        listed(&capped_shown)
            .iter()
            .map(|(id, _, _)| id.as_str())
            .collect::<Vec<_>>(),
        [THREAD_SYS, THREAD_SURFACED, THREAD_OWNER]
    );
    assert_eq!(capped_shown["truncated"], true);
    let capped_text = fixture.threads(&["--hours", "24", "--limit", "3"]).await;
    assert!(
        capped_text.starts_with("3 thread(s)\n") && !capped_text.contains("more below"),
        "{capped_text}"
    );
}

#[tokio::test]
async fn naming_a_system_thread_notices_until_the_flag_opens_it_whole() {
    let fixture = SystemFixture::new();
    let notice = format!("Thread {THREAD_SYS} · system thread: pass --include-system to open it\n");

    // Every name the command takes answers the same notice and nothing
    // else. The slug and the number are worth their own rows here, since a
    // reference the caller typed is exactly what an answer echoes back by
    // accident, and neither the count nor the channel nor the window is a
    // fact somebody who didn't ask for infrastructure gets to learn.
    for reference in [THREAD_SYS, "weekly-definition-thread", ":thread:70", "70"] {
        let answer = fixture.thread(&[reference]).await;
        assert_eq!(answer, notice, "{reference}");
        for leak in [
            "weekly-definition-thread",
            ":thread:70",
            "lead team",
            vibe_talk::testing::WRITE_CHANNEL,
            "3 message(s)",
            "quokka",
            "2026-09-20",
            "week of",
        ] {
            assert!(
                !answer.contains(leak),
                "{reference} leaked {leak}: {answer}"
            );
        }
    }
    // Terms don't open it either, and a window doesn't narrow the notice
    // into a count.
    assert_eq!(fixture.thread(&[THREAD_SYS, "quokka"]).await, notice);
    assert_eq!(fixture.thread(&[THREAD_SYS, "--hours", "24"]).await, notice);

    // JSON carries the notice and a thread id, in a shape with nowhere for
    // a slug, a channel or a count to hide: four keys, no hits, and no
    // truncation, because nothing was cut short.
    let text = fixture
        .thread(&["weekly-definition-thread", "--json"])
        .await;
    let answer = json(&text);
    let mut keys: Vec<&str> = answer
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["hits", "notice", "thread_id", "truncated"]);
    assert_eq!(answer["thread_id"], THREAD_SYS);
    assert_eq!(answer["hits"].as_array().expect("hits").len(), 0);
    assert_eq!(answer["truncated"], false);
    assert_eq!(
        answer["notice"],
        format!("Thread {THREAD_SYS} · system thread: pass --include-system to open it")
    );
    for leak in [
        "weekly-definition-thread",
        ":thread:70",
        "lead team",
        "quokka",
    ] {
        assert!(!text.contains(leak), "JSON leaked {leak}: {text}");
    }

    // Shown, the thread opens whole by any of its names: root and both
    // answers, oldest first, three marks, and the identity the notice
    // withheld now standing in the answer.
    for reference in [THREAD_SYS, "weekly-definition-thread", ":thread:70"] {
        let opened = fixture.thread(&[reference, "--include-system"]).await;
        assert!(
            opened.starts_with(&format!(
                "Thread {THREAD_SYS} (whole cached thread) · 3 message(s)\n"
            )),
            "{reference}: {opened}"
        );
        let root = opened.find("week of 2026-09-14").expect("root");
        let answer_at = opened.find("quokka definition answer").expect("answer");
        let late = opened.find("quokka definition late answer").expect("late");
        assert!(root < answer_at && answer_at < late, "{opened}");
        assert_eq!(
            opened.matches("[system: glossary_definitions]").count(),
            3,
            "{opened}"
        );
        assert!(opened.contains("weekly-definition-thread"), "{opened}");
        assert!(opened.contains(":thread:70"), "{opened}");
    }
    let opened_json = json(
        &fixture
            .thread(&[THREAD_SYS, "--include-system", "--json"])
            .await,
    );
    assert!(opened_json["notice"].is_null(), "{opened_json}");
    assert_eq!(
        hit_ids(&opened_json),
        ["sys-root", "sys-answer", "sys-late"]
    );
    assert!(opened_json["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .all(|hit| hit["system"]["kind"] == "glossary_definitions"));
    // Searching inside it works on the same terms once it's open.
    let searched = fixture
        .thread(&[THREAD_SYS, "late", "--include-system"])
        .await;
    assert!(searched.contains("· 1 message(s)\n"), "{searched}");
    assert!(!searched.contains("week of"), "{searched}");

    // The unanswered root notices and opens the same way, in the thread
    // only its `extra` names.
    let alone = fixture.thread(&[THREAD_ALONE]).await;
    assert_eq!(
        alone,
        format!("Thread {THREAD_ALONE} · system thread: pass --include-system to open it\n")
    );
    let alone_shown = fixture.thread(&[THREAD_ALONE, "--include-system"]).await;
    assert!(alone_shown.contains("· 1 message(s)\n"), "{alone_shown}");
    assert!(alone_shown.contains("week of 2026-08-31"), "{alone_shown}");
    assert_eq!(
        alone_shown
            .matches("[system: glossary_definitions]")
            .count(),
        1,
        "{alone_shown}"
    );

    // A transcript opens in both states, root and both entries, since only
    // the system class is filtered here and naming a trace is the most
    // direct way anyone has to read one.
    for args in [
        vec![THREAD_TRACE],
        vec![THREAD_TRACE, "--include-system"],
        vec![":thread:71"],
    ] {
        let trace = fixture.thread(&args).await;
        assert!(
            trace.starts_with(&format!(
                "Thread {THREAD_TRACE} (whole cached thread) · 3 message(s)\n"
            )),
            "{args:?}: {trace}"
        );
        for kept in [
            "mu main session trace, 2026-09-20 ET",
            "quokka trace entry one",
            "trace entry two",
        ] {
            assert!(trace.contains(kept), "{args:?} lost {kept}: {trace}");
        }
        assert!(!trace.contains("[system:"), "{args:?}: {trace}");
        assert!(
            !trace.contains("pass --include-system"),
            "{args:?}: {trace}"
        );
    }

    // A thread the store recorded as surfaced is ordinary, so it opens
    // unasked and unmarked beside the ones that notice.
    let surfaced = fixture.thread(&[THREAD_SURFACED]).await;
    assert!(surfaced.contains("· 2 message(s)\n"), "{surfaced}");
    assert!(surfaced.contains("week of 2026-08-24"), "{surfaced}");
    assert!(!surfaced.contains("[system:"), "{surfaced}");

    // --mine inside a hidden thread shows the owner's own reply and nothing
    // around it, unmarked, with no flag and no notice.
    let mine = fixture.thread(&[THREAD_OWNER, "--mine"]).await;
    assert!(mine.contains("· 1 message(s)\n"), "{mine}");
    assert!(
        mine.contains("quokka owner intent inside definitions"),
        "{mine}"
    );
    for gone in ["week of", "definition answer beside the owner", "[system:"] {
        assert!(!mine.contains(gone), "{gone} in a --mine read: {mine}");
    }
    let mine_json = json(&fixture.thread(&[THREAD_OWNER, "--mine", "--json"]).await);
    assert_eq!(hit_ids(&mine_json), ["owner-reply"]);
    assert!(mine_json["notice"].is_null(), "{mine_json}");
    assert!(mine_json["hits"][0]["system"].is_null(), "{mine_json}");
}

#[tokio::test]
async fn prompts_and_every_mine_form_show_a_reply_no_search_will() {
    let fixture = SystemFixture::new();

    // First, that the reply really is in a hidden thread. Without this the
    // table below could be passing over a thread surfacing had already made
    // ordinary, which would prove the exemption nowhere at all.
    let ordinary = fixture.search(&["quokka", "--hours", "24"]).await;
    assert!(
        !ordinary.contains("owner intent"),
        "the fixture's owner thread surfaced, so this test proves nothing: {ordinary}"
    );
    assert_eq!(
        fixture.thread(&[THREAD_OWNER]).await,
        format!("Thread {THREAD_OWNER} · system thread: pass --include-system to open it\n")
    );
    assert!(
        !fixture
            .threads(&["--hours", "24"])
            .await
            .contains(THREAD_OWNER),
        "a hidden thread listed"
    );

    // `prompts` beside all four forms of `search --mine`, in one table
    // because the trap was a blanket filter that three of them would have
    // gone through while the plain one kept answering through `prompts`.
    // Plain with no terms delegates to `prompts`; --json, --brief and terms
    // each take the reader's own query, and none of them classes anything.
    let answers: Vec<(&str, String)> = vec![
        ("prompts", fixture.prompts(&["--hours", "24"])),
        (
            "search --mine",
            fixture.search(&["--mine", "--hours", "24"]).await,
        ),
        (
            "search --mine --json",
            fixture.search(&["--mine", "--hours", "24", "--json"]).await,
        ),
        (
            "search --mine --brief",
            fixture
                .search(&["--mine", "--hours", "24", "--brief"])
                .await,
        ),
        (
            "search quokka --mine",
            fixture.search(&["quokka", "--mine", "--hours", "24"]).await,
        ),
    ];
    for (form, answer) in &answers {
        assert!(
            answer.contains("quokka owner intent inside definitions"),
            "{form} lost the owner's reply: {answer}"
        );
        // His words alone, unmarked: the exemption isn't a way to read the
        // infrastructure around them, and a mark would tell one form's
        // caller something another's didn't learn.
        for gone in [
            "definition answer beside the owner",
            "week of",
            "[system:",
            "glossary_definitions",
        ] {
            assert!(!answer.contains(gone), "{form} carried {gone}: {answer}");
        }
    }
    // The two plain forms still agree line for line, hidden thread included.
    assert_eq!(answers[0].1, answers[1].1, "prompts == search --mine");
    assert!(
        answers[0].1.contains("· 1 owner message(s)\n"),
        "{}",
        answers[0].1
    );
    assert!(answers[3].1.contains("· 1 hit(s)\n"), "{}", answers[3].1);
    assert!(answers[4].1.contains("· 1 hit(s)\n"), "{}", answers[4].1);

    // The JSON form's numbers, and the thread the reply stands in: showing
    // his words doesn't have to pretend they stood nowhere.
    let mine = json(&answers[2].1);
    assert_eq!(hit_ids(&mine), ["owner-reply"]);
    assert_eq!(mine["truncated"], false);
    assert_eq!(mine["hits"][0]["thread_id"], THREAD_OWNER);
    assert_eq!(mine["hits"][0]["author_id"], "UOWNER");
    assert!(mine["hits"][0]["system"].is_null(), "{mine}");

    // Terms with --json and --brief, and the flag beside --mine, which has
    // nothing to do: an exemption that only held for the spellings somebody
    // remembered to test would be a condition rather than a shape.
    for args in [
        vec!["quokka", "--mine", "--json"],
        vec!["quokka", "--mine", "--brief"],
        vec!["quokka", "--mine", "--include-system"],
        vec!["--mine", "--include-system", "--json"],
    ] {
        let mut full = args.clone();
        full.extend(["--hours", "24"]);
        let answer = fixture.search(&full).await;
        assert!(
            answer.contains("quokka owner intent inside definitions"),
            "{args:?}: {answer}"
        );
        assert!(!answer.contains("[system:"), "{args:?}: {answer}");
        assert!(
            !answer.contains("glossary_definitions"),
            "{args:?}: {answer}"
        );
    }

    // `prompts --json` too, and its refusal of the flag: a command that's
    // never filtered has no flag to offer.
    let prompts_json = json(&fixture.prompts(&["--hours", "24", "--json"]));
    assert_eq!(
        prompts_json["messages"].as_array().expect("messages").len(),
        1
    );
    assert_eq!(prompts_json["messages"][0]["message_id"], "owner-reply");
    assert_eq!(prompts_json["messages"][0]["thread_id"], THREAD_OWNER);
    assert_eq!(
        prompts_json["incomplete"]
            .as_array()
            .expect("incomplete")
            .len(),
        0,
        "{prompts_json}"
    );
    assert!(vibe_talk::prompts::parse(["--include-system".to_owned()]).is_err());
}

#[tokio::test]
async fn no_store_still_classes_a_title_only_thread() {
    let fixture = SystemFixture::new();
    let config = &fixture.storeless;

    // The same cache with no [storage] at all. Nothing recorded either
    // weekly thread in the first place, so the fixed title and the copy are
    // the whole evidence and the answer doesn't change where they stand:
    // hidden unasked, marked when asked for, and a notice by name.
    //
    // Two threads do move, and the numbers below say so rather than
    // avoiding them. The thread the store had surfaced is system again
    // here, because a file that never held that decision can't remember it,
    // and the thread holding the owner's reply surfaces, because the synced
    // identity choice that held it back stood in the store too. An offline
    // reader re-deriving what it can is the design; pretending the two
    // configurations answer alike wouldn't be.
    let hidden = json(
        &fixture
            .search_in(config, &["quokka", "--hours", "24", "--json"])
            .await,
    );
    assert_eq!(hit_ids(&hidden), ["owner-reply", "trace-r1", "ord-root"]);
    let shown_text = fixture
        .search_in(config, &["quokka", "--hours", "24", "--include-system"])
        .await;
    assert!(shown_text.contains("· 6 hit(s)\n"), "{shown_text}");
    assert_eq!(
        shown_text.matches("[system: glossary_definitions]").count(),
        3,
        "{shown_text}"
    );
    let titles = json(
        &fixture
            .search_in(config, &["glossary", "--hours", "24", "--json"])
            .await,
    );
    assert_eq!(hit_ids(&titles), ["owner-root"]);
    let titles_shown = json(
        &fixture
            .search_in(
                config,
                &["glossary", "--hours", "24", "--include-system", "--json"],
            )
            .await,
    );
    assert_eq!(
        hit_ids(&titles_shown),
        ["surfaced-root", "alone-root", "owner-root", "sys-root"]
    );

    let listed = fixture.threads_in(config, &["--hours", "24"]).await;
    assert!(listed.starts_with("3 thread(s)\n"), "{listed}");
    assert!(!listed.contains(THREAD_SYS), "{listed}");
    assert!(listed.contains(THREAD_TRACE), "{listed}");
    let listed_shown = fixture
        .threads_in(config, &["--hours", "24", "--include-system"])
        .await;
    assert!(listed_shown.starts_with("5 thread(s)\n"), "{listed_shown}");
    assert!(
        listed_shown.lines().any(|line| line.contains(THREAD_SYS)
            && line.contains("3 message(s)")
            && line.contains("[system: glossary_definitions]")),
        "{listed_shown}"
    );

    for reference in [THREAD_SYS, THREAD_ALONE] {
        assert_eq!(
            fixture.thread_in(config, &[reference]).await,
            format!("Thread {reference} · system thread: pass --include-system to open it\n"),
            "{reference}"
        );
    }
    let opened = fixture
        .thread_in(config, &[THREAD_SYS, "--include-system"])
        .await;
    assert!(opened.contains("· 3 message(s)\n"), "{opened}");
    assert!(opened.contains("week of 2026-09-14"), "{opened}");
    assert_eq!(
        opened.matches("[system: glossary_definitions]").count(),
        3,
        "{opened}"
    );
    // And the trace still opens, since its class came from the copy too.
    let trace = fixture.thread_in(config, &[THREAD_TRACE]).await;
    assert!(trace.contains("· 3 message(s)\n"), "{trace}");
    assert!(!trace.contains("[system:"), "{trace}");
}

/// A storeless fixture over a cache a test seeds itself, for shapes the
/// shared fourteen rows don't hold. Title and record are the whole
/// evidence, which is what keeps a join under test.
fn custom_system_fixture(
    tag: &str,
    channels_toml: &str,
    refs: &str,
    seed: impl FnOnce(&rusqlite::Connection),
) -> SystemFixture {
    let dir = vibe_talk::testing::TempDir::new(tag);
    let cache = dir.path().join("cache.sqlite3");
    let connection = create_cache(&cache);
    seed(&connection);
    drop(connection);
    let refs_path = dir.path().join("short-refs.json");
    std::fs::write(&refs_path, refs).expect("short refs");
    let config = dir.path().join("app.toml");
    std::fs::write(
        &config,
        format!(
            "{channels_toml}\n[owner]\nuser_ids = [\"UOWNER\"]\n\n\
             [[providers]]\nkey = \"test\"\ncoding_agent_user_ids = [\"UAGENT\"]\n\n\
             [render]\nshort_refs_files = [\"{}\"]\n",
            refs_path.display()
        ),
    )
    .expect("config");
    SystemFixture {
        _dir: dir,
        storeless: config.clone(),
        config,
        cache,
    }
}

/// The refusal a thread reference earned, in its own words.
async fn thread_error(fixture: &SystemFixture, extra: &[&str]) -> String {
    let options = vibe_talk::read_cli::parse_thread(fixture.args(&fixture.config, extra))
        .expect("parse thread")
        .expect("options");
    vibe_talk::read_cli::thread_at(options, now())
        .await
        .expect_err("the reference refused")
        .to_string()
}

#[tokio::test]
async fn a_root_only_its_record_joins_opens_and_counts_with_its_thread() {
    // `#3468` review: a weekly root, a trace root and an ordinary root
    // the listing used to place from fewer places than the server does.
    // The bare roots name no thread anywhere — NULL column and
    // `plain_extra()`, with `is_root` false because that's the shape the
    // writer leaves for a message a provider gave no thread to — while a
    // reply names the thread in both its column and its `extra`, and
    // `seed_thread` writes the record a reply derives. The ordinary root
    // stands in its `extra` alone beside them.
    //
    // Classification already knew these joins, so search hid the weekly
    // root and its replies and the notice answered without the flag. The
    // thread read asked the `extra` alone and the thread list counted
    // rows with a thread column alone, so an opened thread came back
    // without the root that started it, counted the same wrong way in
    // both answers. That last part is why three is asserted before the
    // two answers are compared with each other: dropping the same row,
    // they'd have agreed perfectly.
    const THREAD_BARE: &str = "1730000800.000900";
    const THREAD_BARE_TRACE: &str = "1730000800.001000";
    const THREAD_EXTRA: &str = "1730000800.001100";
    let channel = vibe_talk::testing::WRITE_CHANNEL;
    let fixture = custom_system_fixture(
        "readcli-bare-root",
        &format!("[[channels]]\nid = \"{channel}\"\nlabel = \"lead team\"\n"),
        r#"{"schema":"agentctl-short-refs/v1","threads":[],"messages":[]}"#,
        |connection| {
            let rows: [Seed; 9] = [
                (
                    "ord-plain",
                    1,
                    "UOTHER",
                    "Other",
                    "quokka ordinary work".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "bare-trace-root",
                    3,
                    "UAGENT",
                    "Agent",
                    "mu main session trace, 2026-09-20 ET".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "bare-trace-r1",
                    4,
                    "UAGENT",
                    "Agent",
                    "bare trace entry one".into(),
                    Some(THREAD_BARE_TRACE),
                    false,
                    threaded_extra(THREAD_BARE_TRACE, "bare-trace-root", false, 2, None),
                ),
                (
                    "bare-trace-r2",
                    5,
                    "UAGENT",
                    "Agent",
                    "bare trace entry two".into(),
                    Some(THREAD_BARE_TRACE),
                    false,
                    threaded_extra(THREAD_BARE_TRACE, "bare-trace-root", false, 2, None),
                ),
                (
                    "bare-root",
                    6,
                    "UBOT",
                    "Bot",
                    vibe_talk::system_threads::glossary_definition_title("2026-09-14"),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "bare-answer",
                    7,
                    "UBOT",
                    "Bot",
                    "quokka bare definition answer".into(),
                    Some(THREAD_BARE),
                    false,
                    threaded_extra(THREAD_BARE, "bare-root", false, 2, None),
                ),
                (
                    "bare-late",
                    8,
                    "UBOT",
                    "Bot",
                    "bare definition late answer".into(),
                    Some(THREAD_BARE),
                    false,
                    threaded_extra(THREAD_BARE, "bare-root", false, 2, None),
                ),
                (
                    "extra-root",
                    10,
                    "UOTHER",
                    "Other",
                    "ordinary root in its extra alone".into(),
                    None,
                    true,
                    threaded_extra(THREAD_EXTRA, "extra-root", true, 1, Some("extra-topic")),
                ),
                (
                    "extra-r1",
                    11,
                    "UOTHER",
                    "Other",
                    "ordinary reply beside it".into(),
                    Some(THREAD_EXTRA),
                    false,
                    threaded_extra(THREAD_EXTRA, "extra-root", false, 1, None),
                ),
            ];
            seed_messages(connection, &rows);
            seed_thread(connection, THREAD_BARE, "bare-root", 2, 8);
            seed_thread(connection, THREAD_BARE_TRACE, "bare-trace-root", 2, 5);
            // No record for THREAD_EXTRA, on purpose (`#3468` review):
            // with one standing beside it, this root proved the record
            // placement twice and the `extra` placement not at all.
        },
    );

    // Controls: classification reached the record's join. Search hides
    // the replies and the bare root alike, shows the root marked when
    // asked, and naming the thread notices instead of opening it.
    // Without these, a missing root below could just mean nothing
    // classed the thread.
    let hidden_search = fixture.search(&["quokka", "--hours", "24", "--json"]).await;
    let hidden_titles = fixture
        .search(&["glossary", "--hours", "24", "--json"])
        .await;
    let shown_titles = fixture
        .search(&["glossary", "--hours", "24", "--include-system", "--json"])
        .await;
    assert_eq!(hit_ids(&json(&hidden_search)), ["ord-plain"]);
    assert!(hit_ids(&json(&hidden_titles)).is_empty(), "{hidden_titles}");
    assert_eq!(hit_ids(&json(&shown_titles)), ["bare-root"]);
    assert_eq!(
        json(&shown_titles)["hits"][0]["system"]["kind"],
        "glossary_definitions",
        "{shown_titles}"
    );
    // Display still follows the column, so the root prints threadless in
    // a search even where its thread now places it.
    assert!(json(&shown_titles)["hits"][0]["thread_id"].is_null());
    assert_eq!(
        fixture.thread(&[THREAD_BARE]).await,
        format!("Thread {THREAD_BARE} · system thread: pass --include-system to open it\n")
    );

    // Opened, the thread is the whole cached thread: the root first,
    // then both answers, and three marks.
    let opened = fixture.thread(&[THREAD_BARE, "--include-system"]).await;
    let opened_json = json(
        &fixture
            .thread(&[THREAD_BARE, "--include-system", "--json"])
            .await,
    );
    assert_eq!(
        hit_ids(&opened_json),
        ["bare-root", "bare-answer", "bare-late"],
        "the opened thread didn't print its record-only root first: {opened}"
    );
    assert!(opened_json["notice"].is_null(), "{opened_json}");
    // The command placed the bare root in the thread it's printing, so
    // JSON says so (`#3468` review): the named thread rather than the
    // NULL column, and a root the record knows of rather than the flag
    // a provider that gave it no thread never set.
    assert_eq!(
        opened_json["hits"][0]["thread_id"], THREAD_BARE,
        "{opened_json}"
    );
    assert_eq!(opened_json["hits"][0]["is_root"], true, "{opened_json}");
    assert_eq!(opened_json["hits"][1]["is_root"], false, "{opened_json}");
    assert!(
        opened.starts_with(&format!(
            "Thread {THREAD_BARE} (whole cached thread) · 3 message(s)\n"
        )),
        "{opened}"
    );
    let root_at = opened.find("week of 2026-09-14").expect("the root printed");
    let answer_at = opened
        .find("quokka bare definition answer")
        .expect("the answer printed");
    assert!(root_at < answer_at, "{opened}");
    assert_eq!(
        opened.matches("[system: glossary_definitions]").count(),
        3,
        "{opened}"
    );

    // A trace root joined the same way opens in both states, root first,
    // since naming a trace is the most direct way anyone has to read one.
    for args in [
        vec![THREAD_BARE_TRACE],
        vec![THREAD_BARE_TRACE, "--include-system"],
    ] {
        let trace = fixture.thread(&args).await;
        assert!(
            trace.starts_with(&format!(
                "Thread {THREAD_BARE_TRACE} (whole cached thread) · 3 message(s)\n"
            )),
            "{args:?}: {trace}"
        );
        let root_at = trace
            .find("mu main session trace")
            .expect("the trace root printed");
        let entry_at = trace
            .find("bare trace entry one")
            .expect("the entry printed");
        assert!(root_at < entry_at, "{trace}");
        assert!(!trace.contains("[system:"), "{trace}");
    }

    // The ordinary root's slug names its thread too, where only its long
    // id could before: the slugs place a root from the same three places.
    let extra = fixture.thread(&["extra-topic"]).await;
    assert!(extra.contains("· 2 message(s)\n"), "{extra}");
    assert!(
        extra.contains("ordinary root in its extra alone"),
        "{extra}"
    );
    let extra_json = json(&fixture.thread(&[THREAD_EXTRA, "--json"]).await);
    assert_eq!(
        hit_ids(&extra_json),
        ["extra-root", "extra-r1"],
        "{extra_json}"
    );
    assert_eq!(
        extra_json["hits"][0]["thread_id"], THREAD_EXTRA,
        "{extra_json}"
    );
    assert_eq!(extra_json["hits"][0]["is_root"], true, "{extra_json}");

    // The list counts every placed row. Three first, on purpose, and
    // only then the agreement with what the thread printed.
    let listed_json = json(
        &fixture
            .threads(&["--hours", "24", "--include-system", "--json"])
            .await,
    );
    let threads = listed_json["threads"].as_array().expect("threads");
    assert_eq!(threads.len(), 3, "{listed_json}");
    let counted = |thread: &str| {
        threads
            .iter()
            .find(|row| row["thread_id"] == thread)
            .unwrap_or_else(|| panic!("{thread} listed: {listed_json}"))["message_count"]
            .as_i64()
            .expect("count")
    };
    assert_eq!(
        counted(THREAD_BARE),
        3,
        "threads counted a root and two replies as something else: {listed_json}"
    );
    assert_eq!(
        usize::try_from(counted(THREAD_BARE)).expect("a small count"),
        hit_ids(&opened_json).len(),
        "the list and the opened thread disagree about the same thread"
    );
    assert_eq!(counted(THREAD_BARE_TRACE), 3, "{listed_json}");
    assert_eq!(counted(THREAD_EXTRA), 2, "{listed_json}");
    let weekly = threads
        .iter()
        .find(|row| row["thread_id"] == THREAD_BARE)
        .expect("the weekly thread");
    assert_eq!(weekly["system"]["kind"], "glossary_definitions");

    // Hidden, the weekly thread goes whole while the trace and the
    // ordinary thread keep their placed counts.
    let hidden_list = json(&fixture.threads(&["--hours", "24", "--json"]).await);
    let hidden_ids: Vec<&str> = hidden_list["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .map(|row| row["thread_id"].as_str().expect("id"))
        .collect();
    assert_eq!(hidden_ids, [THREAD_EXTRA, THREAD_BARE_TRACE]);
}

#[tokio::test]
async fn resolution_classes_first_so_a_hidden_candidate_spends_no_count() {
    // `#3468` review. Resolving before classing named channels,
    // providers and thread ids for every candidate in its ambiguity
    // errors, hidden ones included, and a slug shared by an ordinary
    // thread and a weekly one revealed the count the notice withholds.
    // Beside it stood an oracle: a long id outside the `--channel`
    // selection resolves on purpose, yet the listing filtered by the
    // selection anyway, so a hidden thread answered the notice where an
    // ordinary one answered empty.
    const ORD_SHARED: &str = "1730000900.000100";
    const SYS_SHARED: &str = "1730000900.000200";
    const ORD_A: &str = "1730000900.000300";
    const ORD_B: &str = "1730000900.000400";
    const SYS_NUMBER: &str = "1730000900.000500";
    const LONG: &str = "1730000900.000600";
    const SYS_HIDDEN_A: &str = "1730000900.000700";
    const SYS_HIDDEN_B: &str = "1730000900.000800";
    const OTHER: &str = "3333333333";
    const THIRD: &str = "4444444444";
    let channel = vibe_talk::testing::WRITE_CHANNEL;
    // One answered thread: its root, slugged where a slug is the point,
    // and one reply.
    #[allow(clippy::too_many_arguments)]
    fn thread_rows(
        root: &'static str,
        reply: &'static str,
        hour: i64,
        author: &'static str,
        thread: &'static str,
        root_content: String,
        reply_content: &'static str,
        slug: Option<&'static str>,
    ) -> [Seed; 2] {
        let name = if author == "UBOT" { "Bot" } else { "Other" };
        [
            (
                root,
                hour,
                author,
                name,
                root_content,
                Some(thread),
                true,
                threaded_extra(thread, root, true, 1, slug),
            ),
            (
                reply,
                hour + 1,
                author,
                name,
                reply_content.into(),
                Some(thread),
                false,
                threaded_extra(thread, root, false, 1, None),
            ),
        ]
    }
    let weekly = vibe_talk::system_threads::glossary_definition_title;
    let refs = format!(
        r#"{{"schema":"agentctl-short-refs/v1","threads":[
            {{"n":80,"channel":"{channel}","root_ts":"{ORD_A}"}},
            {{"n":80,"channel":"{OTHER}","root_ts":"{ORD_B}"}},
            {{"n":80,"channel":"{THIRD}","root_ts":"{SYS_NUMBER}"}}],"messages":[]}}"#
    );
    let fixture = custom_system_fixture(
        "readcli-resolution",
        &format!(
            "[[channels]]\nid = \"{channel}\"\nlabel = \"lead team\"\n\n\
             [[channels]]\nid = \"{OTHER}\"\nlabel = \"other team\"\n\n\
             [[channels]]\nid = \"{THIRD}\"\nlabel = \"third team\"\n"
        ),
        &refs,
        |connection| {
            for (chan, id) in [(2, OTHER), (3, THIRD)] {
                connection
                    .execute(
                        "INSERT INTO channel (chan, provider_key, channel_id) \
                         VALUES (?1, 'test', ?2)",
                        rusqlite::params![chan, id],
                    )
                    .expect("channel");
            }
            let here: Vec<Seed> = [
                thread_rows(
                    "ord-shared-root",
                    "ord-shared-r1",
                    1,
                    "UOTHER",
                    ORD_SHARED,
                    "ordinary shared topic".into(),
                    "ordinary shared reply",
                    Some("shared-topic"),
                ),
                thread_rows(
                    "ord-a-root",
                    "ord-a-r1",
                    3,
                    "UOTHER",
                    ORD_A,
                    "ordinary numbered a".into(),
                    "numbered a reply",
                    None,
                ),
                thread_rows(
                    "long-ord-root",
                    "long-ord-r1",
                    5,
                    "UOTHER",
                    LONG,
                    "ordinary long id".into(),
                    "long id reply",
                    None,
                ),
                thread_rows(
                    "hidden-a-root",
                    "hidden-a-r1",
                    7,
                    "UBOT",
                    SYS_HIDDEN_A,
                    weekly("2026-08-24"),
                    "hidden a answer",
                    Some("hidden-topic"),
                ),
            ]
            .into_iter()
            .flatten()
            .collect();
            seed_messages_in(connection, 1, &here);
            let other: Vec<Seed> = [
                thread_rows(
                    "sys-shared-root",
                    "sys-shared-r1",
                    1,
                    "UBOT",
                    SYS_SHARED,
                    weekly("2026-09-14"),
                    "weekly shared answer",
                    Some("shared-topic"),
                ),
                thread_rows(
                    "ord-b-root",
                    "ord-b-r1",
                    3,
                    "UOTHER",
                    ORD_B,
                    "ordinary numbered b".into(),
                    "numbered b reply",
                    None,
                ),
                thread_rows(
                    "hidden-b-root",
                    "hidden-b-r1",
                    7,
                    "UBOT",
                    SYS_HIDDEN_B,
                    weekly("2026-08-17"),
                    "hidden b answer",
                    Some("hidden-topic"),
                ),
            ]
            .into_iter()
            .flatten()
            .collect();
            seed_messages_in(connection, 2, &other);
            let third: Vec<Seed> = [
                thread_rows(
                    "sys-number-root",
                    "sys-number-r1",
                    3,
                    "UBOT",
                    SYS_NUMBER,
                    weekly("2026-09-07"),
                    "weekly numbered answer",
                    None,
                ),
                thread_rows(
                    "long-sys-root",
                    "long-sys-r1",
                    5,
                    "UBOT",
                    LONG,
                    weekly("2026-08-31"),
                    "weekly long answer",
                    None,
                ),
            ]
            .into_iter()
            .flatten()
            .collect();
            seed_messages_in(connection, 3, &third);
            for (chan, thread, root, last) in [
                (1, ORD_SHARED, "ord-shared-root", 2),
                (1, ORD_A, "ord-a-root", 4),
                (1, LONG, "long-ord-root", 6),
                (1, SYS_HIDDEN_A, "hidden-a-root", 8),
                (2, SYS_SHARED, "sys-shared-root", 2),
                (2, ORD_B, "ord-b-root", 4),
                (2, SYS_HIDDEN_B, "hidden-b-root", 8),
                (3, SYS_NUMBER, "sys-number-root", 4),
                (3, LONG, "long-sys-root", 6),
            ] {
                seed_thread_in(connection, chan, thread, root, 1, last);
            }
        },
    );

    // A shared slug opens the ordinary thread: the weekly one beside it
    // spends no place in a count, and nothing about it stands in the
    // answer. Shown, both are the caller's and the error counts them.
    let opened = fixture.thread(&["shared-topic"]).await;
    assert!(
        opened.starts_with(&format!("Thread {ORD_SHARED} (whole cached thread)")),
        "{opened}"
    );
    assert!(opened.contains("ordinary shared reply"), "{opened}");
    for gone in [SYS_SHARED, "weekly shared", "week of"] {
        assert!(!opened.contains(gone), "{gone} leaked: {opened}");
    }
    let shown = thread_error(&fixture, &["shared-topic", "--include-system"]).await;
    assert!(
        shown.contains("slug \"shared-topic\" names 2 threads"),
        "{shown}"
    );
    // Narrowed to the weekly thread's own channel, the name is exact
    // again, and an exact hidden name notices rather than opening.
    assert_eq!(
        fixture
            .thread(&["shared-topic", "--channel", "other team"])
            .await,
        format!("Thread {SYS_SHARED} · system thread: pass --include-system to open it\n")
    );
    let weekly_opened = fixture
        .thread(&[
            "shared-topic",
            "--channel",
            "other team",
            "--include-system",
        ])
        .await;
    assert!(
        weekly_opened.contains("weekly shared answer"),
        "{weekly_opened}"
    );

    // An ambiguity error names only what the caller may learn about. The
    // number stands for two ordinary threads and a weekly one in a third
    // channel, and neither its count nor its candidates mention her.
    let error = thread_error(&fixture, &[":thread:80"]).await;
    assert!(error.contains(":thread:80 names 2 threads"), "{error}");
    assert!(error.contains(ORD_A) && error.contains(ORD_B), "{error}");
    for gone in [SYS_NUMBER, THIRD] {
        assert!(!error.contains(gone), "{gone} leaked in an error: {error}");
    }
    let shown = thread_error(&fixture, &[":thread:80", "--include-system"]).await;
    assert!(shown.contains(":thread:80 names 3 threads"), "{shown}");
    assert!(
        shown.contains(SYS_NUMBER) && shown.contains(THIRD),
        "{shown}"
    );

    // One long id in an ordinary channel and a weekly one opens the
    // ordinary thread, where shown it refuses over both channels.
    let opened = fixture.thread(&[LONG]).await;
    assert!(opened.contains("ordinary long id"), "{opened}");
    assert!(!opened.contains("weekly long"), "{opened}");
    let shown = thread_error(&fixture, &[LONG, "--include-system"]).await;
    assert!(shown.contains("is a thread in 2 channels"), "{shown}");
    assert!(shown.contains(channel) && shown.contains(THIRD), "{shown}");

    // A name standing for hidden threads of several ids wasn't exact, so
    // there's no id for a notice to carry. The refusal still says no
    // count and names no candidate.
    let error = thread_error(&fixture, &["hidden-topic"]).await;
    assert_eq!(
        error,
        "slug \"hidden-topic\" is a system thread: pass --include-system to open it"
    );
    let shown = thread_error(&fixture, &["hidden-topic", "--include-system"]).await;
    assert!(shown.contains("names 2 threads"), "{shown}");

    // The `--channel` oracle, settled by keeping the deliberate long-id
    // behaviour whole: a thread outside the selection resolves, so it
    // opens where it's ordinary and notices where it isn't, rather than
    // answering empty for one class and the notice for the other.
    let outside = fixture
        .thread(&[ORD_SHARED, "--channel", "other team"])
        .await;
    assert!(
        outside.starts_with(&format!(
            "Thread {ORD_SHARED} (whole cached thread) · 2 message(s)\n"
        )),
        "an ordinary long id outside the selection answered empty: {outside}"
    );
    assert!(outside.contains("ordinary shared reply"), "{outside}");
    assert_eq!(
        fixture
            .thread(&[SYS_NUMBER, "--channel", "other team"])
            .await,
        format!("Thread {SYS_NUMBER} · system thread: pass --include-system to open it\n")
    );
    let outside_shown = fixture
        .thread(&[SYS_NUMBER, "--channel", "other team", "--include-system"])
        .await;
    assert!(
        outside_shown.contains("· 2 message(s)\n"),
        "{outside_shown}"
    );
    assert!(
        outside_shown.contains("weekly numbered answer"),
        "{outside_shown}"
    );

    // A slug the selection removed every candidate for answers exactly
    // what an unknown name answers (`#3468` review). Its own wording
    // would tell the caller the slug exists outside the selection, and
    // the controls above prove both slugs really do: one opens an
    // ordinary thread and the other names hidden ones alone.
    let unknown = thread_error(&fixture, &["no-such-topic", "--channel", "third team"]).await;
    for slug in ["shared-topic", "hidden-topic"] {
        let removed = thread_error(&fixture, &[slug, "--channel", "third team"]).await;
        assert_eq!(
            removed,
            unknown.replace("no-such-topic", slug),
            "a removed slug answered differently from an unknown name"
        );
    }
}

/// The threads a JSON list holds: id, count and whether it's marked, in
/// the order it printed them.
fn listed_threads(answer: &serde_json::Value) -> Vec<(String, i64, bool)> {
    answer["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .map(|row| {
            (
                row["thread_id"].as_str().expect("id").to_owned(),
                row["message_count"].as_i64().expect("count"),
                !row["system"].is_null(),
            )
        })
        .collect()
}

#[tokio::test]
async fn threads_lists_what_a_placement_proves_answered() {
    // `#3468` review: grouping by placement wasn't enough while a
    // HAVING clause still gated membership on the column. An answered
    // bare root whose replies fell after `--until`, or aren't held at
    // all, disappeared, while its column-carrying twin listed. Each
    // placement gets a root here beside the shapes that prove nothing,
    // because the gate is exactly what each one proves: the column, a
    // held reply anywhere in the copy, a record counted at some replies
    // or carrying no count where a reply derived it, and the count
    // beside an `extra` membership. An `extra` counted at none and a
    // record counted at none stay out, which is the shape the
    // unanswered tests pin.
    const LATE: &str = "1730001100.000100";
    const UNHELD: &str = "1730001100.000200";
    const UNCOUNTED: &str = "1730001100.000300";
    const TWIN: &str = "1730001100.000400";
    const EXTRA_COUNTED: &str = "1730001100.000500";
    const EXTRA_LATE: &str = "1730001100.000600";
    const ALONE: &str = "1730001100.000700";
    const ZERO_RECORD: &str = "1730001100.000800";
    let channel = vibe_talk::testing::WRITE_CHANNEL;
    let fixture = custom_system_fixture(
        "readcli-answered",
        &format!("[[channels]]\nid = \"{channel}\"\nlabel = \"lead team\"\n"),
        r#"{"schema":"agentctl-short-refs/v1","threads":[],"messages":[]}"#,
        |connection| {
            let rows: [Seed; 10] = [
                (
                    "late-root",
                    2,
                    "UOTHER",
                    "Other",
                    "answered after the window".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "unheld-root",
                    3,
                    "UOTHER",
                    "Other",
                    "replies nobody holds".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "uncounted-root",
                    4,
                    "UOTHER",
                    "Other",
                    "a reply derived the record".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "twin-root",
                    5,
                    "UOTHER",
                    "Other",
                    "the column twin".into(),
                    Some(TWIN),
                    true,
                    threaded_extra(TWIN, "twin-root", true, 1, None),
                ),
                (
                    "extra-counted-root",
                    6,
                    "UOTHER",
                    "Other",
                    "counted in its extra".into(),
                    None,
                    true,
                    threaded_extra(EXTRA_COUNTED, "extra-counted-root", true, 2, None),
                ),
                (
                    "extra-late-root",
                    7,
                    "UOTHER",
                    "Other",
                    "counted at none, answered late".into(),
                    None,
                    true,
                    threaded_extra(EXTRA_LATE, "extra-late-root", true, 0, None),
                ),
                (
                    "alone-root",
                    8,
                    "UOTHER",
                    "Other",
                    "nobody answered this".into(),
                    None,
                    true,
                    threaded_extra(ALONE, "alone-root", true, 0, None),
                ),
                (
                    "zero-root",
                    9,
                    "UOTHER",
                    "Other",
                    "a name clock stands here".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "late-r1",
                    18,
                    "UOTHER",
                    "Other",
                    "the late answer".into(),
                    Some(LATE),
                    false,
                    threaded_extra(LATE, "late-root", false, 1, None),
                ),
                (
                    "extra-late-r1",
                    18,
                    "UOTHER",
                    "Other",
                    "the other late answer".into(),
                    Some(EXTRA_LATE),
                    false,
                    threaded_extra(EXTRA_LATE, "extra-late-root", false, 1, None),
                ),
            ];
            seed_messages(connection, &rows);
            seed_thread(connection, LATE, "late-root", 1, 18);
            seed_thread(connection, UNHELD, "unheld-root", 2, 3);
            seed_thread(connection, ZERO_RECORD, "zero-root", 0, 9);
            // A reply-derived record carries no count of its own.
            connection
                .execute(
                    "INSERT INTO thread (chan, thread_id, root_id, reply_count, \
                     reply_count_exact, last_activity_ms, verified_ms) \
                     VALUES (1, ?1, 'uncounted-root', NULL, 0, ?2, ?2)",
                    rusqlite::params![UNCOUNTED, base_ms() + 4 * HOUR],
                )
                .expect("uncounted record");
        },
    );

    // The window ends at +10h, so it holds the roots and neither late
    // reply. Six threads stand in it with one message each, newest
    // first, and the two unanswered shapes aren't among them.
    let windowed = json(
        &fixture
            .threads(&["--range", "2026-09-19 20:00..2026-09-20 06:00", "--json"])
            .await,
    );
    assert_eq!(
        listed_threads(&windowed),
        [EXTRA_LATE, EXTRA_COUNTED, TWIN, UNCOUNTED, UNHELD, LATE]
            .iter()
            .map(|thread| ((*thread).to_owned(), 1, false))
            .collect::<Vec<_>>(),
        "{windowed}"
    );

    // Widened, the late replies count where they stand and nothing
    // else changes its mind about the unanswered roots.
    let whole = json(&fixture.threads(&["--hours", "24", "--json"]).await);
    let counted = |thread: &str| {
        listed_threads(&whole)
            .iter()
            .find(|(id, _, _)| id == thread)
            .map(|(_, count, _)| *count)
    };
    assert_eq!(listed_threads(&whole).len(), 6, "{whole}");
    assert_eq!(counted(LATE), Some(2), "{whole}");
    assert_eq!(counted(EXTRA_LATE), Some(2), "{whole}");
    assert_eq!(counted(ALONE), None, "{whole}");
    assert_eq!(counted(ZERO_RECORD), None, "{whole}");
}

#[tokio::test]
async fn a_root_two_records_claim_leaves_whole_where_one_is_hidden() {
    // `#3468` review: placement is a set, as it is on the server. The
    // list used to pick one thread — the `extra`, else whichever record
    // sorted first — while opening a thread matched every record, so an
    // ordinary record sorting first carried a hidden thread's root,
    // unmarked, in an unasked listing, and naming the hidden thread
    // returned the same root. The server's layout leaves a row out where
    // any of its threads is excluded, and its thread list joins each
    // record to the root in turn where nothing is. The ordinary pair
    // beside the hidden one is the control for that second half: a fix
    // that picked one record consistently would hide the root correctly
    // and still count it in one thread instead of both.
    //
    // The hidden thread classes from its held name, since a forum root's
    // text isn't the title and nothing here should be able to re-derive
    // the class from the root alone.
    const ORDINARY: &str = "1730001200.000100";
    const HIDDEN: &str = "1730001200.000900";
    const FIRST: &str = "1730001200.000300";
    const SECOND: &str = "1730001200.000400";
    let channel = vibe_talk::testing::WRITE_CHANNEL;
    let fixture = custom_system_fixture(
        "readcli-two-records",
        &format!("[[channels]]\nid = \"{channel}\"\nlabel = \"lead team\"\n"),
        r#"{"schema":"agentctl-short-refs/v1","threads":[],"messages":[]}"#,
        |connection| {
            let rows: [Seed; 6] = [
                (
                    "shared-root",
                    2,
                    "UBOT",
                    "Bot",
                    "what does kvm mean".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "ordinary-r1",
                    3,
                    "UOTHER",
                    "Other",
                    "ordinary answer beside it".into(),
                    Some(ORDINARY),
                    false,
                    threaded_extra(ORDINARY, "shared-root", false, 1, None),
                ),
                (
                    "hidden-r1",
                    4,
                    "UBOT",
                    "Bot",
                    "the definition answer".into(),
                    Some(HIDDEN),
                    false,
                    threaded_extra(HIDDEN, "shared-root", false, 1, None),
                ),
                (
                    "plain-root",
                    6,
                    "UOTHER",
                    "Other",
                    "a root two ordinary threads claim".into(),
                    None,
                    false,
                    plain_extra(),
                ),
                (
                    "first-r1",
                    7,
                    "UOTHER",
                    "Other",
                    "first answer".into(),
                    Some(FIRST),
                    false,
                    threaded_extra(FIRST, "plain-root", false, 1, None),
                ),
                (
                    "second-r1",
                    8,
                    "UOTHER",
                    "Other",
                    "second answer".into(),
                    Some(SECOND),
                    false,
                    threaded_extra(SECOND, "plain-root", false, 1, None),
                ),
            ];
            seed_messages(connection, &rows);
            seed_thread(connection, ORDINARY, "shared-root", 1, 3);
            seed_thread(connection, HIDDEN, "shared-root", 1, 4);
            seed_thread(connection, FIRST, "plain-root", 1, 7);
            seed_thread(connection, SECOND, "plain-root", 1, 8);
            connection
                .execute(
                    "UPDATE thread SET held_name = ?1 WHERE thread_id = ?2",
                    rusqlite::params![
                        vibe_talk::system_threads::glossary_definition_title("2026-09-14"),
                        HIDDEN
                    ],
                )
                .expect("the held forum name");
        },
    );

    // Unasked, the root stands nowhere: the hidden thread isn't listed,
    // the ordinary one lists from its reply alone and unmarked, and the
    // root's own words aren't in the answer. The ordinary pair counts
    // its root in both threads.
    let hidden = json(&fixture.threads(&["--hours", "24", "--json"]).await);
    assert_eq!(
        listed_threads(&hidden),
        [
            (SECOND.to_owned(), 2, false),
            (FIRST.to_owned(), 2, false),
            (ORDINARY.to_owned(), 1, false),
        ],
        "{hidden}"
    );
    let searched = fixture.search(&["kvm", "--hours", "24"]).await;
    assert!(!searched.contains("what does kvm mean"), "{searched}");

    // Opening follows the list. The ordinary thread is the caller's and
    // hands out its reply without the root a hidden record also claims,
    // and the hidden one notices rather than returning that root.
    let opened = fixture.thread(&[ORDINARY]).await;
    assert!(opened.contains("· 1 message(s)\n"), "{opened}");
    assert!(opened.contains("ordinary answer beside it"), "{opened}");
    assert!(!opened.contains("what does kvm mean"), "{opened}");
    assert_eq!(
        fixture.thread(&[HIDDEN]).await,
        format!("Thread {HIDDEN} · system thread: pass --include-system to open it\n")
    );

    // Shown, each record joins the root in turn. Both threads count it,
    // only the hidden one carries the mark on its line, and the root
    // keeps its mark in either opening — in the thread the command
    // named, as a root.
    let shown = json(
        &fixture
            .threads(&["--hours", "24", "--include-system", "--json"])
            .await,
    );
    assert_eq!(
        listed_threads(&shown),
        [
            (SECOND.to_owned(), 2, false),
            (FIRST.to_owned(), 2, false),
            (HIDDEN.to_owned(), 2, true),
            (ORDINARY.to_owned(), 2, false),
        ],
        "{shown}"
    );
    for thread in [ORDINARY, HIDDEN] {
        let opened = json(
            &fixture
                .thread(&[thread, "--include-system", "--json"])
                .await,
        );
        assert_eq!(hit_ids(&opened)[0], "shared-root", "{thread}: {opened}");
        assert_eq!(opened["hits"][0]["thread_id"], thread, "{opened}");
        assert_eq!(opened["hits"][0]["is_root"], true, "{opened}");
        assert_eq!(
            opened["hits"][0]["system"]["kind"], "glossary_definitions",
            "the root lost its mark in {thread}: {opened}"
        );
    }
    // One root in a search, however many records claim it.
    let shown_search = json(
        &fixture
            .search(&["kvm", "--hours", "24", "--include-system", "--json"])
            .await,
    );
    assert_eq!(hit_ids(&shown_search), ["shared-root"], "{shown_search}");
}
