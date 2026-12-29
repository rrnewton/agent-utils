//! The coordinator's reconciliation after `gone` (design section 8): what the channel still holds,
//! read from the newest harvested copy of the node's journal, or, when none parses, what the node
//! last reported, labelled as such. Unit tests of `reconcile` over journal copies built by hand,
//! plus the adapter's own reading after a node vanishes. Each test is named for what it proves.

use super::super::census::{ChannelHolds, ReconSource};
use super::super::channel::{
    ChannelConfig, ColdHome, Destination, EmptyRescue, ExportStatusReport, ExportedEntry,
    OperationsReport, ReceiptStatus, RefusedEntry,
};
use super::super::export::{
    ExportSection, HarvestAuth, Journal, JournalObject, JournalResult, ReceiptRef, Remaining,
};
use super::super::reconcile::reconcile;
use super::*;

const PREFIX: &str = "journal/inc-1/";

fn row(armed: bool) -> Row {
    let policy = PlacementPolicy::proposal();
    let mut row = Row::intent(
        INC,
        owner(),
        "fake",
        &[(Category::Slot, GIB)],
        &policy,
        START,
        ExportSection::fresh(
            request().actor,
            Journal {
                destination: "bucket-0".to_owned(),
                prefix: PREFIX.to_owned(),
                config_digest: String::new(),
            },
        ),
    );
    row.arming_started = armed;
    row
}

fn manifold(locator: &str) -> Destination {
    Destination {
        store: "manifold".to_owned(),
        locator: locator.to_owned(),
    }
}

fn on_node(locator: &str) -> Destination {
    Destination {
        store: "tree".to_owned(),
        locator: locator.to_owned(),
    }
}

fn entry(output_id: &str, sha: &str, destination: Destination) -> ExportedEntry {
    ExportedEntry {
        output_id: output_id.to_owned(),
        kind: if output_id == "rescue" {
            OutputKind::RescueBundle
        } else {
            OutputKind::LargeEvidence
        },
        commit: "head-1".to_owned(),
        sha256: sha.to_owned(),
        bytes: 10,
        destination,
        expires_at: START + 30 * 24 * HOUR,
        owner: "lane-owner".to_owned(),
    }
}

fn empty_proof() -> EmptyRescue {
    EmptyRescue {
        head: "head-1".to_owned(),
        upstream: "origin/main".to_owned(),
        ahead: 0,
        behind: 0,
        porcelain_status: String::new(),
        unpushed_refs: Vec::new(),
        stash_entries: 0,
        quiesced_at: START,
        captured_at: START,
    }
}

fn op(
    id: &str,
    status: ReceiptStatus,
    exported: Vec<ExportedEntry>,
    remaining: Vec<RefusedEntry>,
    empty_rescue: Option<EmptyRescue>,
) -> ExportStatusReport {
    ExportStatusReport {
        operation_id: id.to_owned(),
        assignment_id: Some("assignment-1".to_owned()),
        status,
        teardown_allowed: status == ReceiptStatus::Exported,
        exported,
        remaining,
        empty_rescue,
        cold_storage: String::new(),
    }
}

fn refused(output_id: &str, name: &str) -> RefusedEntry {
    RefusedEntry {
        output_id: Some(output_id.to_owned()),
        name: name.to_owned(),
        detail: format!("{name} detail"),
    }
}

fn listing(operations: Vec<ExportStatusReport>) -> JournalResult {
    JournalResult::Listing(OperationsReport {
        assignment_id: "assignment-1".to_owned(),
        op_prefix: "export:inc-1:".to_owned(),
        operations,
    })
}

fn copy(revision: u64, result: JournalResult) -> (String, String) {
    let object = JournalObject {
        node_revision: revision,
        taken_at: START + revision as i64,
        result,
    };
    (
        format!("{PREFIX}{revision}.json"),
        serde_json::to_string(&object).unwrap(),
    )
}

fn read(row: &Row, copies: &[(String, String)]) -> super::super::census::Reconciliation {
    reconcile(
        row,
        copies,
        &request().outputs,
        START + 5 * HOUR,
        &PlacementPolicy::proposal(),
        false,
    )
}

fn good_operation() -> ExportStatusReport {
    op(
        "export:inc-1:1",
        ReceiptStatus::Exported,
        vec![
            entry("handoff", "aa", manifold("m/handoff")),
            entry("rescue", "bb", manifold("m/rescue")),
        ],
        Vec::new(),
        None,
    )
}

fn missing_names(reading: &super::super::census::Reconciliation) -> Vec<(Option<String>, String)> {
    reading
        .missing
        .iter()
        .map(|entry| (entry.output_id.clone(), entry.name.clone()))
        .collect()
}

#[test]
fn a_row_with_arming_started_false_is_not_applicable_with_every_field_set() {
    let reading = read(&row(false), &[copy(3, listing(vec![good_operation()]))]);
    assert_eq!(reading.channel_holds, ChannelHolds::NotApplicable);
    assert_eq!(reading.source, None, "null only for not_applicable");
    assert!(reading.finished);
    assert!(reading.objects.is_empty() && reading.missing.is_empty());
    assert_eq!(reading.best_operation, None);
    assert_eq!(reading.rescue, None);
    assert!(!reading.ask);
    assert_eq!(reading.read_at, START + 5 * HOUR);
    // The two fields the name is about: a copy exists in this run, and still neither is set.
    assert_eq!(reading.journal_as_of, None, "no copy is read for it");
    assert_eq!(reading.newer_unreadable, None);
}

