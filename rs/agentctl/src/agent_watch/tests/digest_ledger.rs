//! #3019 agentctl-digest-ledger: best-effort rows for digest sends and
//! unsent notices withdrawn, keys and due times only, never blocking a
//! digest. The crash holes in the module contract are not exercised here.

use super::*;

/// A fresh state directory of this test's own.
fn ledger_directory(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "agentctl-agent-watch-ledger-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("state directory");
    directory
}

/// Watcher state persisted in `directory`, so its ledger lands there too.
fn state_in(directory: &Path) -> WatchState {
    WatchState {
        state_path: Some(directory.join("agent-watch-state.json")),
        ..WatchState::default()
    }
}

/// One pending notice, due at `due_at`, for a direct flush.
fn ledger_notice(agent: &str, kind: EpisodeKind, detail: &str, due_at: f64) -> PendingNotice {
    PendingNotice {
        not_before: None,
        parked_review: false,
        agent: agent.to_owned(),
        kind,
        since: due_at,
        detail: detail.to_owned(),
        next: Vec::new(),
        recipient: None,
        redirected: false,
        redirected_from: None,
        delivery: None,
        retry: Retry::default(),
        idle_level: kind.idle_escalation().then_some(0),
        due_at: Some(due_at),
        turn_end_at: None,
        turn_stamp: None,
    }
}

/// One pending status page, its heading and text unmistakable if kept.
fn ledger_page() -> PendingStatusPage {
    PendingStatusPage {
        request: "lane-b abc123".to_owned(),
        agent: "lane-b".to_owned(),
        heading: "secret heading".to_owned(),
        detail: "secret page text".to_owned(),
        pages_before: 2,
        due_at: 1_020.0,
        recipient: None,
        redirected: false,
    }
}

/// The rows of one ledger day, each line parsed.
fn ledger_rows(directory: &Path, day: &str) -> Vec<Value> {
    fs::read_to_string(directory.join("digest-ledger").join(format!("{day}.jsonl")))
        .expect("ledger day")
        .lines()
        .map(|line| serde_json::from_str(line).expect("ledger row"))
        .collect()
}

