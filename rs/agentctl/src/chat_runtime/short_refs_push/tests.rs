//! #3196 chat-short-refs-push publisher fixtures: the first check,
//! a change, the heartbeat, privacy, and damaged state.

use super::*;
use crate::chat_runtime::tests::{config, observed_sink_records, temporary};

fn write_sink(root: &Path, kinds: Value) {
    let token = root.join("sink.token");
    fs::write(&token, "token-1\n").expect("token");
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).expect("private token");
    let path = root.join(crate::chat_event_sink::SINKS_FILE);
    fs::write(
        &path,
        json!({"version": 1, "sinks": [
            {"name": "reader", "url": "https://reader.example/api/v1/live/short-refs",
             "token_file": "sink.token", "kinds": kinds}]})
        .to_string(),
    )
    .expect("sinks");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private sinks");
}

/// One bridge serving two channels, its derived file already
/// flushed so a fixture document isn't rewritten under it.
fn bridge(name: &str, kinds: Value) -> (PathBuf, BridgeState) {
    let root = temporary(name);
    let mut configuration = config();
    configuration.channel_ids = vec!["C0CHANNEL1".to_owned(), "C0CHANNEL2".to_owned()];
    let state = BridgeState::initialize(&root, configuration).expect("initialize");
    state.flush_short_refs();
    write_sink(&root, kinds);
    (root, state)
}

fn publish(root: &Path, document: &Value) {
    write_document(&root.join(SHORT_REFS_FILE), document).expect("published");
}

fn document(messages: Value) -> Value {
    json!({
        "schema": SHORT_REFS_SCHEMA,
        "threads": [{"n": 60, "channel": "C0CHANNEL1",
                     "root_ts": "1793377304.077519", "root_message": "1793377304.077519"}],
        "messages": messages,
    })
}

fn message(n: u64, channel: &str) -> Value {
    json!({"n": n, "channel": channel, "message": "1793377517.953000",
           "thread_root_ts": "1793377304.077519"})
}

fn tick_at(
    publisher: &mut ShortRefsPublisher,
    state: &BridgeState,
    start: Instant,
    secs: u64,
    final_check: bool,
) -> Result<bool> {
    publisher.tick(state, start + Duration::from_secs(secs), final_check)
}