#[test]
fn a_row_that_may_have_armed_is_read_even_without_a_copy() {
    let reading = read(&row(true), &[]);
    assert_eq!(reading.channel_holds, ChannelHolds::Unread);
    assert_eq!(reading.source, Some(ReconSource::NoHarvest));
    assert_eq!(reading.journal_as_of, None);
    assert_eq!(reading.newer_unreadable, None);
    assert_eq!(reading.best_operation, None);
    assert_eq!(reading.read_at, START + 5 * HOUR);
    assert!(
        !reading.ask,
        "no phase seen and the effective time not reached"
    );
    assert!(
        reading.objects.is_empty(),
        "nothing is held that was not read"
    );
    assert_eq!(
        reading.missing.len(),
        request().outputs.len(),
        "every declared output is listed once, as not read"
    );
}

#[test]
fn newer_unreadable_is_null_when_no_copy_exists() {
    let reading = read(&row(true), &[]);
    assert_eq!(reading.newer_unreadable, None);
    assert_eq!(reading.journal_as_of, None);
    // And with only copies that do not parse there is nothing newer than the one read, because
    // none was read: the field names a copy newer than a *read* copy.
    let (key, _) = copy(7, listing(vec![good_operation()]));
    let reading = read(&row(true), &[(key, "not json".to_owned())]);
    assert_eq!(reading.journal_as_of, None);
}

#[test]
fn all_is_one_operation_reading_exported_and_nothing_is_stitched_across_operations() {
    let first = op(
        "export:inc-1:1",
        ReceiptStatus::Partial,
        vec![entry("handoff", "aa", manifold("m/handoff"))],
        vec![refused("rescue", "rescue-missing")],
        None,
    );
    let second = op(
        "export:inc-1:2",
        ReceiptStatus::Partial,
        vec![entry("rescue", "bb", manifold("m/rescue"))],
        vec![refused("handoff", "output-missing")],
        None,
    );
    let reading = read(&row(true), &[copy(4, listing(vec![first, second]))]);
    assert_eq!(
        reading.channel_holds,
        ChannelHolds::Some,
        "two partial operations together are not an all"
    );
    assert_eq!(reading.objects.len(), 2, "both objects are held and named");
    // One operation reading exported is an all.
    let reading = read(&row(true), &[copy(5, listing(vec![good_operation()]))]);
    assert_eq!(reading.channel_holds, ChannelHolds::All);
    assert_eq!(reading.best_operation.as_deref(), Some("export:inc-1:1"));
    assert_eq!(reading.source, Some(ReconSource::Harvested));
    assert_eq!(reading.journal_as_of, Some(5));
    assert!(reading.objects.iter().all(|object| object.confirmed));
    assert_eq!(reading.rescue, Some(RescueState::Present));
    assert!(reading.missing.is_empty());
}

#[test]
fn an_accepted_empty_rescue_counts_as_held() {
    let only_proof = op(
        "export:inc-1:1",
        ReceiptStatus::Refused,
        Vec::new(),
        vec![refused("handoff", "output-missing")],
        Some(empty_proof()),
    );
    let reading = read(&row(true), &[copy(2, listing(vec![only_proof]))]);
    assert_eq!(reading.channel_holds, ChannelHolds::Some);
    assert_eq!(reading.rescue, Some(RescueState::Empty));
    assert_eq!(
        missing_names(&reading),
        vec![(Some("handoff".to_owned()), "output-missing".to_owned())]
    );
}

#[test]
fn an_empty_listing_is_nothing_with_the_declared_outputs_missing_as_never_framed() {
    let reading = read(&row(true), &[copy(2, listing(Vec::new()))]);
    assert_eq!(reading.channel_holds, ChannelHolds::Nothing);
    assert_eq!(reading.best_operation, None);
    assert_eq!(
        missing_names(&reading),
        vec![
            (Some("handoff".to_owned()), "never-framed".to_owned()),
            (Some("rescue".to_owned()), "never-framed".to_owned()),
        ]
    );
    assert_eq!(reading.rescue, Some(RescueState::Missing));
    assert_eq!(
        reading.source,
        Some(ReconSource::Harvested),
        "an empty listing is a reading, not a gap"
    );
}

#[test]
fn best_operation_ties_go_to_the_later_in_journal_order() {
    let earlier = op(
        "export:inc-1:1",
        ReceiptStatus::Partial,
        vec![entry("handoff", "aa", manifold("m/one"))],
        vec![refused("rescue", "rescue-missing")],
        None,
    );
    let later = op(
        "export:inc-1:2",
        ReceiptStatus::Partial,
        vec![entry("handoff", "aa", manifold("m/two"))],
        vec![refused("rescue", "rescue-missing")],
        None,
    );
    let reading = read(&row(true), &[copy(3, listing(vec![earlier, later]))]);
    assert_eq!(reading.channel_holds, ChannelHolds::Some);
    assert_eq!(reading.best_operation.as_deref(), Some("export:inc-1:2"));
}

