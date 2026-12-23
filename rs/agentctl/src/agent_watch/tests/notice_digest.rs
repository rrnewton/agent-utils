//! #3014 agentctl-notice-digest: a finish and a status request ride the
//! per-recipient digest, urgency bypasses the interval with the routine
//! lines beside it, and one turn notices once per escalation level.

use super::*;

/// An observation of `name` whose transcript ended a turn at `end`.
fn ended(name: &str, status: &str, screen: &str, end: f64) -> Observation {
    let mut observation = observation(name, status, Some(screen));
    observation.transcript = Some(Activity {
        turn_ends: vec![crate::harness::transcript::TurnEnd {
            at: end,
            outcome: "completed".to_owned(),
        }],
        ..Activity::default()
    });
    observation
}

/// One pending notice, due at `due_at`, for a direct flush.
fn digest_notice(agent: &str, kind: EpisodeKind, detail: &str, due_at: f64) -> PendingNotice {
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

/// A batch whose send already failed, due again at `retry_at`.
fn failed_batch(message_id: &str, notice: &PendingNotice, retry_at: f64) -> InflightBatch {
    InflightBatch {
        message_id: message_id.to_owned(),
        keys: vec![notice.key()],
        recipient: notice.recipient.clone(),
        retry: Retry {
            failures: 1,
            at: Some(retry_at),
            error: Some("coordinator unreachable".to_owned()),
        },
        generation: 0,
    }
}

fn landing_directory(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "agentctl-agent-watch-digest-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    directory
}

#[test]
fn many_finishes_and_routine_episodes_arrive_as_one_digest_per_recipient() {
    let directory = landing_directory("many");
    let queue = crate::landing_queue::path(&directory);
    crate::landing_queue::hold(&queue, "next-lane", "lane-a", "gate green", 0.0).unwrap();
    let mut options = options();
    options.landing_queue = Some(queue);
    options.idle = Duration::from_secs(300);
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = WatchState {
        last_notice_at: Some(0.0),
        ..WatchState::default()
    };
    state.last_notice_by.insert("lieutenant".to_owned(), 0.0);
    let mut notifier = RecordingNotifier::default();
    let seen = || {
        let mut lane_c = observation("lane-c", "idle", Some(DONE_SCREEN));
        lane_c.recipient = Some("lieutenant".to_owned());
        let mut lieutenant = observation("lieutenant", "idle", Some(IDLE_SCREEN));
        lieutenant.has_delivered = false;
        vec![
            observation("lane-a", "idle", Some(DONE_SCREEN)),
            observation("lane-b", "idle", Some(DONE_SCREEN)),
            observation("idler", "idle", Some(IDLE_SCREEN)),
            lane_c,
            lieutenant,
        ]
    };
    let mut probe = ScriptedProbe(vec![seen(), seen(), seen()]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    let report = pass(&mut probe, &mut notifier, &mut state, 600.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{report} {:?}", notifier.sent);
    let coordinator = &notifier
        .sent
        .iter()
        .find(|(to, ..)| to == "coordinator")
        .unwrap()
        .1;
    for agent in ["lane-a", "lane-b", "idler"] {
        assert_eq!(
            coordinator
                .lines()
                .filter(|line| line.starts_with(&format!("- {agent}:")))
                .count(),
            1,
            "{coordinator}"
        );
    }
    assert!(
        coordinator.lines().any(|line| line.starts_with("- lane-a:")
            && line.contains("DONE: the thing is complete")
            && line.contains("Landing queue: next-lane (gate green) waited on lane-a")),
        "{coordinator}"
    );
    assert_eq!(coordinator.matches("agentctl read NAME").count(), 1);
    assert!(!coordinator.contains("lane-c"), "{coordinator}");
    let lieutenant = &notifier
        .sent
        .iter()
        .find(|(to, ..)| to == "lieutenant")
        .unwrap()
        .1;
    assert!(lieutenant.contains("- lane-c:"), "{lieutenant}");
    assert!(!lieutenant.contains("lane-a"), "{lieutenant}");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn the_first_routine_notice_goes_that_pass_and_zero_batches_per_pass() {
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![vec![observation("lane", "idle", Some(DONE_SCREEN))]]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    assert_eq!(notifier.sent.len(), 1, "no fixed cadence after quiet");

    options.min_notice_interval = Duration::ZERO;
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![
            observation("lane-a", "idle", Some(DONE_SCREEN)),
            observation("lane-b", "idle", Some(DONE_SCREEN)),
        ],
        vec![
            observation("lane-a", "idle", Some(DONE_SCREEN)),
            observation("lane-b", "idle", Some(DONE_SCREEN)),
            observation("lane-c", "idle", Some(DONE_SCREEN)),
        ],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(notifier.sent[1].1.contains("- lane-c:"));
}

#[test]
fn urgent_notices_bypass_carry_routine_lines_and_reset_the_interval() {
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut red = digest_notice("urgent", EpisodeKind::IdleNoVerdict, "", 1_020.0);
    red.since = 1_020.0 - 90_000.0;
    red.idle_level = Some(3);
    let urgent = [
        digest_notice(
            "urgent",
            EpisodeKind::ApprovalPrompt,
            "Do you want to proceed?",
            1_020.0,
        ),
        digest_notice(
            "urgent",
            EpisodeKind::ChildDone,
            "BLOCKED: a decision is needed",
            1_020.0,
        ),
        digest_notice("urgent", EpisodeKind::Dead, "gone", 1_020.0),
        red,
    ];
    for notice in urgent {
        let red = notice.idle_level.is_some_and(|level| level >= 3);
        let mut state = WatchState {
            last_notice_at: Some(1_000.0),
            pending: vec![
                digest_notice(
                    "routine",
                    EpisodeKind::ChildDone,
                    "DONE: quiet work",
                    1_010.0,
                ),
                notice,
            ],
            ..WatchState::default()
        };
        let mut notifier = RecordingNotifier::default();
        let (row, _) = flush_notices(&mut state, &mut notifier, 1_030.0, &options);
        assert_eq!(notifier.sent.len(), 1, "{row}");
        let text = &notifier.sent[0].1;
        assert!(
            text.find("- urgent:").unwrap() < text.find("- routine:").unwrap(),
            "urgent first, routine in the same message: {text}"
        );
        assert_eq!(state.last_notice_at, Some(1_030.0), "the interval resets");
        assert_eq!(notifier.expiring[0].2, None, "a digest never supersedes");
        if red {
            assert_eq!(notifier.expiring[0].1, None, "red never expires unread");
        }
        state.pending.push(digest_notice(
            "later",
            EpisodeKind::ChildDone,
            "DONE: more",
            1_100.0,
        ));
        let (row, _) = flush_notices(&mut state, &mut notifier, 1_100.0, &options);
        assert_eq!(row["reason"], "rate limited", "{row}");
        flush_notices(&mut state, &mut notifier, 1_630.0, &options);
        assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    }
}

#[test]
fn blocked_is_urgent_by_its_marker_only() {
    let options = options();
    let finish = |detail: &str| digest_notice("lane", EpisodeKind::ChildDone, detail, 0.0);
    assert!(notice_urgent(&finish("BLOCKED: a decision"), &options));
    assert!(notice_urgent(
        &finish("turn 3: BLOCKED: a decision"),
        &options
    ));
    assert!(!notice_urgent(&finish("DONE: BLOCKED: none"), &options));
    assert!(!notice_urgent(
        &finish("turn 3: DONE: BLOCKED: none"),
        &options
    ));
    let mut custom = options.clone();
    custom.markers = vec!["DONE:".to_owned(), "HALT:".to_owned()];
    assert!(!notice_urgent(&finish("BLOCKED: a decision"), &custom));
    assert!(!notice_urgent(&finish("HALT: a decision"), &custom));
    custom.markers.push("BLOCKED:".to_owned());
    assert!(notice_urgent(&finish("BLOCKED: a decision"), &custom));
    // A longer configured marker that also opens the verdict does not
    // take the exact `BLOCKED:` marker out of the set.
    custom.markers.push("BLOCKED: urgent".to_owned());
    assert!(notice_urgent(&finish("BLOCKED: urgent decision"), &custom));
    assert!(notice_urgent(
        &finish("turn 3: BLOCKED: urgent decision"),
        &custom
    ));
}

#[test]
fn a_headless_blocked_verdict_names_no_landing_holder() {
    let directory = landing_directory("headless-blocked");
    let queue = crate::landing_queue::path(&directory);
    crate::landing_queue::hold(&queue, "second", "lane", "gate green", 0.0).unwrap();
    let mut options = options();
    options.landing_queue = Some(queue);
    assert!(waiting_holders(&options, "lane", "turn 3: BLOCKED: a decision").is_empty());
    assert_eq!(
        waiting_holders(&options, "lane", "turn 3: DONE: BLOCKED: none").len(),
        1
    );
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn zero_interval_sends_even_when_the_last_digest_is_in_the_future() {
    let mut options = options();
    options.min_notice_interval = Duration::ZERO;
    let mut state = WatchState {
        last_notice_at: Some(2_000.0),
        pending: vec![digest_notice(
            "lane",
            EpisodeKind::ChildDone,
            "DONE: quiet work",
            1_000.0,
        )],
        ..WatchState::default()
    };
    let mut notifier = RecordingNotifier::default();
    flush_notices(&mut state, &mut notifier, 1_000.0, &options);
    assert_eq!(notifier.sent.len(), 1, "zero is one digest per pass");
}

#[test]
fn a_failed_digest_releases_no_hold_and_its_retry_reuses_the_id() {
    let directory = landing_directory("failed");
    let queue = crate::landing_queue::path(&directory);
    crate::landing_queue::hold(&queue, "second", "lane-a", "gate green", 0.0).unwrap();
    let mut options = options();
    options.landing_queue = Some(queue.clone());
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier {
        fail_attempts: 1,
        ..RecordingNotifier::default()
    };
    let seen = || {
        vec![
            observation("lane-a", "idle", Some(DONE_SCREEN)),
            observation("lane-b", "idle", Some(DONE_SCREEN)),
        ]
    };
    let mut probe = ScriptedProbe(vec![seen(), seen()]);
    let report = pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    assert_eq!(report["child_done"][0]["sent"], false, "{report}");
    assert_eq!(report["child_done"][0]["waiting"], true, "{report}");
    assert_eq!(state.pending.len(), 2, "nothing was told");
    assert_eq!(
        crate::landing_queue::load(&queue).unwrap().holds[0].released_by,
        None,
        "a failed digest releases no hold"
    );
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert_eq!(notifier.attempts[0], notifier.attempts[1]);
    assert!(state.pending.is_empty());
    assert!(crate::landing_queue::load(&queue).unwrap().holds[0]
        .released_by
        .is_some());
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn previous_build_pending_state_digests_without_repeating_a_finish() {
    // No #3014 field anywhere, a solo finish still pending, and a routine
    // batch already in flight under its own id.
    let turn = verdict_turn("DONE: the thing is complete");
    let mut state: WatchState = serde_json::from_value(json!({
        "agents": {
            "lane": {
                "screen_hash": 0, "screen_changed_at": 0.0,
                "episode": {"kind": "child-done", "since": 0.0,
                    "notified": false, "turn": turn}
            },
            "idler": {
                "screen_hash": 0, "screen_changed_at": 0.0,
                "episode": {"kind": "idle-no-verdict", "since": 0.0, "notified": false}
            }
        },
        "pending": [
            {"agent": "idler", "kind": "idle-no-verdict", "since": 0.0, "detail": ""},
            {"agent": "lane", "kind": "child-done", "since": 0.0,
             "detail": "DONE: the thing is complete"}
        ],
        "batches": [{"message_id": "agent-watch-old-batch",
                     "keys": ["idler:idle-no-verdict:0"]}]
    }))
    .unwrap();
    let options = options();
    let mut notifier = RecordingNotifier::default();
    let seen = || {
        vec![
            observation("lane", "idle", Some(DONE_SCREEN)),
            observation("idler", "idle", Some(IDLE_SCREEN)),
        ]
    };
    let mut probe = ScriptedProbe(vec![seen(), seen()]);
    pass(&mut probe, &mut notifier, &mut state, 100.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert_eq!(
        notifier.sent[0].2, "agent-watch-old-batch",
        "an in-flight batch keeps its id"
    );
    assert_eq!(notifier.sent[1].1.matches("- lane:").count(), 1);
    pass(&mut probe, &mut notifier, &mut state, 160.0, &options);
    assert_eq!(notifier.sent.len(), 2, "the finish is not repeated");
    // The new state names no new episode kind and only optional fields,
    // so the previous build's reader ignores what it does not know.
    let written = serde_json::to_value(&state).unwrap();
    assert!(written["agents"]["lane"]["turn_notice"].is_object());
    assert_eq!(written["agents"]["lane"]["episode"]["kind"], "child-done");
}

#[test]
fn one_turn_notices_once_per_level_whichever_kind_is_read_later() {
    const END: f64 = 10_000.0;
    let options = options();
    // Finish first, then the same end read as idle, then as a finish again.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![ended("lane", "idle", DONE_SCREEN, END)],
        vec![ended("lane", "idle", IDLE_SCREEN, END)],
        vec![ended("lane", "idle", IDLE_SCREEN, END)],
        vec![ended("lane", "idle", DONE_SCREEN, END)],
        vec![ended("lane", "idle", DONE_SCREEN, END)],
    ]);
    pass(&mut probe, &mut notifier, &mut state, END, &options);
    assert_eq!(notifier.sent.len(), 1, "the finish");
    pass(&mut probe, &mut notifier, &mut state, END + 900.0, &options);
    assert_eq!(
        notifier.sent.len(),
        1,
        "no idle threshold for the same turn"
    );
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 14_400.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 2, "the 4-hour level, once");
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 18_000.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 2, "the verdict again repeats no level");
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 86_401.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 3, "red still fires");
    assert_eq!(notifier.expiring[2].1, None);

    // Idle first, then the verdict for the same end.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![ended("lane", "idle", IDLE_SCREEN, END)],
        vec![ended("lane", "idle", DONE_SCREEN, END)],
        vec![ended("lane", "idle", DONE_SCREEN, END)],
    ]);
    pass(&mut probe, &mut notifier, &mut state, END + 900.0, &options);
    assert_eq!(notifier.sent.len(), 1, "the idle threshold");
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 1_000.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 1, "no finish at the same level");
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 14_400.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 2, "the next level still fires");
}

