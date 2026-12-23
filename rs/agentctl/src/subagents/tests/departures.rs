//! Departure preparation's wrapper facts: outcome reconciliation, the
//! nonce binding, departure cancel, a dry-run stale retirement, and
//! the send that clears a finished stamp.

use super::*;
// Directly, because `coordination` in this module names the sibling
// test module the glob brought in, not the production one.
use crate::subagents::coordination::{read_departures, write_departure};

fn outcome(irreversible: bool, published: bool) -> StopRouteOutcome {
    StopRouteOutcome {
        irreversible,
        published,
    }
}

#[test]
fn outcome_reconciliation_covers_every_record_and_route_pairing() {
    // An absent record clears the token whatever the route reported,
    // which is the slot removal that failed after a clean archival.
    for route in [
        outcome(false, false),
        outcome(true, false),
        outcome(true, true),
        outcome(false, true),
    ] {
        assert_eq!(
            reconcile_departure(None, "old", route),
            DepartureReconciliation::ClearToken
        );
        // A successor or a revived generation clears the old token
        // too, and its own fresh marker names another token.
        assert_eq!(
            reconcile_departure(Some("new"), "old", route),
            DepartureReconciliation::ClearToken
        );
    }
    // The same token after a halt, a closed pane, a stopped wrapper
    // or an ambiguous publication keeps every marker.
    for route in [
        outcome(true, false),
        outcome(true, true),
        outcome(false, true),
    ] {
        assert_eq!(
            reconcile_departure(Some("old"), "old", route),
            DepartureReconciliation::Keep
        );
    }
    // The same token after a clean refusal removes only this
    // attempt's nonce, which one token now shares, so a concurrent
    // attempt refuses as cancelled and repeats rather than stopping
    // a lane whose marker fell.
    assert_eq!(
        reconcile_departure(Some("old"), "old", outcome(false, false)),
        DepartureReconciliation::RemoveOwn
    );

    // A publication the helper proved rolled back isn't irreversible,
    // and one it couldn't is, whatever order the facts arrive in.
    let mut route = StopRouteOutcome::default();
    route.publication(false);
    assert_eq!(route, outcome(false, false));
    route.publication(true);
    assert_eq!(route, outcome(true, true));
    route.publication(false);
    assert_eq!(route, outcome(true, true));
}

#[test]
fn the_inner_check_binds_token_and_nonce_together() {
    assert_eq!(
        departure_binding("old", "old", true),
        DepartureBinding::Bound
    );
    // A cancel in the gap, and a replacement or revive in the gap.
    // A replaced record refuses as replaced even when its marker is
    // also gone, since the repeat has to judge a new generation.
    assert_eq!(
        departure_binding("old", "old", false),
        DepartureBinding::Cancelled
    );
    assert_eq!(
        departure_binding("old", "new", true),
        DepartureBinding::Replaced
    );
    assert_eq!(
        departure_binding("old", "new", false),
        DepartureBinding::Replaced
    );
}

#[test]
fn cancel_clears_current_and_older_markers_and_reports_a_finished_stop() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let registry = fixture.root.join("registry");
    let record = manager.load("worker").unwrap();
    let own = write_departure(&registry, "worker", &record.token).unwrap();
    let concurrent = write_departure(&registry, "worker", &record.token).unwrap();
    let older = write_departure(&registry, "worker", "older-generation").unwrap();

    // No token clears every marker for the current token, and only
    // those: the older generation's marker needs its own remedy.
    let cancelled = manager.org_departure_cancel("worker", None).unwrap();
    assert_eq!(cancelled["outcome"], "cancelled", "{cancelled}");
    let removed: Vec<&str> = cancelled["cancelled"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(removed.contains(&own.nonce.as_str()));
    assert!(removed.contains(&concurrent.nonce.as_str()));
    let standing = read_departures(&registry);
    assert_eq!(standing.markers.len(), 1);
    assert_eq!(standing.markers[0].nonce, older.nonce);

    // A named token reaches the older generation a successor
    // replaced, which no other remedy can reach.
    let cancelled = manager
        .org_departure_cancel("worker", Some("older-generation"))
        .unwrap();
    assert_eq!(cancelled["cancelled"][0], older.nonce, "{cancelled}");
    assert!(read_departures(&registry).markers.is_empty());

    // No record and a named token: the stop the cancel was racing
    // already finished, and the named marker still clears.
    let stranded = write_departure(&registry, "gone", "gone-generation").unwrap();
    let finished = manager
        .org_departure_cancel("gone", Some("gone-generation"))
        .unwrap();
    assert_eq!(finished["outcome"], "stop-already-finished", "{finished}");
    assert_eq!(finished["cancelled"][0], stranded.nonce);

    // No record and no token, with a marker standing, refuses by
    // name and clears nothing.
    let kept = write_departure(&registry, "gone", "other-generation").unwrap();
    let error = manager.org_departure_cancel("gone", None).unwrap_err();
    assert!(error.to_string().contains("gone"), "{error}");
    assert!(error.to_string().contains("--token"), "{error}");
    assert_eq!(read_departures(&registry).markers[0].nonce, kept.nonce);
}