#[test]
fn identical_bytes_under_two_names_both_appear_in_objects() {
    let twin = op(
        "export:inc-1:1",
        ReceiptStatus::Exported,
        vec![
            entry("handoff", "same", manifold("m/handoff")),
            entry("rescue", "same", manifold("m/rescue")),
        ],
        Vec::new(),
        None,
    );
    let reading = read(&row(true), &[copy(2, listing(vec![twin]))]);
    let ids: Vec<_> = reading
        .objects
        .iter()
        .map(|o| o.output_id.as_str())
        .collect();
    assert_eq!(ids, vec!["handoff", "rescue"]);
}

#[test]
fn reconciliation_never_counts_an_on_node_entry_as_held_and_lists_it_lost_with_node() {
    let mixed = op(
        "export:inc-1:1",
        ReceiptStatus::Partial,
        vec![
            entry("handoff", "aa", manifold("m/handoff")),
            entry("rescue", "bb", on_node("/work/outputs/rescue.bundle")),
        ],
        Vec::new(),
        None,
    );
    let reading = read(&row(true), &[copy(2, listing(vec![mixed]))]);
    assert_eq!(reading.channel_holds, ChannelHolds::Some);
    assert_eq!(reading.objects.len(), 1, "only the off-node object is held");
    assert_eq!(
        missing_names(&reading),
        vec![(Some("rescue".to_owned()), "lost-with-node".to_owned())]
    );
    assert_eq!(reading.rescue, Some(RescueState::Missing));
}

#[test]
fn reconciliation_falls_back_to_the_newest_readable_copy_and_records_the_newer_unreadable_one() {
    let good = copy(4, listing(vec![good_operation()]));
    let torn = ("journal/inc-1/9.json".to_owned(), "{not json".to_owned());
    let reading = read(&row(true), &[good.clone(), torn]);
    assert_eq!(reading.channel_holds, ChannelHolds::All);
    assert_eq!(reading.journal_as_of, Some(4));
    assert_eq!(reading.newer_unreadable, Some(9));
    // A copy whose revision disagrees with its key does not parse either.
    let (_, body) = copy(7, listing(vec![good_operation()]));
    let lying = ("journal/inc-1/8.json".to_owned(), body);
    let reading = read(&row(true), &[good, lying]);
    assert_eq!(reading.newer_unreadable, Some(8));
    assert_eq!(reading.journal_as_of, Some(4));
}

#[test]
fn newer_unreadable_is_null_when_no_copy_is_newer_than_the_one_read() {
    let reading = read(&row(true), &[copy(4, listing(vec![good_operation()]))]);
    assert_eq!(reading.newer_unreadable, None);
}

#[test]
fn copies_are_ordered_by_node_revision_never_by_a_clock() {
    let older_but_later_clock = {
        let (key, body) = copy(3, listing(Vec::new()));
        let mut object: JournalObject = serde_json::from_str(&body).unwrap();
        object.taken_at = START + 100 * HOUR; // a node clock that stepped forward
        (key, serde_json::to_string(&object).unwrap())
    };
    let newer = copy(6, listing(vec![good_operation()]));
    let reading = read(&row(true), &[older_but_later_clock, newer]);
    assert_eq!(
        reading.journal_as_of,
        Some(6),
        "the higher revision wins whatever the clock says"
    );
    assert_eq!(reading.channel_holds, ChannelHolds::All);
}

#[test]
fn an_unreadable_listing_with_a_node_error_reads_as_node_error() {
    let error = JournalResult::Error {
        error: "unknown-assignment".to_owned(),
        detail: "the assignment is not in the store".to_owned(),
    };
    let reading = read(&row(true), &[copy(5, error)]);
    assert_eq!(reading.channel_holds, ChannelHolds::Unread);
    assert_eq!(reading.source, Some(ReconSource::NodeError));
    assert_eq!(reading.newer_unreadable, Some(5));
    assert!(reading.ask, "a copy of any kind proves teardown began");
    // It differs from an empty listing (nothing) and from a copy that does not parse.
    let torn = ("journal/inc-1/5.json".to_owned(), "garbage".to_owned());
    assert_eq!(
        read(&row(true), &[torn]).source,
        Some(ReconSource::UnreadableCopy)
    );
}

#[test]
fn unread_lists_every_output_once_the_bundle_included_a_remaining_entry_wins_and_a_settled_rescue_is_omitted(
) {
    // (e) nothing known: every declared output, the bundle included, is unjudged.
    let reading = read(&row(true), &[]);
    assert_eq!(
        missing_names(&reading),
        vec![
            (
                Some("handoff".to_owned()),
                "journal-not-harvested".to_owned()
            ),
            (
                Some("rescue".to_owned()),
                "journal-not-harvested".to_owned()
            ),
        ]
    );
    // (a) a `remaining` entry the node wrote wins, whatever its code, and is listed nowhere else.
    let mut with_remaining = row(true);
    with_remaining.export.remaining.push(Remaining {
        output_id: Some("handoff".to_owned()),
        name: "output-missing".to_owned(),
        detail: "the node said so".to_owned(),
    });
    let reading = read(&with_remaining, &[]);
    assert_eq!(
        missing_names(&reading),
        vec![
            (Some("handoff".to_owned()), "output-missing".to_owned()),
            (
                Some("rescue".to_owned()),
                "journal-not-harvested".to_owned()
            ),
        ]
    );
    // (b)+(c) a node-reported receipt is an object, not missing; a settled rescue is omitted.
    let mut settled = row(true);
    settled.export.receipts.push(ReceiptRef {
        output_id: "handoff".to_owned(),
        sha256: "aa".to_owned(),
        destination: manifold("m/handoff"),
        expires_at: START + HOUR,
        operation_id: "export:inc-1:1".to_owned(),
    });
    settled.export.rescue = Some(RescueState::Empty);
    let reading = read(&settled, &[]);
    assert!(reading.missing.is_empty());
    assert_eq!(reading.objects.len(), 1);
    assert!(
        !reading.objects[0].confirmed,
        "what the node last reported is not confirmed"
    );
    // (d) the bundle the row said is missing keeps that code.
    let mut lost = row(true);
    lost.export.rescue = Some(RescueState::Missing);
    let reading = read(&lost, &[]);
    assert_eq!(
        missing_names(&reading)[1],
        (Some("rescue".to_owned()), "rescue-missing".to_owned())
    );
}

