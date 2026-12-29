//! The adapter's part of the outputs design (sections 3, 5 and 8): preflight over the channel's
//! configuration and the policy's own numbers, the declaration shape the adapter refuses, the two
//! credentials, the pinned journal address, the store seeded at the contract, the actor every
//! call carries, and the row written before the reaper is armed. Each test is named for what it
//! proves.

use super::super::census::{ChannelHolds, ReconSource};
use super::super::channel::{ChannelConfig, ColdHome};
use super::super::nodefiles::{
    contract_digest_of, Credential, Declaration, HarvestCredential, Manifest, DECLARATION,
    HARVEST_CREDENTIAL, MANIFEST, NODE_CREDENTIAL,
};
use super::super::types::Refusal;
use super::*;

fn refusal_of(result: Result<Established, Refusal>) -> (Step, Reason) {
    let refusal = result.expect_err("the establish must refuse");
    (refusal.step, refusal.reason)
}

fn manifold(prefix: &str, client: bool) -> ChannelConfig {
    ChannelConfig {
        cold_home: ColdHome::Manifold {
            bucket: "bucket-0".to_owned(),
            prefix: prefix.to_owned(),
        },
        manifold_client: client,
    }
}

fn local() -> ChannelConfig {
    ChannelConfig {
        cold_home: ColdHome::Local {
            cold_root: "/cold".to_owned(),
        },
        manifold_client: true,
    }
}

#[test]
fn a_local_cold_home_is_refused_at_preflight_and_either_the_capability_or_the_configuration_failing_refuses(
) {
    // The capability is on, and the configuration keeps objects on the node.
    let mut lab = Lab::new();
    lab.p.backend.set_channel_config(local());
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::Preflight, Reason::OutputsDestinationOnNode)
    );
    // A Manifold home with no Manifold client cannot write there.
    let mut lab = Lab::new();
    lab.p.backend.set_channel_config(manifold("cold", false));
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::Preflight, Reason::OutputsDestinationOnNode)
    );
    // The configuration is good and the capability is off.
    let mut lab = Lab::new();
    lab.p.backend.caps.outputs_destination_off_node = false;
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::Preflight, Reason::OutputsDestinationOnNode)
    );
    // Both good: the lane establishes, and a named bucket alone was never the capability.
    let mut lab = Lab::new();
    lab.p
        .backend
        .set_channel_config(manifold("elsewhere", true));
    assert!(lab.establish().is_ok());
}

#[test]
fn nothing_is_reserved_when_preflight_refuses_over_the_configuration() {
    let mut lab = Lab::new();
    lab.p.backend.set_channel_config(local());
    let _ = lab.establish();
    assert!(
        lab.p.backend.log.is_empty(),
        "a refusal at preflight calls no verb: {:?}",
        lab.p.backend.log
    );
}

#[test]
fn policy_validation_refuses_the_numbers_that_cannot_hold_together() {
    type Change = Box<dyn Fn(&mut PlacementPolicy)>;
    let cases: Vec<(&str, Change)> = vec![
        (
            "min_export_window not below the export budget",
            Box::new(|p| p.min_export_window = p.export),
        ),
        (
            "export_calls_per_window zero",
            Box::new(|p| p.export_calls_per_window = 0),
        ),
        (
            "export_attempt_detail zero",
            Box::new(|p| p.export_attempt_detail = 0),
        ),
        (
            "refusal_ask_after zero",
            Box::new(|p| p.refusal_ask_after = 0),
        ),
        ("spent_ask_after zero", Box::new(|p| p.spent_ask_after = 0)),
        (
            "stranded_retry below poll_interval",
            Box::new(|p| p.stranded_retry = p.poll_interval - 1),
        ),
        ("harvest budget zero", Box::new(|p| p.harvest = 0)),
        ("harvest grace zero", Box::new(|p| p.harvest_grace = 0)),
        (
            "journal retention zero",
            Box::new(|p| p.journal_retention = 0),
        ),
        ("sweep_after zero", Box::new(|p| p.sweep_after = 0)),
        ("lane_lease negative", Box::new(|p| p.lane_lease = -1)),
        ("quiesce zero", Box::new(|p| p.quiesce = 0)),
        ("delete negative", Box::new(|p| p.delete = -5)),
        ("verify zero", Box::new(|p| p.verify = 0)),
        ("begin_wait zero", Box::new(|p| p.begin_wait = 0)),
        ("stop_wait negative", Box::new(|p| p.stop_wait = -1)),
        ("doubt_budget zero", Box::new(|p| p.doubt_budget = 0)),
        ("age_limit negative", Box::new(|p| p.age_limit = -1)),
        (
            "salvage_retention zero",
            Box::new(|p| p.salvage_retention = 0),
        ),
        ("skew_step negative", Box::new(|p| p.skew_step = -1)),
        ("warn_lead negative", Box::new(|p| p.warn_lead = -1)),
        ("haircut negative", Box::new(|p| p.haircut = Some(-1))),
    ];
    for (name, change) in cases {
        let mut lab = Lab::new();
        change(&mut lab.p.policy);
        assert_eq!(
            refusal_of(lab.establish()),
            (Step::Preflight, Reason::PolicyInvalid),
            "{name}"
        );
    }
}