#[test]
fn a_dry_run_stale_retirement_and_a_wrong_digest_move_nothing() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let registry = fixture.root.join("registry");
    let path = registry.join("agents/worker/agent.json");
    let bytes = fs::read(&path).unwrap();
    let record = manager.read_record("worker").unwrap();
    let options = RetireStaleOptions {
        expected_token: record.token.clone(),
        expected_record_sha256: format!("{:x}", Sha256::digest(&bytes)),
        expected_revive_sha256: None,
        replacement_pane: None,
        replacement_session: None,
        dry_run: true,
    };
    fixture.client.panes.lock().unwrap().clear();
    let report = manager
        .retire_stale_registration("worker", &options)
        .unwrap();
    assert_eq!(report["dry_run"], true, "{report}");
    assert!(report["departure"].is_null(), "{report}");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(read_departures(&registry).markers.is_empty());
    assert!(
        !registry.join("archive").exists()
            || fs::read_dir(registry.join("archive"))
                .unwrap()
                .next()
                .is_none()
    );

    // A wrong digest on the real path refuses in the preflight, so it
    // prepares nothing and costs nobody their span.
    let wrong = RetireStaleOptions {
        expected_record_sha256: "0".repeat(64),
        dry_run: false,
        ..options
    };
    assert!(manager.retire_stale_registration("worker", &wrong).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(read_departures(&registry).markers.is_empty());
}

fn queued(id: &str) -> QueueResult {
    QueueResult {
        message_id: id.to_owned(),
        delivered: Vec::new(),
        quarantined: Vec::new(),
        pending: vec![id.to_owned()],
        cancelled: Vec::new(),
        unknown: Vec::new(),
        superseded: Vec::new(),
        blocked: None,
        blocked_id: None,
        reclassified: Vec::new(),
        outcome: agent::QueueOutcome::Pending,
    }
}

#[test]
fn only_new_work_bearing_prompts_count_as_landed() {
    for kind in SendKind::ALL {
        assert_eq!(
            send_newly_landed(kind, false, &Ok(queued("m-1"))),
            kind.work_bearing(),
            "{kind:?}"
        );
        // A duplicate ID answers an old prompt, whatever its kind.
        assert!(
            !send_newly_landed(kind, true, &Ok(queued("m-1"))),
            "{kind:?}"
        );
    }
    let mut cancelled = queued("m-1");
    cancelled.pending.clear();
    cancelled.cancelled.push("m-1".to_owned());
    assert!(!send_newly_landed(
        SendKind::Ordinary,
        false,
        &Ok(cancelled)
    ));
    // Another prompt's delivery in the same drain isn't this send's.
    let mut other = queued("m-1");
    other.pending.clear();
    other.delivered.push("someone-else".to_owned());
    assert!(!send_newly_landed(SendKind::Ordinary, false, &Ok(other)));
    let pending = |still_queued| {
        Err(AgentError::Pending(agent::UndeliveredMessage {
            message: "not ready".to_owned(),
            message_id: "m-1".to_owned(),
            artifact: PathBuf::from("/queue"),
            still_queued,
            blocked_id: None,
        }))
    };
    assert!(send_newly_landed(SendKind::Brief, false, &pending(true)));
    assert!(!send_newly_landed(SendKind::Brief, false, &pending(false)));
    assert!(!send_newly_landed(
        SendKind::WatcherNotice,
        false,
        &pending(true)
    ));
}