#[test]
fn the_ask_precedence_for_an_unread_reading() {
    let now = START + 5 * HOUR;
    // (1) any copy proves teardown began.
    let copy_only = [("journal/inc-1/2.json".to_owned(), "x".to_owned())];
    assert!(read(&row(true), &copy_only).ask);
    // (2) swept or refused raises none.
    let mut swept = row(true);
    swept.swept = true;
    swept.teardown_phase = TeardownPhase::Exporting;
    assert!(!read(&swept, &[]).ask, "a swept incarnation never exports");
    let mut refused_row = row(true);
    refused_row.refused = true;
    refused_row.teardown_phase = TeardownPhase::Exporting;
    // The coordinator's own `Refused` (a begin nobody acknowledged, a teardown-due refusal) is not
    // the node's word: a lane that really tore down still asks.
    let mut coordinator_refused = row(true);
    coordinator_refused.establish = Establish::Refused;
    coordinator_refused.teardown_phase = TeardownPhase::Exporting;
    assert!(read(&coordinator_refused, &[]).ask);
    assert!(!read(&refused_row, &[]).ask);
    // (3) a teardown phase the coordinator saw, or its clock past E.
    let mut seen = row(true);
    seen.teardown_phase = TeardownPhase::Exporting;
    assert!(read(&seen, &[]).ask);
    let mut past = row(true);
    past.lease = Some(super::super::lease::Lease {
        effective: now - 1,
        ..lease_for(&past)
    });
    assert!(read(&past, &[]).ask);
    // (4) otherwise none: no phase, and the effective time not reached.
    let mut early = row(true);
    early.lease = Some(super::super::lease::Lease {
        effective: now + 10 * HOUR,
        ..lease_for(&early)
    });
    assert!(!read(&early, &[]).ask);
    assert!(
        !read(&row(true), &[]).ask,
        "no lease and no phase: nothing is known to be due"
    );
}

fn lease_for(_: &Row) -> super::super::lease::Lease {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lease()
}

#[test]
fn the_reading_is_final_only_after_the_grace_and_is_then_kept() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.advance(policy.lane_lease + HOUR);
    lab.p.backend.platform_expires();
    let first = lab.p.census_pass(INC).expect("row");
    let reading = first
        .export_reconciliation
        .clone()
        .expect("a reading at gone");
    assert!(!reading.finished, "the first reading is inside the grace");
    assert_eq!(reading.channel_holds, ChannelHolds::All);
    // Inside the grace a later pass reads nothing new.
    let again = lab.p.census_pass(INC).expect("row");
    assert_eq!(again.export_reconciliation, Some(reading.clone()));
    // After the grace one more read settles it, and a final reading is never replaced.
    lab.p.backend.coord.advance(policy.harvest_grace + 1);
    let last = lab.p.census_pass(INC).expect("row");
    let settled = last.export_reconciliation.clone().unwrap();
    assert!(settled.finished);
    lab.p.backend.coord.advance(HOUR);
    let once_more = lab.p.census_pass(INC).expect("row");
    assert_eq!(once_more.export_reconciliation, Some(settled));
}

#[test]
fn a_destination_that_cannot_be_read_never_closes_the_reading() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.advance(policy.lane_lease + HOUR);
    lab.p.backend.platform_expires();
    lab.p.backend.journal.set_unreachable(true);
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(row.export_reconciliation, None, "retried on the next pass");
    lab.p.backend.journal.set_unreachable(false);
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(
        row.export_reconciliation.unwrap().channel_holds,
        ChannelHolds::All
    );
}

