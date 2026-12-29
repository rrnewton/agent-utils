//! The coordinator's reconciliation after `gone` (design section 8): what the channel still holds
//! once the node is lost, read from the newest harvested copy of the node's journal. Teardown,
//! `swept` and the node's `refused` flag are node-written and a disconnected coordinator is the
//! case the harvest exists for, so this reads only what the coordinator can actually know.

use super::census::{ChannelHolds, ReconObject, ReconSource, Reconciliation, RescueState, Row};
use super::channel::{DeclaredOutput, ExportStatusReport, OutputKind, ReceiptStatus};
use super::export::{JournalObject, JournalResult, Remaining};
use super::policy::PlacementPolicy;
use super::types::Secs;

/// A copy of the journal, by the `node_revision` its key carries.
struct Copy {
    revision: u64,
    object: Option<JournalObject>,
}

fn parse_copies(prefix: &str, copies: &[(String, String)]) -> Vec<Copy> {
    let mut parsed: Vec<Copy> = copies
        .iter()
        .filter_map(|(key, body)| {
            let revision = key
                .strip_prefix(prefix)?
                .strip_suffix(".json")?
                .parse::<u64>()
                .ok()?;
            Some(Copy {
                revision,
                object: serde_json::from_str::<JournalObject>(body)
                    .ok()
                    .filter(|object| object.node_revision == revision),
            })
        })
        .collect();
    // In order of the revision a copy covers, never of a clock: a node clock that stepped back
    // must not make an older copy win.
    parsed.sort_by_key(|copy| copy.revision);
    parsed
}

fn off_node_objects(report: &ExportStatusReport) -> usize {
    report
        .exported
        .iter()
        .filter(|entry| entry.destination.off_node())
        .count()
}

/// Read once. `copies` is every object under the journal prefix, by key. `declared` is what the
/// lane declared (the coordinator wrote it). `now` is the coordinator's clock.
pub(crate) fn reconcile(
    row: &Row,
    copies: &[(String, String)],
    declared: &[DeclaredOutput],
    now: Secs,
    policy: &PlacementPolicy,
    finished: bool,
) -> Reconciliation {
    if !row.arming_started {
        // A reaper was provably never armed: nothing to reconcile.
        return Reconciliation {
            channel_holds: ChannelHolds::NotApplicable,
            source: None,
            journal_as_of: None,
            read_at: now,
            finished: true,
            best_operation: None,
            objects: Vec::new(),
            missing: Vec::new(),
            newer_unreadable: None,
            rescue: None,
            ask: false,
        };
    }
    let parsed = parse_copies(&row.export.journal.prefix, copies);
    let readable = parsed.iter().rev().find(|copy| {
        matches!(
            copy.object.as_ref().map(|object| &object.result),
            Some(JournalResult::Listing(_))
        )
    });
    if let Some(copy) = readable {
        let Some(JournalResult::Listing(listing)) = copy.object.as_ref().map(|o| &o.result) else {
            unreachable!("the copy was chosen for its listing");
        };
        let newer_unreadable = parsed
            .iter()
            .filter(|other| other.revision > copy.revision)
            .map(|other| other.revision)
            .max();
        let mut reading = judge_listing(listing.operations.as_slice(), declared);
        reading.source = Some(ReconSource::Harvested);
        reading.journal_as_of = Some(copy.revision);
        reading.read_at = now;
        reading.finished = finished;
        reading.newer_unreadable = newer_unreadable;
        return reading;
    }
    // No listing parses: the reading is unread, and the node's own last report stands, labelled.
    let (source, newest_unreadable) = match parsed.last() {
        None => (ReconSource::NoHarvest, None),
        Some(newest) => {
            let node_error = matches!(
                newest.object.as_ref().map(|object| &object.result),
                Some(JournalResult::Error { .. })
            );
            (
                if node_error {
                    ReconSource::NodeError
                } else {
                    ReconSource::UnreadableCopy
                },
                Some(newest.revision),
            )
        }
    };
    let (objects, missing) = node_reported(row, declared);
    Reconciliation {
        channel_holds: ChannelHolds::Unread,
        source: Some(source),
        journal_as_of: None,
        read_at: now,
        finished,
        best_operation: None,
        objects,
        missing,
        newer_unreadable: newest_unreadable,
        rescue: row.export.rescue,
        ask: ask_for_unread(row, !parsed.is_empty(), now, policy),
    }
}

/// The ask for an unread reading follows one precedence: (1) any copy at all, readable or not,
/// proves teardown began; (2) a row last observed swept or refused raises none (a swept
/// incarnation never exports); (3) otherwise iff the coordinator observed a teardown phase other
/// than `none` or its own clock is past `E` through the measured offset; (4) otherwise none.
fn ask_for_unread(row: &Row, any_copy: bool, now: Secs, _policy: &PlacementPolicy) -> bool {
    if any_copy {
        return true;
    }
    // Only what the node itself wrote counts: the coordinator's own `Establish::Refused` also
    // covers a begin nobody acknowledged and a teardown-due refusal, where the lane really tore
    // down.
    if row.swept || row.refused {
        return false;
    }
    let past_effective = row
        .lease
        .as_ref()
        .is_some_and(|lease| now >= lease.effective - row.machine.clock_offset);
    row.teardown_phase != super::census::TeardownPhase::None || past_effective
}