#[test]
fn a_finish_without_a_turn_end_suppresses_the_idle_threshold_until_working() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![observation("lane", "idle", Some(DONE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "working", Some("◆ working\n"))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 960.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    pass(&mut probe, &mut notifier, &mut state, 1_020.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 1_080.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 1_980.0, &options);
    assert_eq!(notifier.sent.len(), 2, "idleness after new work notices");
}

#[test]
fn a_pending_finish_read_as_idle_keeps_the_verdict_line() {
    let mut options = options();
    options.idle = Duration::from_secs(300);
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = WatchState {
        last_notice_at: Some(0.0),
        ..WatchState::default()
    };
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![observation("lane", "idle", Some(DONE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 120.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 420.0, &options);
    assert!(notifier.sent.is_empty());
    pass(&mut probe, &mut notifier, &mut state, 600.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("DONE: the thing is complete"));
    assert_eq!(notifier.sent[0].1.matches("- lane:").count(), 1);
}

#[test]
fn a_model_error_after_a_finish_still_notices() {
    const END: f64 = 10_000.0;
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut failed = observation("lane", "idle", Some("❯ \n"));
    failed.harness = Some("muse".to_owned());
    let mut activity = failed_turn(Some(503), "overloaded_error", END);
    activity.turn_ends = vec![crate::harness::transcript::TurnEnd {
        at: END,
        outcome: "failed".to_owned(),
    }];
    failed.transcript = Some(activity);
    let mut probe = ScriptedProbe(vec![
        vec![ended("lane", "idle", DONE_SCREEN, END)],
        vec![failed],
    ]);
    pass(&mut probe, &mut notifier, &mut state, END, &options);
    pass(&mut probe, &mut notifier, &mut state, END + 900.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(
        notifier.sent[1].1.contains("- lane:"),
        "{}",
        notifier.sent[1].1
    );
}

#[test]
fn a_status_request_and_an_episode_are_one_prompt_and_a_repage_keeps_one_live_copy() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut lane = observation("lane", "idle", Some(DONE_SCREEN));
    lane.recipient = Some("lieutenant".to_owned());
    let mut lieutenant = observation("lieutenant", "idle", Some(IDLE_SCREEN));
    lieutenant.has_delivered = false;
    let mut probe = StatusProbe::new(vec![status_request(
        "lane",
        "land A0 COORDINATOR_RESPOND_PLEASE",
    )]);
    probe.observations = vec![lane, lieutenant];
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{report} {:?}", notifier.sent);
    assert_eq!(notifier.sent[0].0, "lieutenant", "the manager, not the top");
    assert!(
        notifier.sent[0]
            .1
            .lines()
            .any(|line| line.starts_with("- lane:")
                && line.contains("DONE: the thing is complete")
                && line.contains("Status request waiting for you")),
        "{}",
        notifier.sent[0].1
    );
    assert_eq!(
        report["status_requests"]["pages"][0]["digest"].as_str(),
        Some(notifier.sent[0].2.as_str()),
        "{report}"
    );
    // Due to repage, but that digest still waits untyped: no second copy.
    notifier.waiting = vec![notifier.sent[0].2.clone()];
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 2_800.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{report}");
    assert_eq!(
        report["status_requests"]["pages"][0]["waiting"], true,
        "{report}"
    );
    // Gone from the queue, the repage is a routine line for the manager.
    notifier.waiting.clear();
    watch_agents_once(&mut probe, &mut notifier, &mut state, 2_860.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert_eq!(notifier.sent[1].0, "lieutenant");
    assert!(notifier.sent[1]
        .1
        .contains("Status request waiting for you"));
    assert!(
        !notifier.sent[1].1.contains("DONE:"),
        "{}",
        notifier.sent[1].1
    );
}

#[test]
fn a_status_request_inside_the_interval_waits_with_the_routine_lines() {
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = WatchState {
        last_notice_at: Some(1_000.0),
        pending: vec![digest_notice(
            "routine",
            EpisodeKind::ChildDone,
            "DONE: quiet work",
            1_010.0,
        )],
        ..WatchState::default()
    };
    let mut notifier = RecordingNotifier::default();
    let mut probe = StatusProbe::new(vec![status_request(
        "lane",
        "land A0 COORDINATOR_RESPOND_PLEASE",
    )]);
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_100.0, &options);
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    assert_eq!(state.pending_status.len(), 1);
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_600.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("- routine:"));
    assert!(notifier.sent[0].1.contains("- lane: Status request"));
}

#[test]
fn a_blocked_verdict_after_a_notified_idle_turn_still_bypasses() {
    const END: f64 = 10_000.0;
    const BLOCKED_SCREEN: &str = "◆ stopped\nBLOCKED: a decision is needed\n❯\n";
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![ended("lane", "idle", IDLE_SCREEN, END)],
        vec![ended("lane", "idle", BLOCKED_SCREEN, END)],
        vec![ended("lane", "idle", BLOCKED_SCREEN, END)],
    ]);
    pass(&mut probe, &mut notifier, &mut state, END + 900.0, &options);
    assert_eq!(notifier.sent.len(), 1, "the idle threshold");
    // The verdict stops being missed one pass later, well inside the
    // interval and at the same escalation level. Urgency is new
    // information the idle line never carried, so it is not deduped
    // away until the 4-hour level.
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 1_000.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(
        notifier.sent[1].1.contains("BLOCKED: a decision"),
        "{}",
        notifier.sent[1].1
    );
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 1_100.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 2, "and it is told once");
}