#[test]
fn a_new_work_bearing_send_clears_the_stamp_and_notices_dont() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    manager
        .queue_identified_kind(
            "worker",
            "old work",
            None,
            None,
            Some("dup-1"),
            SendKind::Ordinary,
        )
        .unwrap();
    let mut record = manager.load("worker").unwrap();
    record.set_finished(Some(&Finished::verdict(
        false,
        1.0,
        None,
        None,
        "DONE: the lane finished",
    )));
    manager.save(&record).unwrap();
    let stamped = || manager.read_record("worker").unwrap().finished().is_some();
    assert!(stamped());

    // A duplicate ID, a watcher notice, a charter, a status request
    // and a restart notice all leave the stamp standing.
    manager
        .queue_identified_kind(
            "worker",
            "old work",
            None,
            None,
            Some("dup-1"),
            SendKind::Ordinary,
        )
        .unwrap();
    assert!(stamped(), "a duplicate ID cleared the stamp");
    for (id, kind) in [
        ("n-1", SendKind::WatcherNotice),
        ("n-2", SendKind::Charter),
        ("n-3", SendKind::StatusRequest),
        ("n-4", SendKind::RestartNotice),
        ("n-5", SendKind::BridgeNotice),
        ("n-6", SendKind::Restore),
    ] {
        manager
            .queue_identified_kind("worker", "a notice", None, None, Some(id), kind)
            .unwrap();
        assert!(stamped(), "{kind:?} cleared the stamp");
    }

    manager
        .queue_identified_kind(
            "worker",
            "new work",
            None,
            None,
            Some("w-1"),
            SendKind::Ordinary,
        )
        .unwrap();
    assert!(!stamped(), "new ordinary work kept the stamp");
}

#[test]
fn harness_held_input_cancels_a_verdict_but_not_a_dead_stamp() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let token = manager.load("worker").unwrap().token;
    let now = unix_seconds();
    let verdict = Finished::verdict(false, now - 60.0, None, None, "DONE: shipped");
    let outcome = manager
        .stamp_finished_and_rehome("worker", &verdict, 2, Some(&token), now)
        .unwrap();
    assert!(
        matches!(
            outcome,
            FinishedTransaction::CancelledByWork {
                queued_inputs: 2,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(manager.read_record("worker").unwrap().finished().is_none());

    // A successor that won the gap gets no stamp either.
    let outcome = manager
        .stamp_finished_and_rehome("worker", &verdict, 0, Some("another-generation"), now)
        .unwrap();
    assert!(
        matches!(outcome, FinishedTransaction::Changed { .. }),
        "{outcome:?}"
    );

    // A dead lane won't run the input it holds, so the stamp lands.
    let outcome = manager
        .stamp_finished_and_rehome(
            "worker",
            &Finished::dead(now - 3600.0),
            2,
            Some(&token),
            now,
        )
        .unwrap();
    assert!(
        matches!(outcome, FinishedTransaction::Stamped { .. }),
        "{outcome:?}"
    );
}

#[test]
fn one_token_keeps_one_departure_marker_through_a_resume() {
    // A resume that re-prepares a lane its journal already marked
    // answers with the nonce the journal recorded, rather than
    // adding a second one every later reader has to guess between.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let first = write_departure(&registry, "worker", "worker-generation").unwrap();
    let again = write_departure(&registry, "worker", "worker-generation").unwrap();
    assert_eq!(again.nonce, first.nonce);
    assert_eq!(again.began_at, first.began_at);
    assert_eq!(read_departures(&registry).markers.len(), 1);

    // Duplicates an older build left beside one converge on the
    // next write, and a marker under the name a rename moved the
    // lane from doesn't outrank the one naming it now.
    let duplicate_nonce = new_journal_id().unwrap();
    let mut duplicate = serde_json::to_value(&first).unwrap();
    duplicate["nonce"] = json!(duplicate_nonce);
    duplicate["agent"] = json!("worker-old");
    agent::atomic_json(
        &registry
            .join("departures")
            .join(format!("{duplicate_nonce}.json")),
        &duplicate,
    )
    .unwrap();
    assert_eq!(read_departures(&registry).markers.len(), 2);
    let converged = write_departure(&registry, "worker", "worker-generation").unwrap();
    assert_eq!(converged.nonce, first.nonce);
    let markers = read_departures(&registry).markers;
    assert_eq!(markers.len(), 1, "{markers:?}");
    assert_eq!(markers[0].agent, "worker");

    // A successor's generation still takes its own marker, and a
    // lane renamed since its marker stood keeps the nonce under
    // its new name.
    let successor = write_departure(&registry, "worker", "worker-successor").unwrap();
    assert_ne!(successor.nonce, first.nonce);
    assert_eq!(read_departures(&registry).markers.len(), 2);
    let renamed = write_departure(&registry, "renamed", "worker-generation").unwrap();
    assert_eq!(renamed.nonce, first.nonce);
    assert_eq!(renamed.agent, "renamed");
    let markers = read_departures(&registry).markers;
    assert_eq!(markers.len(), 2, "{markers:?}");
    assert!(
        markers
            .iter()
            .any(|marker| marker.token == "worker-generation" && marker.agent == "renamed"),
        "{markers:?}"
    );
}