#[test]
fn a_digest_send_writes_the_exact_keys_due_times_and_flags_it_carried() {
    let directory = ledger_directory("digest");
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = state_in(&directory);
    let mut finish = ledger_notice(
        "lane-a",
        EpisodeKind::ChildDone,
        "DONE: secret verdict text",
        1_010.0,
    );
    finish.since = 1_000.0;
    finish.recipient = Some("lieutenant".to_owned());
    // A notice an older watcher owed: no due time was recorded, and the
    // row must not invent one from its clock.
    let mut old = ledger_notice("old", EpisodeKind::IdleNoVerdict, "secret detail", 900.0);
    old.due_at = None;
    old.idle_level = None;
    old.recipient = Some("lieutenant".to_owned());
    let mut page = ledger_page();
    page.recipient = Some("lieutenant".to_owned());
    state.pending = vec![finish, old];
    state.pending_status = vec![page];
    let mut notifier = RecordingNotifier::default();
    let (row, _) = flush_notices(&mut state, &mut notifier, 1_100.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{row}");
    assert_eq!(notifier.sent[0].0, "lieutenant");
    let text =
        fs::read_to_string(directory.join("digest-ledger/1970-01-01.jsonl")).expect("ledger day");
    assert!(!text.contains("secret"), "no body text is kept: {text}");
    assert_eq!(
        ledger_rows(&directory, "1970-01-01"),
        [json!({
            "schema": "agentctl-digest-ledger/v1",
            "kind": "digest",
            "recipient": "lieutenant",
            "message_id": notifier.sent[0].2,
            "outcome": "pending",
            "queued_at": 1_100.0,
            "min_notice_interval_seconds": 600.0,
            "notices": [
                {"key": "lane-a:child-done:1000", "due_at": 1_010.0, "urgent": false},
                {"key": "old:idle-no-verdict:900", "due_at": null, "urgent": false},
                {"key": "status-request:lane-b abc123:2", "due_at": 1_020.0, "urgent": false},
            ],
        })]
    );
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn an_urgent_bypass_row_flags_the_urgent_notice_and_the_routine_it_carried() {
    let directory = ledger_directory("urgent");
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = state_in(&directory);
    state.last_notice_at = Some(1_000.0);
    state.pending = vec![
        ledger_notice("routine", EpisodeKind::ChildDone, "DONE: quiet", 1_010.0),
        ledger_notice(
            "urgent",
            EpisodeKind::ChildDone,
            "BLOCKED: a decision",
            1_020.0,
        ),
    ];
    let mut notifier = RecordingNotifier::default();
    // Inside the interval, so only the bypass can send this.
    let (row, _) = flush_notices(&mut state, &mut notifier, 1_030.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{row}");
    let rows = ledger_rows(&directory, "1970-01-01");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["recipient"], "coordinator");
    assert_eq!(rows[0]["queued_at"], 1_030.0);
    assert_eq!(rows[0]["min_notice_interval_seconds"], 600.0);
    assert_eq!(
        rows[0]["notices"],
        json!([
            {"key": "routine:child-done:1010", "due_at": 1_010.0, "urgent": false},
            {"key": "urgent:child-done:1020", "due_at": 1_020.0, "urgent": true},
        ])
    );
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_failed_digest_writes_no_row_and_its_retry_writes_one() {
    let directory = ledger_directory("retry");
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = state_in(&directory);
    state.pending = vec![ledger_notice(
        "lane",
        EpisodeKind::ChildDone,
        "DONE: quiet",
        1_000.0,
    )];
    let mut notifier = RecordingNotifier {
        fail_attempts: 1,
        ..RecordingNotifier::default()
    };
    let (row, _) = flush_notices(&mut state, &mut notifier, 1_000.0, &options);
    assert_eq!(row["sent"], false, "{row}");
    assert!(
        !directory.join("digest-ledger").exists(),
        "a digest the queue never accepted is not a send"
    );
    // Its backoff is the pass interval; the retry queues it under the
    // same ID and is the one row, at the time it was queued.
    let (row, _) = flush_notices(&mut state, &mut notifier, 1_060.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{row}");
    assert_eq!(notifier.attempts[0], notifier.attempts[1]);
    let rows = ledger_rows(&directory, "1970-01-01");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["message_id"], json!(notifier.sent[0].2));
    assert_eq!(rows[0]["queued_at"], 1_060.0);
    assert_eq!(rows[0]["notices"][0]["due_at"], 1_000.0);
    // Check-only sends and records nothing.
    state.pending = vec![ledger_notice(
        "later",
        EpisodeKind::ChildDone,
        "DONE: more",
        1_100.0,
    )];
    options.check_only = true;
    flush_notices(&mut state, &mut notifier, 1_100.0, &options);
    assert_eq!(notifier.sent.len(), 1);
    assert_eq!(ledger_rows(&directory, "1970-01-01").len(), 1);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_notice_withdrawn_on_recovery_is_a_row_and_nothing_is_sent() {
    let directory = ledger_directory("withdrawn");
    let mut options = options();
    options.idle = Duration::from_secs(300);
    options.min_notice_interval = Duration::from_secs(3600);
    let mut state = state_in(&directory);
    state.last_notice_at = Some(0.0);
    let mut notifier = RecordingNotifier::default();
    let working = || {
        vec![observation(
            "lane",
            "working",
            Some("◆ recovered and working\n"),
        )]
    };
    let mut probe = ScriptedProbe(vec![
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        working(),
    ]);
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    let held = pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
    assert_eq!(held["notice"]["reason"], "rate limited", "{held}");
    assert_eq!(state.pending.len(), 1);
    // A check-only pass over the same recovery writes no ledger.
    let mut checked = state.clone();
    let mut check_probe = ScriptedProbe(vec![working()]);
    let mut check_options = options.clone();
    check_options.check_only = true;
    pass(
        &mut check_probe,
        &mut notifier,
        &mut checked,
        420.0,
        &check_options,
    );
    assert!(!directory.join("digest-ledger").exists());
    pass(&mut probe, &mut notifier, &mut state, 420.0, &options);
    assert!(state.pending.is_empty(), "recovery withdrew the notice");
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    assert_eq!(
        ledger_rows(&directory, "1970-01-01"),
        [json!({
            "schema": "agentctl-digest-ledger/v1",
            "kind": "withdrawn",
            "recipient": "coordinator",
            "reason": "episode-ended",
            "withdrawn_at": 420.0,
            "min_notice_interval_seconds": 3600.0,
            "notices": [
                {"key": "lane:idle-no-verdict:60", "due_at": 360.0, "urgent": false},
            ],
        })]
    );
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn an_unregistered_agents_notice_and_page_are_withdrawn_rows() {
    let directory = ledger_directory("unregistered");
    let options = options();
    let mut state = state_in(&directory);
    state.pending = vec![ledger_notice(
        "gone",
        EpisodeKind::ChildDone,
        "DONE: quiet",
        1_000.0,
    )];
    state.pending_status = vec![ledger_page()];
    let mut probe = RegistryProbe {
        registered: vec!["coordinator".to_owned()],
        seen: Vec::new(),
    };
    let mut notifier = RecordingNotifier::default();
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_100.0, &options);
    assert!(state.pending.is_empty() && state.pending_status.is_empty());
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    let rows = ledger_rows(&directory, "1970-01-01");
    let keys: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|row| {
            (
                row["kind"].as_str().expect("kind"),
                row["reason"].as_str().expect("reason"),
                row["notices"][0]["key"].as_str().expect("key"),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("withdrawn", "agent-unregistered", "gone:child-done:1000"),
            (
                "withdrawn",
                "agent-unregistered",
                "status-request:lane-b abc123:2"
            ),
        ]
    );
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_ledger_that_cannot_be_written_blocks_no_digest_and_stays_visible() {
    let directory = ledger_directory("failure");
    // A file where the ledger directory belongs: no append can succeed,
    // while the state beside it is written as usual.
    fs::write(directory.join("digest-ledger"), "not a directory").expect("blocker");
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = state_in(&directory);
    state.pending = vec![ledger_notice(
        "lane",
        EpisodeKind::ChildDone,
        "DONE: quiet",
        1_000.0,
    )];
    let mut notifier = RecordingNotifier::default();
    let (row, _) = flush_notices(&mut state, &mut notifier, 1_000.0, &options);
    assert_eq!(row["sent"], true, "{row}");
    assert_eq!(notifier.sent.len(), 1, "the digest was queued anyway");
    assert!(state.pending.is_empty());
    let error = row["ledger_error"]
        .as_str()
        .expect("the report row names the lost row");
    assert!(error.contains("digest-ledger"), "{error}");
    assert_eq!(state.digest_ledger_error.as_deref(), Some(error));
    // The state file a restart reads carries it too.
    save_state(&mut state, &directory.join("agent-watch-state.json")).expect("save state");
    assert_eq!(
        load_state(&directory.join("agent-watch-state.json"))
            .digest_ledger_error
            .as_deref(),
        Some(error)
    );
    // Once the ledger can be written, the next digest is recorded and
    // the error clears; the lost row stays lost, which the log and the
    // report row already said.
    fs::remove_file(directory.join("digest-ledger")).expect("unblock");
    state.pending = vec![ledger_notice(
        "later",
        EpisodeKind::ChildDone,
        "DONE: more",
        1_100.0,
    )];
    let (row, _) = flush_notices(&mut state, &mut notifier, 1_600.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{row}");
    assert!(row.get("ledger_error").is_none(), "{row}");
    assert_eq!(state.digest_ledger_error, None);
    let rows = ledger_rows(&directory, "1970-01-01");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["notices"][0]["key"], "later:child-done:1100");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn retention_removes_an_old_day_and_a_torn_line_swallows_no_row() {
    // 2026-12-13 12:00 UTC; 90 days before it is 2026-09-14.
    const NOW: f64 = 1_797_163_200.0;
    let directory = ledger_directory("retention");
    let ledger = directory.join("digest-ledger");
    fs::create_dir_all(&ledger).expect("ledger directory");
    for name in ["2026-09-13.jsonl", "2026-09-14.jsonl", "not-a-day.jsonl"] {
        fs::write(ledger.join(name), "{}\n").expect("ledger file");
    }
    // A crash tore the last line of today: no closing newline.
    fs::write(
        ledger.join("2026-12-13.jsonl"),
        "{\"kind\":\"digest\",\"mess",
    )
    .expect("torn ledger");
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = state_in(&directory);
    state.pending = vec![ledger_notice(
        "lane",
        EpisodeKind::ChildDone,
        "DONE: quiet",
        NOW - 60.0,
    )];
    let mut notifier = RecordingNotifier::default();
    let (row, _) = flush_notices(&mut state, &mut notifier, NOW, &options);
    assert_eq!(notifier.sent.len(), 1, "{row}");
    assert!(
        !ledger.join("2026-09-13.jsonl").exists(),
        "older than 90 days"
    );
    assert!(ledger.join("2026-09-14.jsonl").exists(), "the boundary day");
    assert!(
        ledger.join("not-a-day.jsonl").exists(),
        "an unrecognised file is left alone"
    );
    let text = fs::read_to_string(ledger.join("2026-12-13.jsonl")).expect("today");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0], "{\"kind\":\"digest\",\"mess");
    let row: Value = serde_json::from_str(lines[1]).expect("the new row parses");
    assert_eq!(row["message_id"], json!(notifier.sent[0].2));
    assert_eq!(row["queued_at"], NOW);
    let _ = fs::remove_dir_all(&directory);
}
