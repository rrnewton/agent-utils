//! #2995 agentctl-idle-warnings: idle and child-done episodes timed
//! from the harness turn end, escalating at the configured threshold, 4
//! hours, and 12 hours, with a red alert over 24 hours. Every pass is
//! driven by the watcher's injected clock and synthetic observations.

use super::*;

const END: f64 = 10_000.0;
const HOUR: f64 = 3600.0;

fn ended(mut row: Observation, end: f64) -> Observation {
    row.transcript = Some(Activity {
        turn_ends: vec![crate::harness::transcript::TurnEnd {
            at: end,
            outcome: "completed".to_owned(),
        }],
        ..Activity::default()
    });
    row
}

fn one(
    state: &mut WatchState,
    notifier: &mut RecordingNotifier,
    options: &WatchAgentsOptions,
    now: f64,
    rows: Vec<Observation>,
) -> Value {
    let mut probe = ScriptedProbe(vec![rows]);
    pass(&mut probe, notifier, state, now, options)
}

#[test]
fn idle_escalates_from_the_turn_end_to_the_lieutenant() {
    let options = options(); // 15-minute idle threshold
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut worker = ended(observation("worker", "idle", Some(IDLE_SCREEN)), END);
    worker.recipient = Some("lieutenant".to_owned());
    // The lieutenant rests with no work of its own, so it takes notices.
    let mut lieutenant = observation("lieutenant", "idle", Some(IDLE_SCREEN));
    lieutenant.has_delivered = false;
    let rows = vec![worker, lieutenant];
    // First seen ten minutes after the end: due at end + threshold, not at
    // first-seen + threshold.
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 600.0,
        rows.clone(),
    );
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 899.0,
        rows.clone(),
    );
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    let due = one(
        &mut state,
        &mut notifier,
        &options,
        END + 900.0,
        rows.clone(),
    );
    assert_eq!(due["episodes"][0]["since"], END, "{due}");
    assert_eq!(due["episodes"][0]["turn_end_at"], END, "{due}");
    assert_eq!(due["episodes"][0]["idle_level"], 0, "{due}");
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(
        notifier.sent[0].1.contains("without a DONE:"),
        "{}",
        notifier.sent[0].1
    );
    // Each further level once: 4 hours, 12 hours, and red only *over* 24.
    for (now, sent) in [
        (END + 4.0 * HOUR - 1.0, 1),
        (END + 4.0 * HOUR, 2),
        (END + 4.0 * HOUR + 60.0, 2),
        (END + 12.0 * HOUR, 3),
        (END + 24.0 * HOUR, 3),
        (END + 24.0 * HOUR + 1.0, 4),
        (END + 30.0 * HOUR, 4),
    ] {
        one(&mut state, &mut notifier, &options, now, rows.clone());
        assert_eq!(notifier.sent.len(), sent, "at {now}: {:?}", notifier.sent);
    }
    assert!(
        notifier.sent[1].1.contains("IDLE WARNING"),
        "{}",
        notifier.sent[1].1
    );
    assert!(
        notifier.sent[1].1.contains("4-hour"),
        "{}",
        notifier.sent[1].1
    );
    assert!(
        notifier.sent[2].1.contains("12-hour"),
        "{}",
        notifier.sent[2].1
    );
    assert!(
        notifier.sent[3].1.contains("RED ALERT"),
        "{}",
        notifier.sent[3].1
    );
    assert!(
        notifier.sent[3].1.contains("over 24 hours"),
        "{}",
        notifier.sent[3].1
    );
    assert!(
        notifier.sent.iter().all(|(to, _, _)| to == "lieutenant"),
        "every level goes to the nearest reachable manager: {:?}",
        notifier.sent
    );
    // Distinct notices, so no queue ID or batch can swallow an escalation.
    let ids: BTreeSet<&String> = notifier.sent.iter().map(|(_, _, id)| id).collect();
    assert_eq!(ids.len(), 4);
}