#[test]
fn a_finish_first_read_after_idle_carries_its_holders_at_the_next_level() {
    const END: f64 = 10_000.0;
    let directory = landing_directory("idle-first");
    let queue = crate::landing_queue::path(&directory);
    crate::landing_queue::hold(&queue, "second", "lane", "gate green", 0.0).unwrap();
    let mut options = options();
    options.landing_queue = Some(queue.clone());
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![ended("lane", "idle", IDLE_SCREEN, END)],
        vec![ended("lane", "idle", DONE_SCREEN, END)],
        vec![ended("lane", "idle", DONE_SCREEN, END)],
    ]);
    pass(&mut probe, &mut notifier, &mut state, END + 900.0, &options);
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 1_000.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 1, "once per level");
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 14_400.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(
        notifier.sent[1]
            .1
            .contains("Landing queue: second (gate green) waited on lane"),
        "the first finish line names the holder: {}",
        notifier.sent[1].1
    );
    assert!(crate::landing_queue::load(&queue).unwrap().holds[0]
        .released_by
        .is_some());
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn an_endless_finish_is_not_credited_with_an_older_turns_level() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(DONE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
        vec![observation("lane", "idle", Some(IDLE_SCREEN))],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 14_400.0, &options);
    assert_eq!(notifier.sent.len(), 1, "the old turn's 4-hour level");
    // A turn the watcher never saw working finishes at the threshold.
    // Crediting it with the older level would silence its own 4-hour
    // warning when the verdict stops being recognised.
    pass(&mut probe, &mut notifier, &mut state, 14_500.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    pass(&mut probe, &mut notifier, &mut state, 14_560.0, &options);
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        14_560.0 + 14_400.0,
        &options,
    );
    assert_eq!(notifier.sent.len(), 3, "{:?}", notifier.sent);
}