#[test]
fn the_journal_prefix_is_validated_and_disjoint_from_the_object_prefix() {
    let bad_prefix = |prefix: &str| {
        let mut lab = Lab::new();
        lab.p.policy.journal_prefix = prefix.to_owned();
        refusal_of(lab.establish())
    };
    for prefix in ["", "/absolute/", "up/../out/", "no-trailing-slash"] {
        assert_eq!(
            bad_prefix(prefix),
            (Step::Preflight, Reason::PolicyInvalid),
            "{prefix:?}"
        );
    }
    // Overlap is judged by whole path segments, in both directions.
    let overlap = |objects: &str, journal: &str| {
        let policy = {
            let mut policy = PlacementPolicy::proposal();
            policy.journal_prefix = journal.to_owned();
            policy
        };
        policy.validate(&manifold(objects, true))
    };
    assert!(
        overlap("cold", "cold/journal/").is_err(),
        "the journal inside the objects"
    );
    assert!(
        overlap("cold/objects", "cold/").is_err(),
        "the objects inside the journal"
    );
    assert!(overlap("cold", "cold/").is_err(), "equal");
    assert!(
        overlap("cold", "colder/").is_ok(),
        "`colder` is not inside `cold`"
    );
    assert!(overlap("cold", "journal/").is_ok());
}

#[test]
fn journal_prefix_overlap_is_not_judged_for_a_local_home() {
    let mut policy = PlacementPolicy::proposal();
    policy.journal_prefix = "cold/journal/".to_owned();
    // A local home has no key space to overlap: the policy is not what refuses it.
    assert_eq!(policy.validate(&local()), Ok(()));
    let mut lab = Lab::new();
    lab.p.policy.journal_prefix = "cold/journal/".to_owned();
    lab.p.backend.set_channel_config(local());
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::Preflight, Reason::OutputsDestinationOnNode),
        "the home itself is refused, by its own check"
    );
}