#[test]
fn child_done_is_timed_from_the_turn_end_and_escalates() {
    let mut options = options();
    options.child_done = Duration::from_secs(600);
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let rows = vec![ended(observation("worker", "idle", Some(DONE_SCREEN)), END)];
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 599.0,
        rows.clone(),
    );
    assert!(notifier.sent.is_empty(), "first seen is not the clock");
    let due = one(
        &mut state,
        &mut notifier,
        &options,
        END + 600.0,
        rows.clone(),
    );
    assert_eq!(due["episodes"][0]["since"], END, "{due}");
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 4.0 * HOUR,
        rows.clone(),
    );
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(
        notifier.sent[1].1.contains("4-hour"),
        "{}",
        notifier.sent[1].1
    );
    assert!(
        notifier.sent[1].1.contains("DONE:"),
        "{}",
        notifier.sent[1].1
    );
    // The escalation wording is rendered at send time, never stored in the
    // verdict the finish dedupe compares (#1226).
    let verdict = state.agents["worker"].child_done_verdict.clone().unwrap();
    assert!(!verdict.contains("WARNING"), "{verdict}");
    // Straight past 24 hours: one red alert, not the 12-hour level as well.
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 24.0 * HOUR + 1.0,
        rows,
    );
    assert_eq!(notifier.sent.len(), 3, "{:?}", notifier.sent);
    assert!(
        notifier.sent[2].1.contains("RED ALERT"),
        "{}",
        notifier.sent[2].1
    );
}

#[test]
fn a_legacy_notified_episode_adopts_the_end_without_a_duplicate() {
    // State as an older watcher wrote it: timed from first-seen, the one
    // threshold notice sent, and none of the #2995 fields. The future
    // fields stand in for an older reader meeting the new ones: no watcher
    // state struct denies unknown fields, and no new episode kind exists.
    let mut state: WatchState = serde_json::from_value(json!({
        "agents": {"lane": {
            "episode": {"kind": "idle-no-verdict", "since": END + 1800.0,
                        "notified": true, "notified_at": END + 2700.0,
                        "a_future_field": 1},
            "screen_hash": 0, "screen_changed_at": END + 1800.0,
            "another_future_field": {"x": true}
        }},
        "pending": [], "last_notice_at": END + 2700.0
    }))
    .unwrap();
    let options = options();
    let mut notifier = RecordingNotifier::default();
    let rows = vec![ended(observation("lane", "idle", Some(IDLE_SCREEN)), END)];
    let report = one(
        &mut state,
        &mut notifier,
        &options,
        END + HOUR,
        rows.clone(),
    );
    assert!(
        notifier.sent.is_empty(),
        "no duplicate at the same level: {:?}",
        notifier.sent
    );
    assert_eq!(
        report["episodes"][0]["since"], END,
        "the end is adopted: {report}"
    );
    let idle = state.agents["lane"].idle_episode.as_ref().unwrap();
    assert_eq!(
        (idle.turn_end_at, idle.notified_level),
        (Some(END), Some(0))
    );
    // A level the older watcher never had still fires.
    one(&mut state, &mut notifier, &options, END + 4.0 * HOUR, rows);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(
        notifier.sent[0].1.contains("4-hour"),
        "{}",
        notifier.sent[0].1
    );
    // A pending notice with no level (older watcher) and one with a level
    // plus a field this build does not know both read; the threshold key is
    // the legacy key and an escalation's key names its level.
    let legacy: PendingNotice = serde_json::from_value(json!({
        "agent": "lane", "kind": "idle-no-verdict", "since": END, "detail": "d"
    }))
    .unwrap();
    assert_eq!(legacy.idle_level, None);
    assert_eq!(legacy.key(), "lane:idle-no-verdict:10000");
    let escalated: PendingNotice = serde_json::from_value(json!({
        "agent": "lane", "kind": "idle-no-verdict", "since": END, "detail": "d",
        "idle_level": 2, "a_future_field": true
    }))
    .unwrap();
    assert_eq!(escalated.key(), "lane:idle-no-verdict:10000:idle2");
}