#[test]
fn the_publisher_offers_first_changed_and_heartbeat_snapshots_per_channel() {
    let (root, state) = bridge("short-refs-push", json!(["short_refs.snapshot"]));
    publish(&root, &document(json!([message(120, "C0CHANNEL1")])));
    let start = Instant::now();
    let mut publisher = ShortRefsPublisher::new(state.event_sink());
    assert!(tick_at(&mut publisher, &state, start, 0, false).expect("first"));
    let records = observed_sink_records(&root);
    assert_eq!(records.len(), 2, "one per configured channel: {records:?}");
    assert_eq!(records[0]["kind"], "short_refs.snapshot");
    assert_eq!(records[0]["schema"], crate::chat_event_sink::SCHEMA);
    assert_eq!(records[0]["bridge"], "coordinator");
    assert_eq!(records[0]["channel_id"], "C0CHANNEL1");
    assert_eq!(records[0]["document"]["messages"][0]["n"], 120);
    assert_eq!(records[0]["document"]["threads"][0]["n"], 60);
    assert!(
        records[0]["event_id"]
            .as_str()
            .and_then(|event| event.strip_prefix("short_refs.snapshot:"))
            .is_some_and(valid_operation_uuid),
        "a fresh operation uuid: {}",
        records[0]
    );
    // An empty channel still names what a consumer should clear.
    assert_eq!(records[1]["channel_id"], "C0CHANNEL2");
    assert_eq!(records[1]["document"]["messages"], json!([]));
    let first = records[0]["revision"].clone();

    // Inside the interval nothing runs, and an unchanged check
    // after it offers nothing.
    assert!(!tick_at(&mut publisher, &state, start, 1, false).expect("too soon"));
    assert!(tick_at(&mut publisher, &state, start, 2, false).expect("unchanged"));
    assert_eq!(observed_sink_records(&root).len(), 2);

    // Another process's admission, noticed at the next check. The
    // whole document goes again under a fresh id, retirements and
    // all, so nothing depends on the record before it arriving.
    publish(
        &root,
        &document(json!([
            message(120, "C0CHANNEL1"),
            message(121, "C0CHANNEL1")
        ])),
    );
    assert!(tick_at(&mut publisher, &state, start, 4, false).expect("changed"));
    let records = observed_sink_records(&root);
    assert_eq!(records.len(), 4);
    assert_ne!(records[2]["revision"], first);
    assert_eq!(
        records[2]["document"]["messages"]
            .as_array()
            .expect("list")
            .len(),
        2
    );
    let changed = records[2]["revision"].clone();

    // The heartbeat re-offers the same revision under a fresh id,
    // which is what heals a snapshot the queue dropped during an
    // outage. A final check doesn't.
    assert!(tick_at(&mut publisher, &state, start, 304, false).expect("heartbeat"));
    let records = observed_sink_records(&root);
    assert_eq!(records.len(), 6);
    assert_eq!(records[4]["revision"], changed);
    assert_ne!(records[4]["event_id"], records[2]["event_id"]);
    assert!(tick_at(&mut publisher, &state, start, 900, true).expect("final same"));
    assert_eq!(observed_sink_records(&root).len(), 6);

    // The first check of a new process counts, though the file
    // standing holds this revision already.
    let mut restarted = ShortRefsPublisher::new(state.event_sink());
    assert!(tick_at(&mut restarted, &state, start, 1000, false).expect("restarted"));
    let records = observed_sink_records(&root);
    assert_eq!(records.len(), 8);
    assert_eq!(records[6]["revision"], changed);
    let ids: BTreeSet<&str> = records
        .iter()
        .map(|record| record["event_id"].as_str().expect("an id"))
        .collect();
    assert_eq!(ids.len(), 8, "one fresh id per offer");
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn nothing_private_rides_and_a_retained_channel_still_offers_its_entries() {
    let (root, state) = bridge("short-refs-push-privacy", json!(["short_refs.snapshot"]));
    let mut held = document(json!([
        {"n": 120, "channel": "C0CHANNEL1", "message": "1793377517.953000",
         "thread_root_ts": "1793377304.077519", "text": "secret message words",
         "request_key": "secret-key"},
        message(7, "C0RETAINED1")
    ]));
    held["token"] = json!("secret-token");
    held["threads"][0]["sender"] = json!("secret-sender");
    publish(&root, &held);
    let mut publisher = ShortRefsPublisher::new(state.event_sink());
    assert!(publisher
        .tick(&state, Instant::now(), false)
        .expect("first"));
    let records = observed_sink_records(&root);
    let channels: Vec<&str> = records
        .iter()
        .map(|record| record["channel_id"].as_str().expect("a channel"))
        .collect();
    assert_eq!(
        channels,
        ["C0CHANNEL1", "C0CHANNEL2", "C0RETAINED1"],
        "configured first, then what the document retained"
    );
    let printed = json!(records).to_string();
    for secret in [
        "secret message words",
        "secret-key",
        "secret-token",
        "secret-sender",
    ] {
        assert!(!printed.contains(secret), "{secret} leaked: {printed}");
    }
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn no_sink_asking_does_no_work_and_a_damaged_file_advances_nothing() {
    let (root, state) = bridge("short-refs-push-off", json!(["message.posted"]));
    publish(&root, &document(json!([message(120, "C0CHANNEL1")])));
    let start = Instant::now();
    let mut publisher = ShortRefsPublisher::new(state.event_sink());
    assert!(!tick_at(&mut publisher, &state, start, 0, false).expect("off"));
    assert!(observed_sink_records(&root).is_empty());
    let mut none = ShortRefsPublisher::new(None);
    assert!(!tick_at(&mut none, &state, start, 0, false).expect("no sink"));
    fs::remove_dir_all(&root).expect("cleanup");

    let (root, state) = bridge("short-refs-push-damaged", json!(["short_refs.snapshot"]));
    let mut publisher = ShortRefsPublisher::new(state.event_sink());
    for (secs, held) in [
        (0, "{".to_owned()),
        // A duplicate number, a number from zero, a timestamp that
        // merely parses, and another schema: each offers nothing.
        (
            2,
            document(json!([
                message(120, "C0CHANNEL1"),
                message(120, "C0CHANNEL1")
            ]))
            .to_string(),
        ),
        (4, document(json!([message(0, "C0CHANNEL1")])).to_string()),
        (
            6,
            document(json!([{"n": 120, "channel": "C0CHANNEL1",
                             "message": "1793377517.953",
                             "thread_root_ts": "1793377304.077519"}]))
            .to_string(),
        ),
        (
            8,
            json!({"schema": "other", "threads": [], "messages": []}).to_string(),
        ),
    ] {
        fs::write(root.join(SHORT_REFS_FILE), &held).expect("damaged");
        fs::set_permissions(
            root.join(SHORT_REFS_FILE),
            fs::Permissions::from_mode(0o600),
        )
        .expect("private");
        assert!(
            tick_at(&mut publisher, &state, start, secs, false).is_err(),
            "{held}"
        );
        assert!(observed_sink_records(&root).is_empty(), "{held}");
    }
    // No stamp advanced, so the repaired document offers at once.
    publish(&root, &document(json!([message(120, "C0CHANNEL1")])));
    assert!(tick_at(&mut publisher, &state, start, 10, false).expect("repaired"));
    assert_eq!(observed_sink_records(&root).len(), 2);
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn a_discord_snapshot_reaches_the_sink_queue_beside_a_slack_one() {
    // #3510 discord-short-links: the sink proof and the vibe-talk
    // consumer learned snowflakes in #694, while this publisher still
    // demanded a canonical Slack timestamp of every entry. One Discord
    // entry refused the whole document, Slack channels included, so an
    // enabled snapshot sink carried nothing for Discord at all. The
    // records below are what the sink queue holds after its own proof,
    // in the shape vibe-talk's ingest test posts.
    let (root, state) = bridge("short-refs-push-discord", json!(["short_refs.snapshot"]));
    const PARENT: &str = "1538907155300745327";
    const THREAD: &str = "1581805555037638708";
    const MESSAGE: &str = "1581807588520099933";
    publish(
        &root,
        &json!({
            "schema": SHORT_REFS_SCHEMA,
            "threads": [
                {"n": 60, "channel": "C0CHANNEL1",
                 "root_ts": "1793377304.077519", "root_message": "1793377304.077519"},
                {"n": 60, "channel": PARENT, "root_ts": THREAD, "root_message": THREAD},
            ],
            "messages": [
                message(120, "C0CHANNEL1"),
                {"n": 942, "channel": PARENT, "message": MESSAGE,
                 "thread_root_ts": THREAD},
            ],
        }),
    );
    let mut publisher = ShortRefsPublisher::new(state.event_sink());
    assert!(publisher
        .tick(&state, Instant::now(), false)
        .expect("a Discord entry must not refuse the document"));
    let records = observed_sink_records(&root);
    let discord = records
        .iter()
        .find(|record| record["channel_id"] == PARENT)
        .expect("the Discord channel's record is queued");
    assert_eq!(discord["kind"], "short_refs.snapshot");
    assert_eq!(
        discord["document"],
        json!({
            "schema": SHORT_REFS_SCHEMA,
            "threads": [{"n": 60, "channel": PARENT,
                         "root_ts": THREAD, "root_message": THREAD}],
            "messages": [{"n": 942, "channel": PARENT, "message": MESSAGE,
                          "thread_root_ts": THREAD}],
        })
    );
    // The Slack channel beside it still offers its own document.
    assert!(records
        .iter()
        .any(|record| record["channel_id"] == "C0CHANNEL1"
            && record["document"]["messages"][0]["n"] == 120));
    // An id that is neither shape still refuses, snowflake-looking
    // short numbers included.
    publish(
        &root,
        &json!({
            "schema": SHORT_REFS_SCHEMA,
            "threads": [],
            "messages": [{"n": 942, "channel": PARENT, "message": "15818075",
                          "thread_root_ts": THREAD}],
        }),
    );
    let mut restarted = ShortRefsPublisher::new(state.event_sink());
    assert!(restarted.tick(&state, Instant::now(), false).is_err());
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn a_missing_file_is_rebuilt_rather_than_offered_as_empty_by_guess() {
    let (root, state) = bridge("short-refs-push-missing", json!(["short_refs.snapshot"]));
    publish(&root, &document(json!([message(120, "C0CHANNEL1")])));
    fs::remove_file(root.join(SHORT_REFS_FILE)).expect("removed");
    let mut publisher = ShortRefsPublisher::new(state.event_sink());
    assert!(publisher
        .tick(&state, Instant::now(), false)
        .expect("rebuilt"));
    assert!(root.join(SHORT_REFS_FILE).exists(), "derived again");
    // This bridge admitted nothing, so the rebuilt document really
    // is empty and both channels say so.
    let records = observed_sink_records(&root);
    assert_eq!(records.len(), 2);
    assert!(records
        .iter()
        .all(|record| record["document"]["messages"] == json!([])));
    fs::remove_dir_all(&root).expect("cleanup");
}