#[test]
fn declaration_invalid_refuses_through_the_adapter_before_any_verb() {
    type Change = Box<dyn Fn(&mut PlacementRequest)>;
    let cases: Vec<(&str, Change)> = vec![
        (
            "a duplicate id",
            Box::new(|r| {
                r.outputs.push(DeclaredOutput {
                    output_id: "handoff".to_owned(),
                    path: "outputs/other.md".to_owned(),
                    kind: OutputKind::LargeEvidence,
                })
            }),
        ),
        (
            "a missing bundle",
            Box::new(|r| r.outputs.retain(|o| o.kind != OutputKind::RescueBundle)),
        ),
        (
            "a forbidden kind",
            Box::new(|r| {
                r.outputs.push(DeclaredOutput {
                    output_id: "notes".to_owned(),
                    path: "outputs/notes.txt".to_owned(),
                    kind: OutputKind::CoordinationText,
                })
            }),
        ),
        (
            "a path outside the outputs allocation",
            Box::new(|r| r.outputs[0].path = "elsewhere/handoff.md".to_owned()),
        ),
        (
            "a path that breaks the lexical rule",
            Box::new(|r| r.outputs[0].path = "outputs/../handoff.md".to_owned()),
        ),
        (
            "a handoff that is not large evidence",
            Box::new(|r| r.handoff = "rescue".to_owned()),
        ),
        (
            "an incomplete actor",
            Box::new(|r| r.actor.generation_digest.clear()),
        ),
        (
            "a duplicate path under another id",
            Box::new(|r| {
                r.outputs.push(DeclaredOutput {
                    output_id: "copy".to_owned(),
                    path: "outputs/handoff.md".to_owned(),
                    kind: OutputKind::LargeEvidence,
                })
            }),
        ),
        (
            "a second bundle",
            Box::new(|r| {
                r.outputs.push(DeclaredOutput {
                    output_id: "rescue-two".to_owned(),
                    path: "outputs/rescue-two.bundle".to_owned(),
                    kind: OutputKind::RescueBundle,
                })
            }),
        ),
        (
            "a small-text output",
            Box::new(|r| {
                r.outputs.push(DeclaredOutput {
                    output_id: "note".to_owned(),
                    path: "outputs/note.txt".to_owned(),
                    kind: OutputKind::SmallText,
                })
            }),
        ),
        (
            "a handoff that names no declared output",
            Box::new(|r| r.handoff = "nothing".to_owned()),
        ),
        (
            "a path that is the outputs allocation itself",
            Box::new(|r| r.outputs[0].path = "outputs".to_owned()),
        ),
        (
            "an absolute output path",
            Box::new(|r| r.outputs[0].path = "/work/outputs/handoff.md".to_owned()),
        ),
        (
            "an empty segment",
            Box::new(|r| r.outputs[0].path = "outputs//handoff.md".to_owned()),
        ),
        (
            "a `.` segment",
            Box::new(|r| r.outputs[0].path = "outputs/./handoff.md".to_owned()),
        ),
        (
            "a backslash",
            Box::new(|r| r.outputs[0].path = "outputs\\handoff.md".to_owned()),
        ),
        (
            "a control character",
            Box::new(|r| r.outputs[0].path = "outputs/hand\toff.md".to_owned()),
        ),
        (
            "an empty path",
            Box::new(|r| r.outputs[0].path = String::new()),
        ),
    ];
    for (name, change) in cases {
        let mut lab = Lab::new();
        let outcome = lab.establish_with(|request| change(request));
        assert_eq!(
            refusal_of(outcome),
            (Step::Preflight, Reason::DeclarationInvalid),
            "{name}"
        );
        assert!(lab.p.backend.log.is_empty(), "{name}: no verb ran");
    }
}

#[test]
fn the_two_credentials_are_separate_files_delivered_at_write_contract_and_outside_the_hash_chain() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let store = lab.p.backend.store();
    assert_ne!(NODE_CREDENTIAL, HARVEST_CREDENTIAL);
    let node: Credential = load(&store, NODE_CREDENTIAL).expect("the node credential");
    let harvest: HarvestCredential =
        load(&store, HARVEST_CREDENTIAL).expect("the harvest credential");
    assert_eq!(node.incarnation, INC);
    assert_eq!(harvest.incarnation, INC);
    assert_eq!(
        harvest.prefix,
        lab.node().sections.export.journal.prefix,
        "scoped to the journal"
    );
    // The chain anchor is the digest of the declaration and the manifest alone: replacing either
    // credential moves nothing in it.
    let declaration: Declaration = load(&store, DECLARATION).unwrap();
    let manifest: Manifest = load(&store, MANIFEST).unwrap();
    let anchor = contract_digest_of(&declaration, &manifest);
    assert_eq!(lab.row().contract_anchor.as_ref(), Some(&anchor));
    let mut store = lab.p.backend.store();
    super::super::nodefiles::save(
        &mut store,
        NODE_CREDENTIAL,
        &Credential { expires: 1, ..node },
    )
    .unwrap();
    assert_eq!(
        contract_digest_of(
            &load::<Declaration>(&store, DECLARATION).unwrap(),
            &load::<Manifest>(&store, MANIFEST).unwrap()
        ),
        anchor
    );
    // The delivery order of the verbs: the contract before the reaper, with both files in it.
    let log = &lab.p.backend.log;
    let contract = log.iter().position(|v| v == "write_contract").unwrap();
    let reaper = log.iter().position(|v| v == "start_reaper").unwrap();
    assert!(contract < reaper);
}