#[test]
fn early_disappearance_reconciles_the_channel() {
    // The platform takes the node back before any window ran: no copy, nothing due, no ask, and
    // every declared output is listed as unjudged.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("row");
    let reading = row.export_reconciliation.expect("a reading at gone");
    assert_eq!(reading.channel_holds, ChannelHolds::Unread);
    assert_eq!(reading.source, Some(ReconSource::NoHarvest));
    assert!(!reading.ask, "teardown was neither seen nor due");
    assert_eq!(
        missing_names(&reading),
        vec![
            (
                Some("handoff".to_owned()),
                "journal-not-harvested".to_owned()
            ),
            (
                Some("rescue".to_owned()),
                "journal-not-harvested".to_owned()
            ),
        ]
    );
    // The platform takes it back right after the export window and its harvest: the copy says
    // what the channel holds, which the node can no longer say.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let effective = lab.lease().effective;
    let now = lab.p.backend.node_clock.now();
    lab.advance(effective - now - 1);
    lab.advance(policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("row");
    let reading = row.export_reconciliation.expect("a reading at gone");
    assert_eq!(reading.channel_holds, ChannelHolds::All);
    assert_eq!(reading.source, Some(ReconSource::Harvested));
    assert_eq!(
        reading.rescue,
        Some(RescueState::Empty),
        "a clean lane's proof of an empty rescue"
    );
}

// ---- what the census keeps, and how the readings settle (review blocker 4) ----

#[test]
fn the_census_row_keeps_what_the_node_wrote_and_what_the_coordinator_expects_as_fields() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    let row = lab.p.census_pass(INC).expect("row");
    assert!(
        row.begun_at.is_some(),
        "the reaper's acknowledgement of begin, and when, is a field of the row"
    );
    assert!(
        !row.contract_hash_chain.is_empty(),
        "the contract's hash chain is kept"
    );
    assert_eq!(
        row.contract_chain_anchor,
        *row.contract_hash_chain.last().unwrap(),
        "and the coordinator holds its head as the anchor"
    );
    assert_eq!(row.contract_boundary, Some(Boundary::OtherUid));
    assert_eq!(row.plans.egress, Some(EgressPlan::AdoptedCheckout));
    assert!(!row.plans.build_pin.is_empty() && !row.plans.base_commit.is_empty());
    assert!(!row.plans.dirty);
    let reaper = row
        .contract_reaper
        .clone()
        .expect("the reaper's own state is kept");
    assert!(reaper.armed && reaper.last_fire > 0 && reaper.next_fire >= reaper.last_fire);
    assert_eq!(
        row.deliveries
            .iter()
            .map(|p| p.key.as_str())
            .collect::<Vec<_>>(),
        vec!["placement:inc-1:brief"],
        "the delivery plan the coordinator wrote before it sent anything"
    );
    assert!(!row.swept && !row.refused);
    assert_eq!(row.assignment_id, "assignment-1");
    assert_eq!(row.owner_record, "lane-owner");
    assert_eq!(row.declared_outputs, request().outputs);
    assert!(row.contract_anchor.is_some());
    assert!(!row.tamper);
    assert!(row.bound.is_some());
    assert!(
        row.extensions.is_empty(),
        "extensions is for unknown keys alone: {:?}",
        row.extensions
    );
    // A swept incarnation is terminal in the row too.
    let mut swept = Lab::new();
    swept.crash_before_bind();
    let sweep_after = swept.policy().sweep_after;
    swept.advance(sweep_after + 3 * swept.policy().poll_interval);
    let row = swept.p.census_pass(INC).expect("row");
    assert!(row.swept);
    assert_eq!(row.last_outcome.as_deref(), Some("swept"));
}

#[test]
fn the_first_node_merge_keeps_the_measured_clock_offset() {
    let mut lab = Lab::new();
    lab.p.backend.node_clock.advance(100); // the node's clock runs ahead of the coordinator's
    let _ = lab.est();
    assert_eq!(
        lab.row().machine.clock_offset,
        100,
        "measured when the node was ready"
    );
    lab.advance(lab.policy().poll_interval);
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(
        row.machine.clock_offset, 100,
        "a node report never erases it"
    );
}

#[test]
fn an_unread_output_is_listed_once() {
    let mut both = row(true);
    both.export.receipts.push(ReceiptRef {
        output_id: "handoff".to_owned(),
        sha256: "aa".to_owned(),
        destination: manifold("m/handoff"),
        expires_at: START + HOUR,
        operation_id: "export:inc-1:1".to_owned(),
    });
    both.export.remaining.push(Remaining {
        output_id: Some("handoff".to_owned()),
        name: "output-not-held".to_owned(),
        detail: "the destination no longer holds it".to_owned(),
    });
    let reading = read(&both, &[]);
    assert!(
        reading
            .objects
            .iter()
            .all(|object| object.output_id != "handoff"),
        "the latest answer says it is not held: it is missing, not also an object"
    );
    assert!(missing_names(&reading)
        .contains(&(Some("handoff".to_owned()), "output-not-held".to_owned())));
}

#[test]
fn an_unread_ask_keys_on_the_nodes_own_flags_through_the_census() {
    // A node that swept itself says so in its report; the census keeps it, and a later `gone`
    // raises no ask for an incarnation that never exported.
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let sweep_after = lab.policy().sweep_after;
    lab.advance(sweep_after + 3 * lab.policy().poll_interval);
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("row");
    let reading = row.export_reconciliation.expect("a reading");
    assert_eq!(reading.channel_holds, ChannelHolds::Unread);
    assert!(
        !reading.ask,
        "a swept incarnation never exports: nothing to ask about"
    );
}

fn plant(lab: &Lab, revision: u64, result: JournalResult) {
    let (key, body) = copy(revision, result);
    let mut sink = lab.p.backend.journal.clone();
    let auth = HarvestAuth {
        expires: i64::MAX,
        destination: "bucket-0".to_owned(),
        prefix: "journal/".to_owned(),
    };
    let key = key.replace(PREFIX, &lab.node().sections.export.journal.prefix);
    sink.put_if_absent(&auth, &key, &body).expect("planted");
}