#[test]
fn a_crash_after_queueing_keeps_the_persisted_batch_beside_a_new_notice() {
    let directory = landing_directory("crash-intent");
    let path = directory.join("agent-watch-state.json");
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let mut state = WatchState::default();
    save_state(&mut state, &path).unwrap();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![vec![observation("lane-a", "idle", Some(DONE_SCREEN))]]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    let queued = notifier.sent[0].2.clone();

    // The watcher queued lane-a and died before the end-of-pass save.
    // Only what was persisted before the send may be used now, and lane-b
    // has become due meanwhile: lane-a must keep its recorded batch and
    // id, never join lane-b under a new digest id.
    let mut state = load_state(&path);
    assert_eq!(
        state.batches.len(),
        1,
        "the batch intent was persisted first"
    );
    assert_eq!(state.batches[0].message_id, queued);
    let both = || {
        vec![
            observation("lane-a", "idle", Some(DONE_SCREEN)),
            observation("lane-b", "idle", Some(DONE_SCREEN)),
        ]
    };
    let mut probe = ScriptedProbe(vec![both(), both()]);
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert_eq!(notifier.sent[1].2, queued, "the queue recognises the retry");
    assert!(
        !notifier.sent[1].1.contains("lane-b"),
        "{}",
        notifier.sent[1].1
    );
    pass(&mut probe, &mut notifier, &mut state, 660.0, &options);
    assert_eq!(notifier.sent.len(), 3, "{:?}", notifier.sent);
    assert!(
        notifier.sent[2].1.contains("- lane-b:"),
        "{}",
        notifier.sent[2].1
    );
    assert!(
        !notifier.sent[2].1.contains("lane-a"),
        "{}",
        notifier.sent[2].1
    );
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_batch_whose_intent_cannot_be_persisted_is_not_sent() {
    let directory = landing_directory("intent-unwritable");
    let path = directory.join("agent-watch-state.json");
    let mut state = WatchState::default();
    save_state(&mut state, &path).unwrap();
    fs::remove_dir_all(&directory).unwrap();
    fs::write(&directory, "not a directory").unwrap();
    state.pending.push(digest_notice(
        "lane",
        EpisodeKind::ChildDone,
        "DONE: quiet work",
        0.0,
    ));
    let mut notifier = RecordingNotifier::default();
    let (row, _) = flush_notices(&mut state, &mut notifier, 0.0, &options());
    assert!(notifier.sent.is_empty(), "{row} {:?}", notifier.sent);
    assert!(
        row["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("persist")),
        "{row}"
    );
    assert_eq!(state.batches.len(), 1, "the intent stays for a later pass");
    assert_eq!(state.pending.len(), 1);
    let _ = fs::remove_file(&directory);
}

#[test]
fn urgent_carries_routine_from_failed_batches_past_the_cap() {
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    // A routine line in a due failed batch is not retried alone beside
    // the urgent message.
    let routine = digest_notice("routine", EpisodeKind::ChildDone, "DONE: x", 1_010.0);
    let mut state = WatchState {
        last_notice_at: Some(1_000.0),
        batches: vec![failed_batch("old", &routine, 1_020.0)],
        pending: vec![
            routine,
            digest_notice("urgent", EpisodeKind::Dead, "gone", 1_020.0),
        ],
        ..WatchState::default()
    };
    let mut notifier = RecordingNotifier::default();
    flush_notices(&mut state, &mut notifier, 1_030.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("- routine:"));
    assert!(notifier.sent[0].1.contains("- urgent:"));

    // Nor do two retry-waiting batches starve or sit beside a dead agent
    // or a BLOCKED verdict: the cap bounds routine batches, not urgency.
    for urgent in [
        digest_notice("urgent", EpisodeKind::Dead, "gone", 1_020.0),
        digest_notice(
            "urgent",
            EpisodeKind::ChildDone,
            "BLOCKED: a decision is needed",
            1_020.0,
        ),
    ] {
        let first = digest_notice("routine-a", EpisodeKind::ChildDone, "DONE: a", 1_005.0);
        let second = digest_notice("routine-b", EpisodeKind::ChildDone, "DONE: b", 1_010.0);
        let mut state = WatchState {
            last_notice_at: Some(1_000.0),
            batches: vec![
                failed_batch("old-a", &first, 2_000.0),
                failed_batch("old-b", &second, 2_000.0),
            ],
            pending: vec![first, second, urgent],
            ..WatchState::default()
        };
        let mut notifier = RecordingNotifier::default();
        flush_notices(&mut state, &mut notifier, 1_030.0, &options);
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        for agent in ["routine-a", "routine-b", "urgent"] {
            assert!(
                notifier.sent[0].1.contains(&format!("- {agent}:")),
                "{}",
                notifier.sent[0].1
            );
        }
        assert!(state.batches.is_empty() && state.pending.is_empty());
    }

    // A status page in a failed batch rides the urgent message too.
    let page = PendingStatusPage {
        request: "lane:abc".to_owned(),
        agent: "lane".to_owned(),
        heading: "land".to_owned(),
        detail: "Status request waiting for you: land".to_owned(),
        pages_before: 0,
        due_at: 1_010.0,
        recipient: None,
        redirected: false,
    };
    let routine = digest_notice("routine", EpisodeKind::ChildDone, "DONE: x", 1_005.0);
    let mut batch = failed_batch("old-page", &routine, 2_000.0);
    batch.keys.push(page.key());
    let mut state = WatchState {
        last_notice_at: Some(1_000.0),
        batches: vec![batch],
        pending: vec![
            routine,
            digest_notice("urgent", EpisodeKind::Dead, "gone", 1_020.0),
        ],
        pending_status: vec![page],
        ..WatchState::default()
    };
    let mut notifier = RecordingNotifier::default();
    flush_notices(&mut state, &mut notifier, 1_030.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("- lane: Status request"));
    assert!(state.pending_status.is_empty());
}

#[test]
fn urgent_bypasses_the_cap_without_repeating_a_queued_batch() {
    let mut options = options();
    options.min_notice_interval = Duration::from_secs(600);
    let first = digest_notice("routine-a", EpisodeKind::ChildDone, "DONE: a", 1_005.0);
    let second = digest_notice("routine-b", EpisodeKind::ChildDone, "DONE: b", 1_010.0);
    let mut state = WatchState {
        last_notice_at: Some(1_000.0),
        batches: vec![
            failed_batch("old-a", &first, 2_000.0),
            failed_batch("old-b", &second, 2_000.0),
        ],
        pending: vec![
            first,
            second,
            digest_notice("urgent", EpisodeKind::Dead, "gone", 1_020.0),
        ],
        ..WatchState::default()
    };
    // Both old ids are proved still queued, so their lines are already
    // told and may not ride the urgent message as second copies. The
    // dead agent still goes out now, past the routine cap.
    let mut notifier = RecordingNotifier {
        waiting: vec!["old-a".to_owned(), "old-b".to_owned()],
        ..RecordingNotifier::default()
    };
    flush_notices(&mut state, &mut notifier, 1_030.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("- urgent:"));
    assert!(
        !notifier.sent[0].1.contains("routine"),
        "{}",
        notifier.sent[0].1
    );
    assert_eq!(state.batches.len(), 2);
}

#[test]
fn seen_working_with_a_transcript_spends_an_endless_finish() {
    let options = options();
    let seen = |status: &str, screen: &str| {
        let mut row = observation("lane", status, Some(screen));
        row.transcript = Some(Activity::default());
        row
    };
    // Idle without an end after the new work notices at its threshold.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![seen("idle", DONE_SCREEN)],
        vec![seen("working", "◆ working\n")],
        vec![seen("idle", IDLE_SCREEN)],
        vec![seen("idle", IDLE_SCREEN)],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 120.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 1_020.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);

    // The same verdict text after the new work is a new finish too: an
    // empty transcript names no turn that could prove otherwise.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![seen("idle", DONE_SCREEN)],
        vec![seen("working", "◆ working\n")],
        vec![seen("idle", DONE_SCREEN)],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 120.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
}

#[test]
fn a_working_flicker_before_the_same_turn_end_repeats_nothing() {
    const END: f64 = 10_000.0;
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![ended("lane", "idle", DONE_SCREEN, END)],
        vec![ended("lane", "working", "◆ working\n", END)],
        vec![ended("lane", "idle", IDLE_SCREEN, END)],
        vec![ended("lane", "idle", IDLE_SCREEN, END)],
    ]);
    pass(&mut probe, &mut notifier, &mut state, END, &options);
    pass(&mut probe, &mut notifier, &mut state, END + 60.0, &options);
    pass(&mut probe, &mut notifier, &mut state, END + 900.0, &options);
    pass(
        &mut probe,
        &mut notifier,
        &mut state,
        END + 1_800.0,
        &options,
    );
    assert_eq!(
        notifier.sent.len(),
        1,
        "the exact end proves the same turn: {:?}",
        notifier.sent
    );
}