#[test]
fn a_new_turn_end_is_a_new_episode_however_short_the_missed_turn() {
    // Idle: the ends are five minutes apart, inside the clock slack a
    // jittering screen timer gets, but an exact end gets none.
    let mut options = options();
    options.idle = Duration::from_secs(60);
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let idle = |end| vec![ended(observation("lane", "idle", Some(IDLE_SCREEN)), end)];
    one(&mut state, &mut notifier, &options, END + 60.0, idle(END));
    assert_eq!(notifier.sent.len(), 1);
    let report = one(
        &mut state,
        &mut notifier,
        &options,
        END + 359.0,
        idle(END + 300.0),
    );
    assert_eq!(report["episodes"][0]["since"], END + 300.0, "{report}");
    assert_eq!(notifier.sent.len(), 1, "the new episode is not due yet");
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 360.0,
        idle(END + 300.0),
    );
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);

    // The same verdict text on a new end is a new finish, not the #1226
    // dedupe's unchanged verdict, and it is then told only once.
    let options = super::options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let done = |end| vec![ended(observation("lane", "idle", Some(DONE_SCREEN)), end)];
    one(&mut state, &mut notifier, &options, END, done(END));
    assert_eq!(notifier.sent.len(), 1);
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 300.0,
        done(END + 300.0),
    );
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 600.0,
        done(END + 300.0),
    );
    assert_eq!(
        notifier.sent.len(),
        2,
        "the new finish once: {:?}",
        notifier.sent
    );
}

#[test]
fn standing_is_the_idle_exception_and_pinned_alone_is_not() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut standing = ended(observation("resting", "idle", Some(IDLE_SCREEN)), END);
    standing.standing = true;
    standing.pinned = true;
    let mut pinned = ended(observation("ordered-first", "idle", Some(IDLE_SCREEN)), END);
    pinned.pinned = true;
    let report = one(
        &mut state,
        &mut notifier,
        &options,
        END + 24.0 * HOUR + 1.0,
        vec![standing, pinned],
    );
    assert_eq!(report["standing"], json!(["resting"]), "{report}");
    assert_eq!(report["episodes"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["episodes"][0]["agent"], "ordered-first", "{report}");
    assert_eq!(report["episodes"][0]["pinned"], true, "{report}");
    assert_eq!(report["episodes"][0]["idle_level"], 3, "{report}");
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(
        notifier.sent[0].1.contains("RED ALERT"),
        "{}",
        notifier.sent[0].1
    );
    assert!(
        !notifier.sent[0].1.contains("resting"),
        "{}",
        notifier.sent[0].1
    );
}

#[test]
fn no_turn_end_falls_back_to_first_seen_and_late_sight_owes_one_warning() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let rows = vec![observation("lane", "idle", Some(IDLE_SCREEN))];
    one(&mut state, &mut notifier, &options, END, rows.clone());
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 899.0,
        rows.clone(),
    );
    assert!(notifier.sent.is_empty());
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 900.0,
        rows.clone(),
    );
    one(&mut state, &mut notifier, &options, END + 4.0 * HOUR, rows);
    assert_eq!(
        notifier.sent.len(),
        2,
        "the fallback clock still escalates: {:?}",
        notifier.sent
    );
    assert!(state.agents["lane"]
        .idle_episode
        .as_ref()
        .unwrap()
        .turn_end_at
        .is_none());

    // First seen 13 hours after the end: the 12-hour warning alone.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let rows = vec![ended(observation("lane", "idle", Some(IDLE_SCREEN)), END)];
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 13.0 * HOUR,
        rows.clone(),
    );
    one(&mut state, &mut notifier, &options, END + 14.0 * HOUR, rows);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(
        notifier.sent[0].1.contains("12-hour"),
        "{}",
        notifier.sent[0].1
    );
}

#[test]
fn headless_and_api_error_episodes_use_their_turn_ends() {
    // A headless finish: timed from `turn.completed`, not the first pass.
    let options = options();
    let mut state = WatchState::default();
    let view = crate::headless::watch::View {
        turn_completed_at: Some(END),
        last_outcome: Some("completed".to_owned()),
        last_text: vec!["DONE: landed".to_owned()],
        ..view_at(9, END)
    };
    let row = update_episode(&mut state, &headless("idle", view), END + HOUR, &options).unwrap();
    assert_eq!(row["kind"], "child-done", "{row}");
    assert_eq!(row["since"], END, "{row}");
    assert_eq!(state.pending[0].since, END);
    assert_eq!(state.pending[0].idle_level, Some(0));

    // A turn that ended on an API error idles and escalates like any other.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut lane = observation("lane", "idle", Some("\u{276f} \n"));
    lane.harness = Some("muse".to_owned());
    let mut activity = failed_turn(Some(503), "failed", END);
    activity.turn_ends = vec![crate::harness::transcript::TurnEnd {
        at: END,
        outcome: "failed".to_owned(),
    }];
    lane.transcript = Some(activity);
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 900.0,
        vec![lane.clone()],
    );
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 4.0 * HOUR,
        vec![lane],
    );
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(
        notifier.sent[1].1.contains("4-hour"),
        "{}",
        notifier.sent[1].1
    );
    assert!(
        notifier.sent[1].1.contains("API error"),
        "{}",
        notifier.sent[1].1
    );
}