#[test]
fn the_second_read_settles_on_the_newer_copy_and_carries_only_its_own_ask() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // The node's teardown is seen (so an unread reading asks), but nothing was harvested.
    lab.p.backend.journal.set_unreachable(true);
    let effective = lab.lease().effective;
    let now = lab.p.backend.node_clock.now();
    lab.advance(effective - now - 1);
    lab.advance(policy.poll_interval);
    let _ = lab.p.census_pass(INC).expect("row");
    lab.p.backend.journal.set_unreachable(false);
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("row");
    let first = row
        .export_reconciliation
        .clone()
        .expect("a reading at gone");
    assert_eq!(
        first.channel_holds,
        ChannelHolds::Unread,
        "nothing was harvested: {first:?}"
    );
    assert!(
        first.ask,
        "but teardown was seen, so the unread reading asks"
    );
    // A newer copy arrives during the grace window: the settled reading rests on it.
    let newer = first.journal_as_of.unwrap_or(0) + 50;
    plant(&lab, newer, listing(Vec::new()));
    lab.p.backend.coord.advance(policy.harvest_grace + 1);
    let settled = lab
        .p
        .census_pass(INC)
        .expect("row")
        .export_reconciliation
        .expect("a reading");
    assert!(settled.finished);
    assert_eq!(
        settled.journal_as_of,
        Some(newer),
        "the later read settles on the newer copy"
    );
    assert_eq!(settled.channel_holds, ChannelHolds::Nothing);
    assert!(
        !settled.ask,
        "its ask is its own, not carried from the reading it replaced"
    );
}

#[test]
fn a_later_read_that_finds_nothing_newer_keeps_the_earlier_content_and_is_final() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.advance(policy.lane_lease + HOUR);
    lab.p.backend.platform_expires();
    let first = lab
        .p
        .census_pass(INC)
        .expect("row")
        .export_reconciliation
        .expect("a reading");
    assert_eq!(first.channel_holds, ChannelHolds::All);
    // The destination stops answering for good: the second read cannot improve on the first.
    lab.p.backend.journal.set_unreachable(true);
    lab.p.backend.coord.advance(policy.harvest_grace + 1);
    let settled = lab
        .p
        .census_pass(INC)
        .expect("row")
        .export_reconciliation
        .expect("a reading");
    assert!(settled.finished, "the grace is over: it ends here");
    assert_eq!(settled.channel_holds, ChannelHolds::All);
    assert_eq!(settled.journal_as_of, first.journal_as_of);
    assert_eq!(settled.objects, first.objects);
}

#[test]
fn an_unreachable_destination_reaches_a_final_reading_after_the_grace() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.platform_expires();
    lab.p.backend.journal.set_unreachable(true);
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(
        row.export_reconciliation, None,
        "inside the grace it is retried"
    );
    lab.p.backend.coord.advance(policy.harvest_grace + 1);
    let row = lab.p.census_pass(INC).expect("row");
    let reading = row.export_reconciliation.expect("a reading");
    assert!(reading.finished, "it does not retry forever");
    assert_eq!(reading.channel_holds, ChannelHolds::Unread);
    assert_eq!(reading.source, Some(ReconSource::DestinationUnreadable));
}

#[test]
fn the_read_uses_the_recorded_destination_and_prefix_not_the_current_configuration() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.advance(policy.lane_lease + HOUR);
    let pinned = lab.row().export.journal.clone();
    assert_eq!(pinned.destination, "bucket-0");
    // The configuration now names another bucket, and the policy another prefix.
    lab.p.backend.config = ChannelConfig {
        cold_home: ColdHome::Manifold {
            bucket: "bucket-9".to_owned(),
            prefix: "cold".to_owned(),
        },
        manifold_client: true,
    };
    lab.p.policy.journal_prefix = "moved/".to_owned();
    lab.p.backend.platform_expires();
    let reading = lab
        .p
        .census_pass(INC)
        .expect("row")
        .export_reconciliation
        .expect("a reading");
    assert_eq!(reading.channel_holds, ChannelHolds::All);
    assert_eq!(reading.source, Some(ReconSource::Harvested));
    // The backend answers for the destination it is asked about, and only that one.
    assert!(lab
        .p
        .backend
        .journal_copies("bucket-0", &pinned.prefix)
        .is_ok_and(|copies| !copies.is_empty()));
    assert!(lab
        .p
        .backend
        .journal_copies("bucket-9", &pinned.prefix)
        .is_err());
}

// ---------- one object per output, a settled ask that does not vanish, a state that is kept ----------

