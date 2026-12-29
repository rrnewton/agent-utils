//! The harvest (design section 8): a locked snapshot of the channel's listing, written off the
//! node by a create-only credential after each window, so a coordinator that lost the node can
//! still read what the channel holds. Each test is named for what it proves.

use super::super::export::{HarvestAuth, JournalObject, JournalResult, PutOutcome};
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
fn a_configured_journal_prefix_is_what_establish_pins_and_the_harvest_writes_under() {
    let mut lab = Lab::new();
    lab.p.policy.journal_prefix = "custom/journal-root/".to_owned();
    let _ = lab.est();
    lab.lane_works();
    let pinned = lab.row().export.journal.clone();
    assert_eq!(pinned.prefix, format!("custom/journal-root/{INC}/"));
    assert_eq!(
        lab.node().sections.export.journal,
        pinned,
        "the node holds the pair the coordinator recorded"
    );
    let harvest_credential: super::super::nodefiles::HarvestCredential =
        super::super::nodefiles::load(
            &lab.p.backend.store(),
            super::super::nodefiles::HARVEST_CREDENTIAL,
        )
        .expect("the harvest credential");
    assert_eq!(harvest_credential.prefix, pinned.prefix);
    assert_eq!(harvest_credential.destination, pinned.destination);
    lab.advance(lab.policy().lane_lease + HOUR);
    let found = copies(&lab);
    assert_eq!(found.len(), 1);
    assert!(
        found[0].0.starts_with(&pinned.prefix),
        "the copy lands under the configured prefix: {}",
        found[0].0
    );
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

// ---------- the first copy of a covers, a transient read failure, and a later covers ----------

use super::super::census::ChannelHolds;
use super::super::channel::OutputKind;
use super::super::host::NodeHost;
use super::super::nodefiles::{Declaration, DECLARATION};

fn with_evidence(request: &mut PlacementRequest) {
    request.outputs.push(DeclaredOutput {
        output_id: "evidence".to_owned(),
        path: "outputs/result.txt".to_owned(),
        kind: OutputKind::LargeEvidence,
    });
}

/// Where the channel will hold the evidence object, so a test can make exactly that read fail.
fn evidence_locator(lab: &Lab) -> String {
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).expect("declaration");
    let facts = lab
        .p
        .backend
        .host()
        .read_outputs(&declaration.incarnation_root, &declaration.outputs);
    let sha = facts
        .iter()
        .find(|(id, _)| id == "evidence")
        .and_then(|(_, facts)| facts.as_ref())
        .expect("the evidence file exists")
        .sha256
        .clone();
    lab.p
        .backend
        .channel
        .destination_for(OutputKind::LargeEvidence, &sha)
        .expect("a destination")
        .locator
}

/// The names of the outputs the newest copy lists as held.
fn held_in(copy: &JournalObject) -> Vec<String> {
    let JournalResult::Listing(listing) = &copy.result else {
        panic!("a listing was expected, got {:?}", copy.result);
    };
    listing
        .operations
        .iter()
        .flat_map(|op| op.exported.iter().map(|entry| entry.output_id.clone()))
        .collect()
}

#[test]
fn the_first_copy_for_a_covers_is_the_copy_of_record_and_a_transient_read_failure_only_under_reports(
) {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    // The channel's read of the evidence object fails at listing time (a transient Manifold
    // failure), and the put's answer is lost, so the harvest is retried.
    let locator = evidence_locator(&lab);
    lab.p.backend.channel.unreadable.insert(locator);
    lab.p.backend.journal.fail_after_create.set(true);
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let first = copies(&lab);
    assert_eq!(first.len(), 1);
    assert!(
        !held_in(&first[0].1).contains(&"evidence".to_owned()),
        "the failed read only under-reports: {:?}",
        held_in(&first[0].1)
    );
    // The failure clears and the retry runs with a listing that would now be complete. The copy
    // for that `covers` is the one that landed first, and it is left alone.
    lab.p.backend.channel.unreadable.clear();
    lab.p.backend.journal.fail_after_create.set(false);
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, export.harvest.covers, "acknowledged");
    let after = copies(&lab);
    assert_eq!(after.len(), 1, "no second copy for the same covers");
    assert_eq!(after[0], first[0], "the copy of record is unchanged");
    assert_eq!(lab.p.backend.journal.puts(), 1);
    // Reconciled from it, the reading is an under-report: the evidence object is listed as not
    // held, though the channel does hold it.
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("the row");
    let reading = row.export_reconciliation.expect("a reading");
    assert_ne!(reading.channel_holds, ChannelHolds::All);
    assert!(
        reading
            .missing
            .iter()
            .any(|m| m.output_id.as_deref() == Some("evidence")),
        "{:?}",
        reading.missing
    );
}