#[test]
fn both_credentials_outlive_the_horizon_and_the_fake_enforces_their_expiry() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    let store = lab.p.backend.store();
    let lease = lab.lease();
    let node: Credential = load(&store, NODE_CREDENTIAL).unwrap();
    let harvest: HarvestCredential = load(&store, HARVEST_CREDENTIAL).unwrap();
    assert!(node.expires > lease.horizon());
    assert_eq!(node.expires, harvest.expires, "one expiry for both");
    assert_eq!(
        node.expires,
        lease
            .not_later_than
            .unwrap_or(lease.guaranteed_until + policy.doubt_budget)
    );
    // The export door enforces the credential it is handed.
    lab.lane_works();
    let mut store = lab.p.backend.store();
    super::super::nodefiles::save(
        &mut store,
        NODE_CREDENTIAL,
        &Credential { expires: 0, ..node },
    )
    .unwrap();
    lab.p.backend.channel.refuse_all = None;
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_ne!(
        export.state,
        ExportState::Exported,
        "an expired credential exports nothing"
    );
    assert!(export
        .attempts
        .iter()
        .any(|a| a.reason.as_ref().is_some_and(|r| r
            .detail
            .as_ref()
            .is_some_and(|d| d.to_string().contains("credential-expired")))));
}

#[test]
fn the_journal_address_is_pinned_at_establish_and_a_changed_policy_does_not_redirect_the_read() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let pinned = lab.row().export.journal.clone();
    assert!(pinned.prefix.starts_with(&policy.journal_prefix));
    assert!(!pinned.config_digest.is_empty());
    lab.advance(policy.lane_lease + HOUR);
    // The configuration and the policy change between the harvest and the read.
    lab.p.policy.journal_prefix = "moved/".to_owned();
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(
        row.export.journal, pinned,
        "the recorded pair is what is read"
    );
    let reading = row.export_reconciliation.expect("a reading");
    assert_eq!(reading.channel_holds, ChannelHolds::All);
    assert_eq!(reading.source, Some(ReconSource::Harvested));
}

#[test]
fn the_store_is_seeded_at_write_contract_and_a_declaration_mismatch_fails_it() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let declared = lab.p.backend.channel.read_assignment("assignment-1");
    assert_eq!(
        declared,
        Some(request().outputs),
        "the store holds the declarations"
    );
    // The store drops a declaration: the read-back catches it before the reaper is armed.
    let mut lab = Lab::new();
    lab.p.backend.faults.store_drops_output = true;
    let refusal = lab.establish().expect_err("a mismatch refuses");
    assert_eq!(
        (refusal.step, refusal.reason),
        (Step::WriteContract, Reason::NodeWriteFailed)
    );
    assert!(
        refusal.detail.contains("store-declaration-mismatch"),
        "{}",
        refusal.detail
    );
    assert!(!lab.p.backend.log.iter().any(|v| v == "start_reaper"));
}

#[test]
fn store_init_refusal_fails_write_contract() {
    let mut lab = Lab::new();
    lab.p.backend.faults.store_init_refused = true;
    let refusal = lab.establish().expect_err("an init refusal refuses");
    assert_eq!(
        (refusal.step, refusal.reason),
        (Step::WriteContract, Reason::NodeWriteFailed)
    );
    assert!(
        refusal.detail.contains("store-init-refused"),
        "{}",
        refusal.detail
    );
    assert!(!lab.p.backend.log.iter().any(|v| v == "start_reaper"));
    // A cold home the store cannot honour is refused by the same name.
    let mut lab = Lab::new();
    lab.p.backend.config = ChannelConfig {
        cold_home: ColdHome::Manifold {
            bucket: "another".to_owned(),
            prefix: "cold".to_owned(),
        },
        manifold_client: true,
    };
    let refusal = lab.establish().expect_err("a differing home refuses");
    assert!(
        refusal.detail.contains("store-init-refused"),
        "{}",
        refusal.detail
    );
}