#[test]
fn two_windows_name_one_object_once_and_an_output_held_as_two_objects_twice() {
    let first = op(
        "export:inc-1:1",
        ReceiptStatus::Partial,
        vec![
            entry("handoff", "aa", manifold("m/handoff-1")),
            entry("rescue", "dd", manifold("m/rescue")),
        ],
        vec![refused("evidence", "quota-exceeded")],
        None,
    );
    let second = op(
        "export:inc-1:2",
        ReceiptStatus::Partial,
        vec![
            // The same output, a different object (a changed file, another destination).
            entry("handoff", "bb", manifold("m/handoff-2")),
            entry("evidence", "cc", manifold("m/evidence")),
            // The very same object again: named by the later window, listed once.
            entry("rescue", "dd", manifold("m/rescue")),
        ],
        vec![refused("rescue", "rescue-missing")],
        None,
    );
    let (_, body) = copy(5, listing(vec![first, second]));
    let reading = read(&row(true), &[(format!("{PREFIX}5.json"), body)]);
    let ids: Vec<(&str, &str, &str)> = reading
        .objects
        .iter()
        .map(|o| {
            (
                o.output_id.as_str(),
                o.sha256.as_str(),
                o.operation_id.as_str(),
            )
        })
        .collect();
    assert_eq!(
        ids,
        vec![
            ("handoff", "aa", "export:inc-1:1"),
            ("rescue", "dd", "export:inc-1:2"),
            ("handoff", "bb", "export:inc-1:2"),
            ("evidence", "cc", "export:inc-1:2"),
        ],
        "every object once (keyed by output, hash and destination), the later window naming a repeat"
    );
}

#[test]
fn an_ask_raised_for_an_unreadable_copy_survives_a_later_reading_that_reads_nothing() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.platform_expires();
    // A copy that does not parse proves teardown began: the first reading asks.
    let mut sink = lab.p.backend.journal.clone();
    let auth = HarvestAuth {
        expires: lab.p.backend.node_clock.now() + 100 * HOUR,
        destination: "bucket-0".to_owned(),
        prefix: lab.node().sections.export.journal.prefix,
    };
    sink.put_if_absent(&auth, &format!("{}9.json", auth.prefix), "not json")
        .unwrap();
    let row = lab.p.census_pass(INC).expect("row");
    let first = row.export_reconciliation.expect("a reading");
    assert!(first.ask, "an unreadable copy proves teardown began");
    assert_eq!(first.newer_unreadable, Some(9));
    // The destination stops answering, and the grace passes: the final reading says it could not
    // look, and the ask is not lost by it.
    lab.p.backend.journal.set_unreachable(true);
    lab.p.backend.coord.advance(policy.harvest_grace + 1);
    let row = lab.p.census_pass(INC).expect("row");
    let last = row.export_reconciliation.expect("a reading");
    assert!(last.finished);
    assert_eq!(last.source, Some(ReconSource::DestinationUnreadable));
    assert!(last.ask, "the ask stands");
    assert_eq!(
        last.newer_unreadable,
        Some(9),
        "the copy that did not parse stays named"
    );
}

#[test]
fn an_unreadable_destination_asks_unless_the_node_says_nothing_was_exported() {
    let policy = PlacementPolicy::proposal();
    for (name, swept, asks) in [("a live lane", false, true), ("a swept one", true, false)] {
        let mut lab = Lab::new();
        lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
        let _ = lab.est();
        lab.p.backend.platform_expires();
        lab.p.backend.journal.set_unreachable(true);
        // The first pass sees `gone` and cannot read: it retries, and the grace clock starts.
        let first = lab.p.census_pass(INC).expect("row");
        assert!(
            first.export_reconciliation.is_none(),
            "{name}: not final before the grace"
        );
        let mut row = lab.row();
        row.swept = swept;
        lab.p.rows.write(&row).unwrap();
        lab.p.backend.coord.advance(policy.harvest_grace + 1);
        let row = lab.p.census_pass(INC).expect("row");
        let reading = row.export_reconciliation.expect("a reading");
        assert_eq!(
            reading.source,
            Some(ReconSource::DestinationUnreadable),
            "{name}"
        );
        assert_eq!(reading.ask, asks, "{name}");
    }
}

#[test]
fn the_clock_offset_is_measured_again_at_every_accepted_reading() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    let before = lab.p.census_pass(INC).unwrap().machine.clock_offset;
    // The node's clock steps; the next reading that is accepted sees it.
    lab.p.backend.node_clock.advance(500);
    lab.p.backend.tick_now();
    let after = lab.p.census_pass(INC).unwrap().machine.clock_offset;
    assert_eq!(after, before + 500);
}

#[test]
fn the_first_begin_acknowledgement_stands_and_the_chain_and_reaper_state_follow_the_node() {
    let mut row = row(true);
    let first = super::super::census::NodeFlags {
        begun_at: Some(100),
        chain_links: vec!["head-1".to_owned()],
        ..Default::default()
    };
    row.merge_flags(first);
    // A later reading carries another time (the lane rewrote the file, or the node was
    // restarted): when teardown began is when it was first seen to begin, not when it was last read.
    let later = super::super::census::NodeFlags {
        begun_at: Some(900),
        chain_links: vec!["head-1".to_owned(), "head-2".to_owned()],
        ..Default::default()
    };
    row.merge_flags(later);
    assert_eq!(row.begun_at, Some(100));
    assert_eq!(row.contract_hash_chain, ["head-1", "head-2"]);
    // A node that does not say it began never erases a begin it did say.
    row.merge_flags(super::super::census::NodeFlags::default());
    assert_eq!(row.begun_at, Some(100));
}

#[test]
fn tamper_is_read_from_the_files_as_they_are_now_not_from_the_last_tick() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    // The lane changes the declaration and no reaper tick has run since.
    let store = lab.p.backend.store();
    let text = store.read(super::super::nodefiles::DECLARATION).unwrap();
    lab.p
        .backend
        .lane_writes_contract_file(
            super::super::nodefiles::DECLARATION,
            &text.replace("lane-owner", "somebody-else"),
        )
        .unwrap();
    assert!(
        lab.p.census_pass(INC).unwrap().tamper,
        "the observation hashed the files it just read"
    );
}