#[test]
fn a_remembered_stamp_never_proves_a_finish_with_no_current_stamp() {
    // #3014 review probe: an end-less finish with transcript progress,
    // work with an empty transcript, then a wholly different finish with
    // an empty transcript. No current stamp was read for the second
    // finish, so remembered progress must not suppress it for good.
    let options = options();
    let seen = |status: &str, screen: &str, progress: Option<f64>| {
        let mut row = observation("lane", status, Some(screen));
        row.transcript = Some(Activity {
            last_progress_at: progress,
            ..Activity::default()
        });
        row
    };
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![seen("idle", DONE_SCREEN, Some(50.0))],
        vec![seen("working", "◆ working\n", None)],
        vec![seen(
            "idle",
            "◆ other\nDONE: a wholly different second task\n❯\n",
            None,
        )],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 100.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 160.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 220.0, &options);
    assert_eq!(
        notifier.sent.len(),
        2,
        "new finish after work: {:?}",
        notifier.sent
    );

    // Nor without a working pass: a different verdict whose current read
    // names no turn is judged by its text, not by the stored stamp.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![seen("idle", DONE_SCREEN, Some(50.0))],
        vec![seen(
            "idle",
            "◆ other\nDONE: a wholly different second task\n❯\n",
            None,
        )],
    ]);
    pass(&mut probe, &mut notifier, &mut state, 100.0, &options);
    pass(&mut probe, &mut notifier, &mut state, 160.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
}

