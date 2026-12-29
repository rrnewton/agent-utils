//! The harvest (design section 8): a locked snapshot of the channel's listing, written off the
//! node by a create-only credential after each window, so a coordinator that lost the node can
//! still read what the channel holds. Each test is named for what it proves.

use super::super::export::{HarvestAuth, JournalObject, JournalResult, JournalSink, PutOutcome};
use super::super::nodefiles::{save, HarvestCredential, HARVEST_CREDENTIAL};
use super::*;

fn prefix(lab: &Lab) -> String {
    lab.node().sections.export.journal.prefix
}

fn copies(lab: &Lab) -> Vec<(String, JournalObject)> {
    lab.p
        .backend
        .journal
        .read_prefix(&prefix(lab))
        .into_iter()
        .map(|(key, body)| (key, serde_json::from_str(&body).expect("a journal object")))
        .collect()
}

fn harvest_actions(lab: &Lab) -> Vec<Action> {
    lab.p
        .backend
        .reports
        .iter()
        .flat_map(|(_, report)| report.actions.clone())
        .filter(|action| matches!(action, Action::HarvestAcked(_) | Action::HarvestFailed(_)))
        .collect()
}

/// Run to the first teardown fire.
fn to_teardown(lab: &mut Lab) {
    let effective = lab.lease().effective;
    let now = lab.p.backend.node_clock.now();
    lab.advance(effective - now - 1);
}

#[test]
fn nothing_is_harvested_before_a_window_has_covered_anything() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.covers, None, "no window has closed");
    assert_eq!(export.harvest.acked, None);
    assert!(copies(&lab).is_empty());
    assert_eq!(lab.p.backend.journal.puts(), 0);
}

#[test]
fn the_harvest_writes_a_locked_snapshot_under_the_pinned_prefix_after_the_window() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    let covers = export.harvest.covers.expect("W2 set covers");
    assert_eq!(export.harvest.acked, Some(covers));
    assert_eq!(export.harvest.error, None);
    assert!(export.journal.prefix.starts_with(&policy.journal_prefix));
    assert!(
        export.journal.prefix.contains(INC),
        "the key includes the incarnation"
    );
    let found = copies(&lab);
    assert_eq!(found.len(), 1);
    let (key, object) = &found[0];
    assert_eq!(*key, format!("{}{covers}.json", export.journal.prefix));
    assert_eq!(object.node_revision, covers);
    let JournalResult::Listing(listing) = &object.result else {
        panic!("a listing was expected, got {:?}", object.result);
    };
    assert_eq!(listing.operations.len(), 1);
    assert!(listing.operations[0].teardown_allowed);
    assert!(listing.operations[0]
        .exported
        .iter()
        .all(|entry| entry.destination.off_node()));
    assert!(harvest_actions(&lab).contains(&Action::HarvestAcked(covers)));
}

#[test]
fn a_failed_harvest_is_retried_every_fire_including_after_torn_down_and_never_gates_delete() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.journal.set_unreachable(true);
    lab.advance(policy.lane_lease + HOUR);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Exported);
    assert_eq!(
        node.sections.teardown_disk,
        DiskState::DeletedVerified,
        "the delete did not wait"
    );
    assert_eq!(
        node.sections.export.harvest.error.as_deref(),
        Some("destination-unreachable")
    );
    assert_eq!(node.sections.export.harvest.acked, None);
    let failures = harvest_actions(&lab)
        .iter()
        .filter(|action| matches!(action, Action::HarvestFailed(_)))
        .count();
    assert!(
        failures >= 2,
        "a failed harvest is tried again at the next fire: {failures}"
    );
    lab.p.backend.journal.set_unreachable(false);
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, export.harvest.covers);
    assert_eq!(export.harvest.error, None);
    assert_eq!(copies(&lab).len(), 1);
}

#[test]
fn the_harvest_put_is_create_if_absent_and_already_exists_counts_as_acknowledged() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // The object lands, but the answer is lost: the node sees a timeout.
    lab.p.backend.journal.fail_after_create.set(true);
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval); // exactly one teardown fire
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, None);
    assert_eq!(export.harvest.error.as_deref(), Some("timeout"));
    assert_eq!(lab.p.backend.journal.puts(), 1, "the first put did land");
    lab.p.backend.journal.fail_after_create.set(false);
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(
        export.harvest.acked, export.harvest.covers,
        "\"already exists\" is the ack"
    );
    assert_eq!(lab.p.backend.journal.puts(), 1, "nothing was written twice");
    assert_eq!(export.harvest.error, None);
}

#[test]
fn a_lost_acknowledgement_converges_even_after_torn_down() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.journal.fail_after_create.set(true);
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval); // exactly one teardown fire
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
    assert_eq!(lab.node().sections.export.harvest.acked, None);
    lab.p.backend.journal.fail_after_create.set(false);
    lab.advance(HOUR);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, export.harvest.covers);
    assert_eq!(copies(&lab).len(), 1);
}

#[test]
fn covers_is_moved_only_by_the_window_writes_and_later_writes_leave_it() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.advance(policy.lane_lease + HOUR);
    let node = lab.node();
    let covers = node.sections.export.harvest.covers.unwrap();
    assert!(
        node.sections.observation.node_revision > covers,
        "the delete and the verify were written after the window and did not move covers"
    );
}