#[test]
fn the_row_store_forces_every_row_and_names_a_row_that_no_longer_parses() {
    use super::super::store::Fsync;
    use std::sync::{Arc, Mutex};
    #[derive(Default)]
    struct Seen(Mutex<(u32, u32)>);
    impl Fsync for Seen {
        fn file(&self, _file: &std::fs::File, _path: &std::path::Path) -> std::io::Result<()> {
            self.0.lock().unwrap().0 += 1;
            Ok(())
        }
        fn dir(&self, _dir: &std::path::Path) -> std::io::Result<()> {
            self.0.lock().unwrap().1 += 1;
            Ok(())
        }
    }
    let dir = std::env::temp_dir().join(format!("plc-rows-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let seen = Arc::new(Seen::default());
    let rows = super::super::adapter::RowStore::new(&dir).with_fsync(seen.clone());
    let lab = Lab::new();
    let mut row = row(true);
    row.incarnation = "inc-a".to_owned();
    rows.write(&row).unwrap();
    let (files, dirs) = *seen.0.lock().unwrap();
    assert_eq!(files, 1, "the row's file is forced");
    assert!(dirs >= 1, "and the directory that holds its name");
    assert_eq!(rows.sync_log().first_break(), None);
    // A row file that no longer parses is named by the census and never silently dropped, and a
    // refused row is no exception.
    std::fs::write(dir.join("rows/inc-b.json"), "{ not a row").unwrap();
    let mut refused = row.clone();
    refused.incarnation = "inc-c".to_owned();
    refused.establish = Establish::Refused;
    rows.write(&refused).unwrap();
    let census = rows.census();
    assert_eq!(
        census
            .rows
            .iter()
            .map(|r| r.incarnation.as_str())
            .collect::<Vec<_>>(),
        vec!["inc-a", "inc-c"]
    );
    assert_eq!(census.unreadable.len(), 1);
    assert_eq!(census.unreadable[0].0, "inc-b");
    drop(lab);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_newer_unreadable_copy_survives_a_settlement_that_ties_on_the_readable_copy() {
    use super::super::adapter::settle;
    let good = copy(5, listing(vec![good_operation()]));
    let torn = ("journal/inc-1/9.json".to_owned(), "{not json".to_owned());
    let with_torn = read(&row(true), &[good.clone(), torn]);
    let without = read(&row(true), &[good]);
    assert_eq!(with_torn.newer_unreadable, Some(9));
    assert_eq!(without.newer_unreadable, None);
    assert_eq!(
        with_torn.journal_as_of, without.journal_as_of,
        "the ranks tie"
    );
    // The first read named it; the grace read no longer lists it: it stays named.
    let settled = settle(Some(with_torn.clone()), without.clone());
    assert_eq!(settled.newer_unreadable, Some(9));
    assert_eq!(settled.journal_as_of, Some(5));
    // The first read did not see it and the later one does: it is named too.
    assert_eq!(
        settle(Some(without), with_torn.clone()).newer_unreadable,
        Some(9)
    );
    // Once the settled reading rests on a copy newer than it, it is no longer "newer".
    let later = read(&row(true), &[copy(12, listing(vec![good_operation()]))]);
    assert_eq!(
        settle(Some(with_torn), later.clone()).newer_unreadable,
        None
    );
    // The earlier reading ranks higher: the settled reading rests on it, and an unreadable copy
    // the later one named that is newer than that is still named.
    let torn_twenty = ("journal/inc-1/20.json".to_owned(), "{not json".to_owned());
    let lower_with_torn = read(
        &row(true),
        &[copy(5, listing(vec![good_operation()])), torn_twenty],
    );
    let settled = settle(Some(later), lower_with_torn);
    assert_eq!(settled.journal_as_of, Some(12));
    assert_eq!(settled.newer_unreadable, Some(20));
}

#[test]
fn objects_are_told_apart_by_each_component_of_the_triple_alone() {
    let ids = |entries: Vec<ExportedEntry>| -> usize {
        let operation = op(
            "export:inc-1:1",
            ReceiptStatus::Partial,
            entries,
            Vec::new(),
            None,
        );
        let (_, body) = copy(5, listing(vec![operation]));
        read(&row(true), &[(format!("{PREFIX}5.json"), body)])
            .objects
            .len()
    };
    // Only the destination differs: the same bytes held in two places are two objects.
    assert_eq!(
        ids(vec![
            entry("handoff", "aa", manifold("m/one")),
            entry("handoff", "aa", manifold("m/two")),
        ]),
        2
    );
    // Only the hash differs.
    assert_eq!(
        ids(vec![
            entry("handoff", "aa", manifold("m/one")),
            entry("handoff", "bb", manifold("m/one")),
        ]),
        2
    );
    // Only the output differs (identical bytes under two names both appear).
    assert_eq!(
        ids(vec![
            entry("handoff", "aa", manifold("m/one")),
            entry("evidence", "aa", manifold("m/one")),
        ]),
        2
    );
    // The same triple twice is one.
    assert_eq!(
        ids(vec![
            entry("handoff", "aa", manifold("m/one")),
            entry("handoff", "aa", manifold("m/one")),
        ]),
        1
    );
}