#[test]
fn the_seed_declares_the_actors_registry_and_lane_and_the_digest_travels_with_every_call() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let actor = request().actor;
    assert_eq!(
        lab.p.backend.channel.seeded_lanes(),
        Some(&[(actor.registry.clone(), actor.lane.clone())][..]),
        "the seed names only the registry and the lane, never the digest"
    );
    // The actor is fixed at establish: in the declaration and in the node's export section.
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).unwrap();
    assert_eq!(declaration.actor, actor);
    assert_eq!(lab.node().sections.export.actor, actor);
    // A reboot changes the machine and nothing about who the reaper is at the channel.
    lab.p.backend.reboot();
    lab.p.backend.channel.force_spent = 2;
    lab.advance(policy.lane_lease + HOUR);
    assert_eq!(
        lab.node().sections.export.actor,
        actor,
        "a reboot keeps the digest"
    );
    let requests = &lab.p.backend.channel.requests;
    assert!(requests.len() >= 3, "a first call and its continuations");
    for (request, _) in requests {
        assert_eq!(request.actor, actor, "the declared actor, digest included");
    }
}

#[test]
fn the_export_call_never_carries_an_expected_claim_generation() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // Two spent answers: a first call and two continuations are all requests of one window.
    lab.p.backend.channel.force_spent = 2;
    lab.advance(policy.lane_lease + HOUR);
    let requests = &lab.p.backend.channel.requests;
    assert!(requests.len() >= 3, "{} requests", requests.len());
    assert!(requests
        .iter()
        .all(|(request, _)| request.expected_claim_generation.is_none()));
}

#[test]
fn arming_started_is_written_before_the_start_reaper_verb() {
    let mut lab = Lab::new();
    let _ = lab.est();
    assert!(
        lab.row().arming_started,
        "a lane that armed a reaper may have a journal"
    );
    // A lane refused before the reaper was ever started never sets it.
    let mut early = Lab::new();
    early.p.backend.faults.store_init_refused = true;
    let _ = early.establish();
    assert!(!early.row().arming_started);
}

#[test]
fn a_failed_arming_started_write_refuses_row_write_failed_and_never_calls_the_verb() {
    // Let N row writes succeed and fail every later one (the writes before arming ignore their
    // errors, so several values of N reach the arming write with it failing). Whenever the
    // arming write is the one that fails, the verb must not have run.
    let mut hits = Vec::new();
    for allowed in 0..40 {
        let mut lab = Lab::new();
        lab.p.rows.writes_left.set(Some(allowed));
        let Err(refusal) = lab.establish() else {
            continue;
        };
        if refusal.step == Step::StartReaper && refusal.reason == Reason::RowWriteFailed {
            hits.push(allowed);
            assert!(
                !lab.p.backend.log.iter().any(|verb| verb == "start_reaper"),
                "the verb ran although the row could not record arming (allowed {allowed})"
            );
            assert!(
                !lab.row().arming_started,
                "the row on disk never claims arming that was refused"
            );
        }
    }
    assert!(
        !hits.is_empty(),
        "some budget makes the arming write the failing one"
    );
    // The next budget lets the arming write land, and only then does the verb run.
    let next = hits.last().unwrap() + 1;
    let mut lab = Lab::new();
    lab.p.rows.writes_left.set(Some(next));
    let _ = lab.establish();
    assert!(lab.p.backend.log.iter().any(|verb| verb == "start_reaper"));
    assert!(lab.row().arming_started);
}