#[test]
fn an_expired_harvest_credential_fails_the_harvest_with_credential_expired_and_retries() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let scope = prefix(&lab);
    let mut store = lab.p.backend.store();
    let mut stale = HarvestCredential {
        incarnation: INC.to_owned(),
        expires: 0,
        destination: "bucket-0".to_owned(),
        prefix: scope.clone(),
    };
    save(&mut store, HARVEST_CREDENTIAL, &stale).unwrap();
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.error.as_deref(), Some("credential-expired"));
    assert_eq!(export.harvest.acked, None);
    assert!(lab
        .p
        .backend
        .journal
        .refusals()
        .iter()
        .all(|r| r.ends_with("credential-expired")));
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
    // A fresh credential (the coordinator's renewal) lets the next fire acknowledge it.
    stale.expires = lab.p.backend.node_clock.now() + 10 * HOUR;
    save(&mut store, HARVEST_CREDENTIAL, &stale).unwrap();
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, export.harvest.covers);
}

#[test]
fn the_harvest_credential_is_create_only_and_scoped_to_its_own_incarnation_prefix() {
    let lab = {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab
    };
    let scope = prefix(&lab);
    let mut sink = lab.p.backend.journal.clone();
    let auth = HarvestAuth {
        expires: lab.p.backend.node_clock.now() + HOUR,
        destination: "bucket-0".to_owned(),
        prefix: scope.clone(),
    };
    let inside = format!("{scope}7.json");
    assert_eq!(
        sink.put_if_absent(&auth, &inside, "{}"),
        Ok(PutOutcome::Created)
    );
    assert_eq!(
        sink.put_if_absent(&auth, &inside, "{\"other\":1}"),
        Ok(PutOutcome::AlreadyExists),
        "a second put never overwrites"
    );
    assert_eq!(
        lab.p.backend.journal.read_prefix(&scope),
        vec![(inside.clone(), "{}".to_owned())]
    );
    let outside = format!("{}other-incarnation/7.json", lab.policy().journal_prefix);
    assert_eq!(
        sink.put_if_absent(&auth, &outside, "{}"),
        Err("outside-credential-scope".to_owned())
    );
    assert!(lab
        .p
        .backend
        .journal
        .refusals()
        .iter()
        .any(|r| r.starts_with(&outside)));
}

#[test]
fn the_harvest_is_bounded_by_its_own_budget() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.journal.set_takes(policy.harvest + 1);
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.error.as_deref(), Some("harvest-timeout"));
    assert_eq!(
        export.harvest.acked, None,
        "a put that ran over its budget is not an ack"
    );
    assert_eq!(lab.p.backend.journal.puts(), 1);
    lab.p.backend.journal.set_takes(0);
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, export.harvest.covers);
    assert_eq!(
        lab.p.backend.journal.puts(),
        1,
        "the retry found the object and wrote nothing"
    );
}

#[test]
fn an_unknown_assignment_after_seeding_is_harvested_as_a_node_error() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.lose_store();
    lab.advance(policy.lane_lease + HOUR);
    let found = copies(&lab);
    assert!(!found.is_empty(), "the node says what it could not read");
    let JournalResult::Error { error, detail } = &found[0].1.result else {
        panic!("an error object was expected, got {:?}", found[0].1.result);
    };
    assert_eq!(error, "unknown-assignment");
    assert!(
        detail.contains("assignment"),
        "the first line of the channel's text: {detail}"
    );
}

#[test]
fn a_listing_that_ate_the_harvest_budget_makes_no_put() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // The listing itself takes longer than the whole harvest budget: the put is never made.
    lab.p.backend.channel.listing_takes = policy.harvest + 1;
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.error.as_deref(), Some("harvest-timeout"));
    assert_eq!(
        lab.p.backend.journal.puts(),
        0,
        "no put after a spent budget"
    );
    assert_eq!(export.harvest.acked, None);
    lab.p.backend.channel.listing_takes = 0;
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, export.harvest.covers);
    assert_eq!(lab.p.backend.journal.puts(), 1);
}

#[test]
fn the_harvest_credential_is_scoped_to_its_destination_as_well_as_its_prefix() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let scope = prefix(&lab);
    let mut sink = lab.p.backend.journal.clone();
    let elsewhere = HarvestAuth {
        expires: lab.p.backend.node_clock.now() + HOUR,
        destination: "another-bucket".to_owned(),
        prefix: scope.clone(),
    };
    assert_eq!(
        sink.put_if_absent(&elsewhere, &format!("{scope}1.json"), "{}"),
        Err("outside-credential-scope".to_owned())
    );
    assert!(lab.p.backend.journal.read_prefix(&scope).is_empty());
}

#[test]
fn the_listing_is_read_with_the_node_credential_and_a_missing_one_fails_the_listing_not_the_put() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let mut store = lab.p.backend.store();
    store
        .write(super::super::nodefiles::NODE_CREDENTIAL, "{broken")
        .unwrap();
    lab.advance(policy.lane_lease + HOUR);
    // The harvest credential is fine, so the node still writes what it could not list: an error
    // object, which reads as a node error rather than as an empty listing.
    let found = copies(&lab);
    assert!(!found.is_empty());
    let JournalResult::Error { error, detail } = &found[0].1.result else {
        panic!("an error object was expected, got {:?}", found[0].1.result);
    };
    assert_eq!(error, "other");
    assert!(detail.contains("credential-expired"), "{detail}");
}