#[test]
fn a_stamp_flicker_is_retained_when_the_verdict_stops_being_recognised() {
    // #3014 review probe: the same prompt stamp read again after a
    // working pass proves that pass was a flicker, so the same turn read
    // later as idle without a verdict owes no second notice.
    let options = options();
    let seen = |status: &str, screen: &str| {
        let mut row = observation("lane", status, Some(screen));
        row.transcript = Some(Activity {
            prompt_at: Some(50.0),
            ..Activity::default()
        });
        row
    };
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ScriptedProbe(vec![
        vec![seen("idle", DONE_SCREEN)],
        vec![seen("working", "◆ working\n")],
        vec![seen("idle", DONE_SCREEN)],
        vec![seen("idle", IDLE_SCREEN)],
        vec![seen("idle", IDLE_SCREEN)],
    ]);
    for at in [100.0, 160.0, 220.0, 280.0, 1_400.0] {
        pass(&mut probe, &mut notifier, &mut state, at, &options);
    }
    assert_eq!(
        notifier.sent.len(),
        1,
        "stamp flicker same turn: {:?}",
        notifier.sent
    );
}

#[test]
fn a_pacing_reminder_reaches_its_sender_once_an_hour() {
    // #3131: the middle of the path. The writer the drain shares,
    // the real ingest, and the real digest flush run here; the
    // drain-level test in agent.rs proves receipts, sender, spend,
    // and root from a queue, and neither test types into a pane.
    // An agent sender is the stamped case; ordinary owner input
    // routes to the recipient, which the second reminder pins.
    let directory = landing_directory("pacing-reminders");
    let now = 36_100.0;
    crate::agent::record_pacing_budget(&directory, "lane", "coordinator", 12, 12, now);
    crate::agent::record_pacing_budget(&directory, "lane", "coordinator", 13, 12, now + 60.0);
    // Owner console input has no agent sender to message, so that
    // reminder goes to the lane that can consolidate instead.
    crate::agent::record_pacing_budget(&directory, "human@host-a", "wide-lane", 4, 4, now);
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    ingest_pacing_reminders(&mut state, &directory, now);
    assert_eq!(
        state.pending_status.len(),
        2,
        "{:?}",
        state.pending_status.len()
    );
    flush_notices(&mut state, &mut notifier, now, &options);
    assert!(
        notifier.sent.iter().any(|(to, text, _)| to == "lane"
            && text.contains("owner budget for coordinator is exhausted (12/12")),
        "{:?}",
        notifier.sent
    );
    assert!(
        notifier
            .sent
            .iter()
            .any(|(to, text, _)| to == "wide-lane" && text.contains("latest from human@host-a")),
        "{:?}",
        notifier.sent
    );
    // A sent reminder must not return inside the hour, even though
    // every drain pass rewrites the exhausted budget.
    let sent = notifier.sent.len();
    crate::agent::record_pacing_budget(&directory, "lane", "coordinator", 14, 12, now + 120.0);
    ingest_pacing_reminders(&mut state, &directory, now + 120.0);
    flush_notices(&mut state, &mut notifier, now + 120.0, &options);
    assert_eq!(notifier.sent.len(), sent, "{:?}", notifier.sent);
    // Sending a pacing line records no status-file page.
    assert!(
        state.status_pages.is_empty(),
        "{:?}",
        state.status_pages.keys().collect::<Vec<_>>()
    );
    let _ = fs::remove_dir_all(&directory);
}