#[test]
fn a_request_states_its_own_geometry_and_eden_is_a_lane_root() {
    // The default layout passes; each of these is a geometry only a request can state.
    type Change = Box<dyn Fn(&mut PlacementRequest)>;
    let cases: Vec<(&str, Change)> = vec![
        (
            "outputs inside the cache",
            Box::new(|r| {
                r.path_overrides
                    .push((Category::Cache, "/lane/inc-1/cache".to_owned()));
                r.path_overrides
                    .push((Category::Outputs, "/lane/inc-1/cache/outputs".to_owned()));
            }),
        ),
        (
            "a state equal to the incarnation root",
            Box::new(|r| r.path_overrides.push((Category::State, "/work".to_owned()))),
        ),
        (
            "eden under the checkout",
            Box::new(|r| {
                r.eden_bytes = 1 << 20;
                r.path_overrides
                    .push((Category::Eden, "/work/checkout/eden".to_owned()));
            }),
        ),
        (
            "a second slot",
            Box::new(|r| {
                r.extra_paths
                    .push((Category::Slot, "/work/second".to_owned(), GIB))
            }),
        ),
        (
            "the contract under outputs",
            Box::new(|r| {
                r.path_overrides
                    .push((Category::Contract, "/work/outputs/contract".to_owned()))
            }),
        ),
    ];
    for (name, change) in cases {
        let mut lab = Lab::new();
        let outcome = lab.establish_with(|request| change(request));
        assert_eq!(
            refusal_of(outcome),
            (Step::Preflight, Reason::DeclarationInvalid),
            "{name}"
        );
        assert!(lab.p.backend.log.is_empty(), "{name}: no verb ran");
    }
    // With an eden allocation beside the others, the lane writes there, the export is whole,
    // and delete works over it too.
    let mut lab = Lab::new();
    let _ = lab
        .establish_with(|request| request.eden_bytes = 1 << 20)
        .expect("a lane with eden establishes");
    lab.lane_works();
    assert!(lab
        .p
        .backend
        .lane_writes("/lane/inc-1/eden/work.bin", 64)
        .is_ok());
    assert!(lab
        .p
        .backend
        .lane_writes("/lane/inc-1/edenx/work.bin", 64)
        .is_err());
    let policy = lab.policy();
    lab.advance(policy.lane_lease + HOUR);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Exported);
    assert_eq!(node.sections.teardown_disk, DiskState::DeletedVerified);
    assert!(!lab.host().disk("/lane/inc-1/eden/work.bin").exists());
    assert!(lab
        .row()
        .allocations
        .iter()
        .any(|allocation| allocation.category == Category::Eden));
}

#[test]
fn preflight_takes_the_channel_configuration_as_an_input() {
    let lab = Lab::new();
    let caps = lab.p.backend.capabilities();
    let asked = request();
    // The backend's own configuration is a good Manifold one; the one passed in decides.
    assert_eq!(lab.p.backend.channel_config(), manifold("cold", true));
    assert_eq!(
        lab.p.preflight(&caps, &asked, &local()).unwrap_err().reason,
        Reason::OutputsDestinationOnNode,
        "a configuration handed in that keeps objects on the node refuses, whatever the backend holds"
    );
    // And the other way: a backend now holding a refused configuration passes when handed a good
    // one with the capabilities it reported while its own was good.
    let mut lab = Lab::new();
    let caps = lab.p.backend.capabilities();
    lab.p.backend.set_channel_config(local());
    assert!(lab
        .p
        .preflight(&caps, &asked, &manifold("cold", true))
        .is_ok());
    // It judges the policy against the configuration it was given too.
    let mut lab = Lab::new();
    lab.p.policy.journal_prefix = "cold/journal/".to_owned();
    let caps = lab.p.backend.capabilities();
    assert_eq!(
        lab.p
            .preflight(&caps, &asked, &manifold("cold", true))
            .unwrap_err()
            .reason,
        Reason::PolicyInvalid
    );
    assert!(
        lab.p
            .preflight(&caps, &asked, &manifold("elsewhere", true))
            .is_ok(),
        "the same policy against another configuration is fine"
    );
}

#[test]
fn the_capability_is_derived_from_the_configuration_not_from_a_bucket_being_named() {
    let mut lab = Lab::new();
    let off_node = |lab: &Lab| lab.p.backend.capabilities().outputs_destination_off_node;
    assert!(off_node(&lab), "a Manifold home with a client");
    lab.p.backend.set_channel_config(manifold("cold", false));
    assert!(!off_node(&lab), "a Manifold home no client can write to");
    lab.p.backend.set_channel_config(local());
    assert!(!off_node(&lab), "a local home");
    // A local tree that is named like a bucket is still a local tree.
    lab.p.backend.set_channel_config(ChannelConfig {
        cold_home: ColdHome::Local {
            cold_root: "manifold://cold".to_owned(),
        },
        manifold_client: true,
    });
    assert!(!off_node(&lab), "a name that looks like a bucket");
    // The backend's own fault switch can still take it away from a good configuration.
    lab.p.backend.set_channel_config(manifold("cold", true));
    assert!(off_node(&lab));
    lab.p.backend.caps.outputs_destination_off_node = false;
    assert!(!off_node(&lab));
}