#[test]
fn a_later_covers_supersedes_an_under_reporting_copy() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    // A second declared output the lane has not written keeps the first window Partial, so
    // another window, under a later `covers`, follows.
    let _ = lab
        .establish_with(|request| {
            with_evidence(request);
            request.outputs.push(DeclaredOutput {
                output_id: "late".to_owned(),
                path: "outputs/late.txt".to_owned(),
                kind: OutputKind::LargeEvidence,
            });
        })
        .expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    let locator = evidence_locator(&lab);
    lab.p.backend.channel.unreadable.insert(locator);
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Partial);
    let first = copies(&lab);
    assert_eq!(first.len(), 1);
    let first_revision = first[0].1.node_revision;
    assert!(!held_in(&first[0].1).contains(&"evidence".to_owned()));
    // The read failure clears and the lane writes its last file: the next window exports whole
    // under a later `covers`.
    lab.p.backend.channel.unreadable.clear();
    lab.host().write_file("/work/outputs/late.txt", 64);
    lab.advance(3 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    let later = copies(&lab);
    assert!(later.len() >= 2, "{} copies", later.len());
    assert!(
        later.contains(&first[0]),
        "the earlier copy was never replaced"
    );
    let newest = later
        .iter()
        .max_by_key(|(_, copy)| copy.node_revision)
        .unwrap();
    assert!(newest.1.node_revision > first_revision);
    assert!(held_in(&newest.1).contains(&"evidence".to_owned()));
    // Reconciled at gone, the newest copy wins whatever the older one said.
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("the row");
    let reading = row.export_reconciliation.expect("a reading");
    assert_eq!(reading.journal_as_of, Some(newest.1.node_revision));
    assert!(reading
        .objects
        .iter()
        .any(|object| object.output_id == "evidence"));
}

// ---------- the client's limit, and what the harvest credential cannot do ----------

#[test]
fn a_hung_put_is_abandoned_at_its_limit_and_only_that_much_time_passes() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.journal.set_takes(1_000_000);
    to_teardown(&mut lab);
    let before = lab.p.backend.mono.now();
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.error.as_deref(), Some("harvest-timeout"));
    assert_eq!(export.harvest.acked, None);
    assert_eq!(
        lab.p.backend.journal.puts(),
        1,
        "the abandoned put had already landed"
    );
    let passed = lab.p.backend.mono.now() - before;
    assert!(
        passed < policy.poll_interval + policy.harvest + 1,
        "the client stopped waiting at its limit, not at {passed} s"
    );
    // The retry finds the object and acknowledges once the destination answers in time.
    lab.p.backend.journal.set_takes(0);
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.acked, export.harvest.covers);
    assert_eq!(lab.p.backend.journal.puts(), 1);
}

#[test]
fn a_listing_that_runs_past_the_harvest_limit_is_abandoned_with_no_put_and_only_that_much_time() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.listing_takes = 1_000_000;
    to_teardown(&mut lab);
    let before = lab.p.backend.mono.now();
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.harvest.error.as_deref(), Some("harvest-timeout"));
    assert_eq!(
        lab.p.backend.journal.puts(),
        0,
        "no put after a listing that gave out"
    );
    assert!(lab.p.backend.mono.now() - before < policy.poll_interval + policy.harvest + 1);
}

#[test]
fn the_harvest_credential_can_neither_read_list_nor_delete() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let scope = prefix(&lab);
    let object = copies(&lab).remove(0);
    let mut sink = lab.p.backend.journal.clone();
    let auth = HarvestAuth {
        expires: lab.p.backend.node_clock.now() + HOUR,
        destination: "bucket-0".to_owned(),
        prefix: scope.clone(),
    };
    use super::super::export::JournalSink;
    assert_eq!(
        sink.read_as(&auth, &object.0),
        Err("harvest-credential-cannot-read".to_owned())
    );
    assert_eq!(
        sink.list_as(&auth, &scope),
        Err("harvest-credential-cannot-list".to_owned())
    );
    assert_eq!(
        sink.delete_as(&auth, &object.0),
        Err("harvest-credential-cannot-delete".to_owned())
    );
    assert_eq!(copies(&lab).len(), 1, "nothing was deleted");
    assert_eq!(copies(&lab)[0], object);
    assert!(
        lab.p.backend.journal.refusals().len() >= 3,
        "each refusal is recorded"
    );
    let expired = HarvestAuth { expires: 0, ..auth };
    assert_eq!(
        sink.read_as(&expired, &object.0),
        Err("credential-expired".to_owned())
    );
}