fn tier0_options() -> WatchAgentsOptions {
    WatchAgentsOptions {
        pacing: agent_queue::pacing::Policy::default(),
        ..options()
    }
}

fn idle_coordinator(state: &mut WatchState) {
    state
        .agents
        .entry("coordinator".to_owned())
        .or_default()
        .last_status = Some("idle".to_owned());
}

#[test]
fn tier0_coalesces_and_never_sinks_actionable_kinds() {
    let options = tier0_options();
    for kind in [
        EpisodeKind::ApprovalPrompt,
        EpisodeKind::ApiError,
        EpisodeKind::Dead,
    ] {
        assert!(!tier0::is_tier0(
            &digest_notice("a", kind, "x", 0.0),
            &options
        ));
    }
    assert!(!tier0::is_tier0(
        &digest_notice("a", EpisodeKind::ChildDone, "BLOCKED: no", 0.0),
        &options
    ));
    let mut red = digest_notice("a", EpisodeKind::IdleNoVerdict, "x", 0.0);
    red.idle_level = Some(1);
    assert!(!tier0::is_tier0(&red, &options));
    let mut state = WatchState::default();
    idle_coordinator(&mut state);
    state.pending = vec![
        digest_notice("lane-a", EpisodeKind::ChildDone, "DONE: a", 0.0),
        digest_notice("lane-b", EpisodeKind::IdleNoVerdict, "idle", 10.0),
        digest_notice("lane-c", EpisodeKind::ApprovalPrompt, "approve", 20.0),
    ];
    let mut notifier = RecordingNotifier::default();
    flush_notices(&mut state, &mut notifier, 100.0, &options);
    // Urgent overtook tier0, and tier0's two lines rode one digest.
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("lane-c") && !notifier.sent[0].1.contains("lane-a"));
    assert!(notifier.sent[1].1.contains("lane-a") && notifier.sent[1].1.contains("lane-b"));
    assert!(notifier.sent[1].1.starts_with("[agentctl daemon] "));
    assert_eq!(state.tier0_live.len(), 1);
}