/// What the node last reported, labelled as such: its receipts as unconfirmed objects, and
/// `missing` built by one rule, once per declared output with the rescue bundle included, taking
/// the first case that applies.
fn node_reported(row: &Row, declared: &[DeclaredOutput]) -> (Vec<ReconObject>, Vec<Remaining>) {
    let mut missing: Vec<Remaining> = Vec::new();
    for output in declared {
        let id = Some(output.output_id.clone());
        let bundle = output.kind == OutputKind::RescueBundle;
        // (a) an entry in the node row's `remaining`, whatever its code, listed nowhere else.
        if let Some(entry) = row
            .export
            .remaining
            .iter()
            .find(|entry| entry.output_id == id)
        {
            missing.push(entry.clone());
            continue;
        }
        // (b) a node-reported receipt: an object, not missing.
        if row
            .export
            .receipts
            .iter()
            .any(|receipt| receipt.output_id == output.output_id)
        {
            continue;
        }
        // (c) the bundle, when the row said the rescue is settled.
        if bundle
            && matches!(
                row.export.rescue,
                Some(RescueState::Present | RescueState::Empty)
            )
        {
            continue;
        }
        // (d) the bundle the row said is missing.
        if bundle && row.export.rescue == Some(RescueState::Missing) {
            missing.push(Remaining {
                output_id: id,
                name: "rescue-missing".to_owned(),
                detail: "the node last reported no rescue".to_owned(),
            });
            continue;
        }
        // (e) everything else, a never-judged bundle included.
        missing.push(Remaining {
            output_id: id,
            name: "journal-not-harvested".to_owned(),
            detail: "no copy of the journal arrived and the node reported nothing for it"
                .to_owned(),
        });
    }
    // Every output is listed once: an output the latest answer lists as not held is missing, and
    // an earlier receipt for it is not offered as an object beside that.
    let objects = row
        .export
        .receipts
        .iter()
        .filter(|receipt| {
            !missing
                .iter()
                .any(|entry| entry.output_id.as_deref() == Some(receipt.output_id.as_str()))
        })
        .map(|receipt| ReconObject {
            output_id: receipt.output_id.clone(),
            sha256: receipt.sha256.clone(),
            destination: receipt.destination.clone(),
            expires_at: receipt.expires_at,
            operation_id: receipt.operation_id.clone(),
            confirmed: false,
        })
        .collect();
    (objects, missing)
}

fn judge_listing(operations: &[ExportStatusReport], declared: &[DeclaredOutput]) -> Reconciliation {
    let accepted_empty = |op: &ExportStatusReport| op.empty_rescue.is_some();
    // `all`: some operation reads exported and every one of its exported entries is off-node.
    let all = operations.iter().rposition(|op| {
        op.status == ReceiptStatus::Exported
            && op.exported.iter().all(|entry| entry.destination.off_node())
    });
    let held = |op: &ExportStatusReport| off_node_objects(op) + usize::from(accepted_empty(op));
    let some = operations.iter().any(|op| held(op) > 0);
    let channel_holds = match (all, some) {
        (Some(_), _) => ChannelHolds::All,
        (None, true) => ChannelHolds::Some,
        (None, false) => ChannelHolds::Nothing,
    };
    let best = all.or_else(|| {
        let mut best: Option<(usize, usize)> = None;
        for (index, op) in operations.iter().enumerate() {
            let score = held(op);
            if best.is_none_or(|(_, top)| score >= top) {
                best = Some((index, score)); // ties go to the later in journal order
            }
        }
        best.map(|(index, _)| index)
    });
    // Every off-node entry, keyed by (output id, hash, destination): operations run in journal
    // order, so the latest operation that holds the same object is the one that names it, two
    // partial windows never list one object twice, and an output held as two different objects
    // (a changed bundle, another destination) is listed as both.
    let mut objects: Vec<ReconObject> = Vec::new();
    for op in operations {
        for entry in &op.exported {
            if !entry.destination.off_node() {
                continue;
            }
            let object = ReconObject {
                output_id: entry.output_id.clone(),
                sha256: entry.sha256.clone(),
                destination: entry.destination.clone(),
                expires_at: entry.expires_at,
                operation_id: op.operation_id.clone(),
                confirmed: true,
            };
            match objects.iter_mut().find(|o| {
                o.output_id == entry.output_id
                    && o.sha256 == entry.sha256
                    && o.destination == entry.destination
            }) {
                Some(held) => *held = object,
                None => objects.push(object),
            }
        }
    }
    let mut missing: Vec<Remaining> = Vec::new();
    let mut rescue = Some(RescueState::Missing);
    let mut best_operation = None;
    match best.map(|index| &operations[index]) {
        None => {
            for output in declared {
                missing.push(Remaining {
                    output_id: Some(output.output_id.clone()),
                    name: "never-framed".to_owned(),
                    detail: "the channel framed no operation".to_owned(),
                });
            }
        }
        Some(op) => {
            best_operation = Some(op.operation_id.clone());
            for entry in &op.remaining {
                missing.push(Remaining {
                    output_id: entry.output_id.clone(),
                    name: entry.name.clone(),
                    detail: entry.detail.clone(),
                });
            }
            for entry in op.exported.iter().filter(|e| !e.destination.off_node()) {
                missing.push(Remaining {
                    output_id: Some(entry.output_id.clone()),
                    name: "lost-with-node".to_owned(),
                    detail: entry.destination.label(),
                });
            }
            let bundle_off_node = op
                .exported
                .iter()
                .any(|e| e.kind == OutputKind::RescueBundle && e.destination.off_node());
            rescue = Some(if bundle_off_node {
                RescueState::Present
            } else if op.empty_rescue.is_some() {
                RescueState::Empty
            } else {
                RescueState::Missing
            });
        }
    }
    Reconciliation {
        channel_holds,
        source: None,
        journal_as_of: None,
        read_at: 0,
        finished: false,
        best_operation,
        objects,
        missing,
        newer_unreadable: None,
        rescue,
        ask: false,
    }
}