#[test]
fn a_turn_during_downtime_does_not_inherit_the_old_level() {
    let options = options();
    // Older state, notified, then a new turn ends well after notification.
    let mut state: WatchState = serde_json::from_value(json!({
        "agents": {"lane": {
            "episode": {"kind": "idle-no-verdict", "since": END + 1800.0,
                        "notified": true, "notified_at": END + 2700.0},
            "screen_hash": 0, "screen_changed_at": END + 1800.0}},
        "pending": [], "last_notice_at": END + 2700.0
    }))
    .unwrap();
    let mut notifier = RecordingNotifier::default();
    let new_end = END + 2.0 * HOUR;
    let rows = vec![ended(
        observation("lane", "idle", Some(IDLE_SCREEN)),
        new_end,
    )];
    one(&mut state, &mut notifier, &options, new_end + 900.0, rows);
    assert_eq!(
        notifier.sent.len(),
        1,
        "threshold again: {:?}",
        notifier.sent
    );

    // Fallback episode already at 4 hours, then a readable new end.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let plain = vec![observation("lane", "idle", Some(IDLE_SCREEN))];
    one(&mut state, &mut notifier, &options, END, plain.clone());
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 900.0,
        plain.clone(),
    );
    one(&mut state, &mut notifier, &options, END + 4.0 * HOUR, plain);
    assert_eq!(notifier.sent.len(), 2);
    let new_end = END + 5.0 * HOUR;
    let rows = vec![ended(
        observation("lane", "idle", Some(IDLE_SCREEN)),
        new_end,
    )];
    one(&mut state, &mut notifier, &options, new_end + 900.0, rows);
    assert_eq!(
        notifier.sent.len(),
        3,
        "not level 1 inherited: {:?}",
        notifier.sent
    );

    // Same finish text, no remembered end, new turn during downtime.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    one(
        &mut state,
        &mut notifier,
        &options,
        END,
        vec![observation("lane", "idle", Some(DONE_SCREEN))],
    );
    assert_eq!(notifier.sent.len(), 1);
    let new_end = END + 2.0 * HOUR;
    let rows = vec![ended(
        observation("lane", "idle", Some(DONE_SCREEN)),
        new_end,
    )];
    one(&mut state, &mut notifier, &options, new_end, rows);
    assert_eq!(notifier.sent.len(), 2, "new finish: {:?}", notifier.sent);
}

#[test]
fn headless_without_a_completion_keeps_first_seen_and_red_never_expires() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let rows = vec![headless("idle", view_at(9, END))];
    for (now, sent) in [
        (END, 0),
        (END + 900.0, 1),
        (END + 1500.0, 1),
        (END + 4.0 * HOUR, 2),
        (END + 24.0 * HOUR + 1.0, 3),
    ] {
        one(&mut state, &mut notifier, &options, now, rows.clone());
        assert_eq!(notifier.sent.len(), sent, "at {now}: {:?}", notifier.sent);
    }
    assert!(
        notifier.sent[2].1.contains("RED ALERT"),
        "{}",
        notifier.sent[2].1
    );
    assert_eq!(
        notifier.expiring.last().map(|(_, ttl, _)| *ttl),
        Some(None),
        "a red alert has no TTL: {:?}",
        notifier.expiring
    );
    // A red child-done alert likewise.
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let rows = vec![ended(observation("lane", "idle", Some(DONE_SCREEN)), END)];
    one(
        &mut state,
        &mut notifier,
        &options,
        END + 24.0 * HOUR + 1.0,
        rows,
    );
    assert!(
        notifier.sent[0].1.contains("RED ALERT"),
        "{}",
        notifier.sent[0].1
    );
    assert_eq!(notifier.expiring.last().map(|(_, ttl, _)| *ttl), Some(None));
}