#[test]
fn tier0_waits_for_idle_then_the_cap_releases_it() {
    let options = tier0_options();
    let mut state = WatchState::default();
    state.pending.push(digest_notice(
        "lane-a",
        EpisodeKind::ChildDone,
        "DONE: a",
        0.0,
    ));
    let mut notifier = RecordingNotifier::default();
    flush_notices(&mut state, &mut notifier, 5000.0, &options);
    assert!(notifier.sent.is_empty(), "busy or unknown recipient");
    idle_coordinator(&mut state);
    let sends = tier0::flush(&mut state, &mut notifier, 5000.0, &options);
    assert_eq!(sends[0].row["gate"], "cap");
}

#[test]
fn dispatched_before_drain_sends_nothing_and_latest_verdict_wins() {
    let options = tier0_options();
    let mut state = WatchState::default();
    idle_coordinator(&mut state);
    state.pending = vec![digest_notice(
        "lane-a",
        EpisodeKind::ChildDone,
        "DONE: old",
        0.0,
    )];
    let mut notifier = RecordingNotifier::default();
    tier0::flush(&mut state, &mut notifier, 100.0, &options);
    let live = notifier.sent[0].2.clone();
    notifier.waiting.push(live.clone());
    // The coordinator dispatched it: pending input invalidates the copy.
    let mut row = observation("lane-a", "idle", Some(IDLE_SCREEN));
    row.has_pending = true;
    tier0::revalidate(&mut state, &mut notifier, &[row], &options);
    assert_eq!(notifier.withdrawn.len(), 1);
    assert!(state.tier0_live.is_empty());
    // A newer verdict is the only one the next digest carries.
    state.pending = vec![digest_notice(
        "lane-a",
        EpisodeKind::ChildDone,
        "DONE: new",
        200.0,
    )];
    tier0::flush(&mut state, &mut notifier, 300.0, &options);
    assert!(notifier.sent.last().unwrap().1.contains("DONE: new"));
    assert!(!notifier.sent.last().unwrap().1.contains("DONE: old"));
}

#[test]
fn the_cap_flushes_every_valid_tier0_entry_in_one_digest() {
    let options = tier0_options();
    let mut state = WatchState::default();
    idle_coordinator(&mut state);
    let mut rows = Vec::new();
    for (index, age) in [1800.0, 1200.0, 600.0, 60.0, 10.0].into_iter().enumerate() {
        let name = format!("lane-{index}");
        let notice = digest_notice(
            &name,
            EpisodeKind::ChildDone,
            &format!("DONE: {index}"),
            5000.0 - age,
        );
        state.agents.entry(name.clone()).or_default().episode = Some(Episode {
            kind: EpisodeKind::ChildDone,
            since: notice.since,
            notified: false,
            notified_at: None,
            turn: None,
            turn_stamp: None,
            window: None,
        });
        state.pending.push(notice);
        // The youngest subject went back to work, so it isn't valid.
        rows.push(observation(
            &name,
            if index == 4 { "working" } else { "idle" },
            Some(IDLE_SCREEN),
        ));
    }
    let mut notifier = RecordingNotifier::default();
    tier0::revalidate(&mut state, &mut notifier, &rows, &options);
    let sends = tier0::flush(&mut state, &mut notifier, 5000.0, &options);
    assert_eq!(sends.len(), 1);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert_eq!(sends[0].row["gate"], "cap");
    assert_eq!(sends[0].row["entry_count"], 4);
    assert_eq!(sends[0].row["oldest_age_seconds"], 1800.0);
    for index in 0..4 {
        assert!(notifier.sent[0].1.contains(&format!("DONE: {index}")));
    }
    assert!(!notifier.sent[0].1.contains("DONE: 4"));
    assert!(state.pending.is_empty(), "their timers are cleared");
}

#[test]
fn a_withdrawn_tier0_digest_keeps_its_still_valid_entries() {
    let options = tier0_options();
    let mut state = WatchState::default();
    idle_coordinator(&mut state);
    for (name, at) in [("lane-a", 0.0), ("lane-b", 10.0)] {
        let notice = digest_notice(name, EpisodeKind::ChildDone, &format!("DONE: {name}"), at);
        state.agents.entry(name.to_owned()).or_default().episode = Some(Episode {
            kind: EpisodeKind::ChildDone,
            since: notice.since,
            notified: false,
            notified_at: None,
            turn: None,
            turn_stamp: None,
            window: None,
        });
        state.pending.push(notice);
    }
    let mut notifier = RecordingNotifier::default();
    tier0::flush(&mut state, &mut notifier, 100.0, &options);
    notifier.waiting.push(notifier.sent[0].2.clone());
    let mut dispatched = observation("lane-a", "idle", Some(IDLE_SCREEN));
    dispatched.has_pending = true;
    tier0::revalidate(
        &mut state,
        &mut notifier,
        &[dispatched, observation("lane-b", "idle", Some(IDLE_SCREEN))],
        &options,
    );
    assert_eq!(notifier.withdrawn.len(), 1);
    assert_eq!(
        state
            .pending
            .iter()
            .map(|n| n.agent.as_str())
            .collect::<Vec<_>>(),
        ["lane-b"],
        "the flush marked lane-b notified, so only this restore can tell it"
    );
    tier0::flush(&mut state, &mut notifier, 300.0, &options);
    let text = &notifier.sent.last().unwrap().1;
    assert!(
        text.contains("DONE: lane-b") && !text.contains("DONE: lane-a"),
        "{text}"
    );
}
