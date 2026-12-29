//! The outputs channel's fake, proven against the shapes the design says the real one has
//! (section 8): one id per attempt, the spent frame and fingerprint, the clock bound, the
//! freshness proof of an empty rescue, the destination scheme and the listing.

use super::channel::*;
use super::clock::{Clock, ManualClock};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const ROOT: &str = "/inc";

/// Files on a fake node, shared between the test and the channel.
#[derive(Clone, Default)]
struct MemFiles(Rc<RefCell<BTreeMap<String, FileFacts>>>);

impl MemFiles {
    fn put(&self, rel: &str, sha: &str, bytes: u64) {
        self.0.borrow_mut().insert(
            rel.to_owned(),
            FileFacts {
                bytes,
                sha256: sha.to_owned(),
                malformed: false,
                escapes: false,
            },
        );
    }
    fn remove(&self, rel: &str) {
        self.0.borrow_mut().remove(rel);
    }
    fn malform(&self, rel: &str) {
        if let Some(file) = self.0.borrow_mut().get_mut(rel) {
            file.malformed = true;
        }
    }
}

impl OutputFiles for MemFiles {
    fn root_exists(&self, slot_root: &str) -> bool {
        slot_root == ROOT
    }
    fn facts(&self, slot_root: &str, rel: &str) -> Option<FileFacts> {
        (slot_root == ROOT)
            .then(|| self.0.borrow().get(rel).cloned())
            .flatten()
    }
}

fn declared() -> Vec<DeclaredOutput> {
    let out = |id: &str, path: &str, kind| DeclaredOutput {
        output_id: id.to_owned(),
        path: path.to_owned(),
        kind,
    };
    vec![
        out("evidence", "outputs/ev.txt", OutputKind::LargeEvidence),
        out("handoff", "outputs/handoff.md", OutputKind::LargeEvidence),
        out("rescue", "outputs/rescue.bundle", OutputKind::RescueBundle),
    ]
}

fn manifold(client: bool) -> ChannelConfig {
    ChannelConfig {
        cold_home: ColdHome::Manifold {
            bucket: "bkt".to_owned(),
            prefix: "cold".to_owned(),
        },
        manifold_client: client,
    }
}

fn actor() -> Actor {
    Actor {
        registry: "reg".to_owned(),
        lane: "reaper".to_owned(),
        generation_digest: "digest-1".to_owned(),
    }
}

struct Rig {
    channel: FakeChannel,
    files: MemFiles,
    clock: ManualClock,
    auth: Auth,
}

fn fresh_rig(config: ChannelConfig) -> Rig {
    let files = MemFiles::default();
    files.put("outputs/ev.txt", "sha-ev", 100);
    files.put("outputs/handoff.md", "sha-handoff", 10);
    files.put("outputs/rescue.bundle", "sha-bundle", 50);
    let clock = ManualClock::at(10_000);
    let mut channel = FakeChannel::new(config.clone(), Box::new(files.clone()), clock.clone());
    channel
        .init_store(
            StoreSeed::proposal(),
            vec![("reg".to_owned(), "reaper".to_owned())],
            &config.cold_home,
        )
        .expect("the seed is accepted");
    channel
        .create_assignment("a1", declared())
        .expect("the assignment is created");
    Rig {
        channel,
        files,
        auth: Auth {
            expires: 1_000_000,
            incarnation: "inc".to_owned(),
            assignment_id: "a1".to_owned(),
            slot_root: ROOT.to_owned(),
            object_prefix: object_prefix_of(&config.cold_home),
        },
        clock,
    }
}

/// The same credential, bound to another assignment: the door's own tests that name one.
fn bound_to(auth: &Auth, assignment: &str) -> Auth {
    Auth {
        assignment_id: assignment.to_owned(),
        ..auth.clone()
    }
}

fn request(rig: &Rig, n: u32) -> ExportRequest {
    let now = rig.clock.now();
    ExportRequest {
        op: format!("export:inc:{n}"),
        slot_root: ROOT.to_owned(),
        commit: "c0ffee".to_owned(),
        owner_record: "lane-owner".to_owned(),
        expires_at: 5_000_000,
        rescue: RescueRequirement::Required,
        empty_rescue: None,
        t0: now,
        quiesce_seconds: 300,
        export_seconds: 1_200,
        at: now,
        actor: actor(),
        expected_claim_generation: None,
    }
}

fn clean_proof(rig: &Rig) -> EmptyRescue {
    let now = rig.clock.now();
    EmptyRescue {
        head: "c0ffee".to_owned(),
        upstream: "origin/main".to_owned(),
        ahead: 0,
        behind: 0,
        porcelain_status: String::new(),
        unpushed_refs: Vec::new(),
        stash_entries: 0,
        quiesced_at: now,
        captured_at: now,
    }
}

fn names(receipt: &ExportReceipt) -> Vec<String> {
    receipt
        .refused
        .iter()
        .map(|entry| entry.name.clone())
        .collect()
}

#[test]
fn export_three_answers() {
    let mut rig = fresh_rig(manifold(true));
    let first = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    assert_eq!(first.status, ReceiptStatus::Exported);
    assert!(first.teardown_allowed && first.refused.is_empty());
    assert_eq!(first.exported.len(), 3);
    assert!(first
        .exported
        .iter()
        .all(|entry| entry.destination.off_node()));

    let mut partial = fresh_rig(manifold(true));
    partial.files.remove("outputs/handoff.md");
    let answer = partial
        .channel
        .export(&partial.auth, "a1", &request(&partial, 1))
        .unwrap();
    assert_eq!(answer.status, ReceiptStatus::Partial);
    assert!(!answer.teardown_allowed);
    assert_eq!(names(&answer), ["output-missing"]);
    assert_eq!(answer.refused[0].output_id.as_deref(), Some("handoff"));

    let mut refused = fresh_rig(manifold(true));
    for rel in [
        "outputs/ev.txt",
        "outputs/handoff.md",
        "outputs/rescue.bundle",
    ] {
        refused.files.remove(rel);
    }
    let answer = refused
        .channel
        .export(&refused.auth, "a1", &request(&refused, 1))
        .unwrap();
    assert_eq!(answer.status, ReceiptStatus::Refused);
    assert!(answer.exported.is_empty());
    assert!(names(&answer).contains(&"rescue-missing".to_owned()));
}

#[test]
fn a_reused_id_is_spent_whatever_the_first_attempt_answered() {
    let mut rig = fresh_rig(manifold(true));
    rig.files.remove("outputs/handoff.md");
    let first = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    assert_eq!(first.status, ReceiptStatus::Partial);
    rig.files.put("outputs/handoff.md", "sha-handoff", 10);
    let again = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    assert_eq!(again.status, ReceiptStatus::Refused);
    assert_eq!(names(&again), [SPENT_NAME]);
    assert!(again.exported.is_empty() && !again.teardown_allowed);
    // A fresh id under the same frame exports what is there now.
    let retry = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 2))
        .unwrap();
    assert_eq!(retry.status, ReceiptStatus::Exported);
    let listing = rig
        .channel
        .export_operations(&rig.auth, "a1", "export:inc:")
        .unwrap();
    assert_eq!(
        listing.operations.len(),
        2,
        "the spent answer framed nothing"
    );
}

#[test]
fn the_spent_fingerprint_ignores_t0_at_and_deadline_and_covers_commit_owner_expiry_rescue_slot_root_declarations_assignment_actor_and_claim_generation(
) {
    let mut rig = fresh_rig(manifold(true));
    rig.channel.create_assignment("a2", declared()).unwrap();
    let base = request(&rig, 1);
    rig.channel.export(&rig.auth, "a1", &base).unwrap();
    // Not framed: the same id under another t0, at, window or deadline is a spent receipt.
    rig.clock.advance(100);
    let mut moved = request(&rig, 1);
    moved.quiesce_seconds = 10;
    moved.export_seconds = 20;
    let receipt = rig.channel.export(&rig.auth, "a1", &moved).unwrap();
    assert_eq!(names(&receipt), [SPENT_NAME]);

    type Change = Box<dyn Fn(&mut ExportRequest)>;
    let changed: Vec<(&str, Change)> = vec![
        ("commit", Box::new(|r| r.commit = "other".to_owned())),
        (
            "owner record",
            Box::new(|r| r.owner_record = "someone".to_owned()),
        ),
        ("expiry", Box::new(|r| r.expires_at += 1)),
        (
            "rescue",
            Box::new(|r| r.rescue = RescueRequirement::NotRequired),
        ),
        ("slot root", Box::new(|r| r.slot_root = "/other".to_owned())),
        (
            "actor digest",
            Box::new(|r| r.actor.generation_digest = "digest-2".to_owned()),
        ),
        (
            "claim generation",
            Box::new(|r| r.expected_claim_generation = Some(3)),
        ),
    ];
    for (what, change) in changed {
        let mut other = request(&rig, 1);
        change(&mut other);
        // The credential follows the root the request names, which the door checks first.
        let auth = Auth {
            slot_root: other.slot_root.clone(),
            ..rig.auth.clone()
        };
        let outcome = rig.channel.export(&auth, "a1", &other);
        assert!(
            matches!(outcome, Err(ChannelError::SpentOperation(_))),
            "{what}: {outcome:?}"
        );
    }
    // The same id under another assignment is a different fingerprint.
    let other_assignment = rig
        .channel
        .export(&bound_to(&rig.auth, "a2"), "a2", &request(&rig, 1));
    assert!(matches!(
        other_assignment,
        Err(ChannelError::SpentOperation(_))
    ));
    // The declarations are part of the frame: changing them changes it.
    let mut shorter = declared();
    shorter.pop();
    rig.channel.create_assignment("a1", shorter).unwrap();
    let after = rig.channel.export(&rig.auth, "a1", &request(&rig, 1));
    assert!(matches!(after, Err(ChannelError::SpentOperation(_))));
}

#[test]
fn at_exactly_300_seconds_is_accepted_and_beyond_it_is_refused_with_the_id_unspent_and_absent_from_the_listing(
) {
    let mut rig = fresh_rig(manifold(true));
    let mut edge = request(&rig, 1);
    edge.at = rig.clock.now() + AT_BOUND;
    assert!(rig.channel.export(&rig.auth, "a1", &edge).is_ok());
    let mut beyond = request(&rig, 2);
    beyond.at = rig.clock.now() + AT_BOUND + 1;
    assert_eq!(
        rig.channel.export(&rig.auth, "a1", &beyond),
        Err(ChannelError::AtOutsideClockBound)
    );
    assert!(!rig.channel.framed("export:inc:2"));
    let listing = rig
        .channel
        .export_operations(&rig.auth, "a1", "export:inc:")
        .unwrap();
    assert_eq!(listing.operations.len(), 1);
    // The id is still free: the same attempt with an honest `at` now frames.
    assert_eq!(
        rig.channel
            .export(&rig.auth, "a1", &request(&rig, 2))
            .unwrap()
            .status,
        ReceiptStatus::Exported
    );
    assert_eq!(
        rig.channel.calls, 2,
        "a refused bound never reached the door"
    );
}

#[test]
fn the_clock_check_precedes_the_spent_id_check() {
    let mut rig = fresh_rig(manifold(true));
    rig.channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    let mut late = request(&rig, 1);
    late.at = rig.clock.now() - AT_BOUND - 5;
    assert_eq!(
        rig.channel.export(&rig.auth, "a1", &late),
        Err(ChannelError::AtOutsideClockBound)
    );
}

#[test]
fn the_proof_of_an_empty_rescue_must_sit_inside_the_window() {
    let mut rig = fresh_rig(manifold(true));
    rig.files.remove("outputs/rescue.bundle");
    let fresh = |rig: &Rig, n| {
        let mut request = request(rig, n);
        request.empty_rescue = Some(clean_proof(rig));
        request
    };
    let ok = rig
        .channel
        .export(&rig.auth, "a1", &fresh(&rig, 1))
        .unwrap();
    assert_eq!(ok.status, ReceiptStatus::Exported);
    assert!(ok.empty_rescue.is_some());
    assert!(
        ok.exported
            .iter()
            .all(|entry| entry.kind != OutputKind::RescueBundle),
        "a clean lane has no bundle in either list"
    );
    assert!(ok.refused.is_empty());

    let mut early = fresh(&rig, 2);
    early.empty_rescue.as_mut().unwrap().quiesced_at = early.t0 - 1;
    let answer = rig.channel.export(&rig.auth, "a1", &early).unwrap();
    assert!(
        names(&answer).contains(&"rescue-missing".to_owned()),
        "quiesced before t0"
    );

    let mut late = fresh(&rig, 3);
    late.empty_rescue.as_mut().unwrap().captured_at = late.at + 1;
    let answer = rig.channel.export(&rig.auth, "a1", &late).unwrap();
    assert!(
        names(&answer).contains(&"rescue-missing".to_owned()),
        "captured after at"
    );

    let mut past = fresh(&rig, 4);
    past.quiesce_seconds = 0;
    past.export_seconds = 0;
    past.t0 = past.at - 10;
    past.empty_rescue.as_mut().unwrap().quiesced_at = past.t0;
    past.empty_rescue.as_mut().unwrap().captured_at = past.t0;
    let answer = rig.channel.export(&rig.auth, "a1", &past).unwrap();
    assert!(
        names(&answer).contains(&"rescue-missing".to_owned()),
        "sent past the deadline"
    );

    let mut dirty = fresh(&rig, 5);
    dirty.empty_rescue.as_mut().unwrap().stash_entries = 1;
    let answer = rig.channel.export(&rig.auth, "a1", &dirty).unwrap();
    assert!(
        names(&answer).contains(&"rescue-missing".to_owned()),
        "a stash entry is not empty"
    );
}

#[test]
fn a_bundle_past_the_deadline_is_not_refused_by_the_door() {
    let mut rig = fresh_rig(manifold(true));
    let mut late = request(&rig, 1);
    late.quiesce_seconds = 0;
    late.export_seconds = 0;
    late.t0 = late.at - 600;
    let answer = rig.channel.export(&rig.auth, "a1", &late).unwrap();
    assert_eq!(
        answer.status,
        ReceiptStatus::Exported,
        "the door checks neither for a present bundle"
    );
    assert_eq!(answer.deadline, Some(late.t0));
}

#[test]
fn a_bundle_that_arrives_wins_over_the_record_and_a_malformed_one_is_named() {
    let mut rig = fresh_rig(manifold(true));
    let mut both = request(&rig, 1);
    both.empty_rescue = Some(clean_proof(&rig));
    let answer = rig.channel.export(&rig.auth, "a1", &both).unwrap();
    assert!(answer.empty_rescue.is_none(), "the bundle wins");
    assert!(answer
        .exported
        .iter()
        .any(|entry| entry.kind == OutputKind::RescueBundle));

    rig.files.malform("outputs/rescue.bundle");
    rig.files.put("outputs/ev.txt", "sha-ev-2", 100);
    let answer = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 2))
        .unwrap();
    assert_eq!(names(&answer), ["rescue-bundle-malformed"]);
    assert_eq!(answer.status, ReceiptStatus::Partial);
}

#[test]
fn an_export_with_neither_a_bundle_nor_a_proof_is_refused_rescue_missing_and_a_missing_root_is_named(
) {
    let mut rig = fresh_rig(manifold(true));
    rig.files.remove("outputs/rescue.bundle");
    let answer = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    assert_eq!(answer.status, ReceiptStatus::Partial);
    assert_eq!(names(&answer), ["rescue-missing"]);
    assert!(
        answer.refused[0].output_id.is_none(),
        "a request-level code carries no output id"
    );

    let mut elsewhere = request(&rig, 2);
    elsewhere.slot_root = "/nowhere".to_owned();
    let auth = Auth {
        slot_root: "/nowhere".to_owned(),
        ..rig.auth.clone()
    };
    let answer = rig.channel.export(&auth, "a1", &elsewhere).unwrap();
    assert_eq!(names(&answer), ["slot-root-missing"]);
}

#[test]
fn a_credential_is_bound_to_its_assignment_slot_root_and_object_prefix() {
    let mut rig = fresh_rig(manifold(true));
    rig.channel.create_assignment("a2", declared()).unwrap();
    rig.channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    let out_of_scope = || ChannelError::Other("credential-out-of-scope".to_owned());
    // Another assignment of the same store, with the incarnation's own operation id.
    assert_eq!(
        rig.channel.export(&rig.auth, "a2", &request(&rig, 2)),
        Err(out_of_scope())
    );
    assert!(!rig.channel.framed("export:inc:2"), "nothing was framed");
    // Another root, which exists as far as the door can tell.
    let mut elsewhere = request(&rig, 3);
    elsewhere.slot_root = "/another/root".to_owned();
    assert_eq!(
        rig.channel.export(&rig.auth, "a1", &elsewhere),
        Err(out_of_scope())
    );
    assert!(!rig.channel.framed("export:inc:3"));
    // A listing and a status read are reads the credential makes.
    assert!(matches!(
        rig.channel.export_operations(&rig.auth, "a2", "export:inc:"),
        Err(ChannelError::Other(text)) if text == "credential-out-of-scope"
    ));
    let neighbour = Auth {
        incarnation: "inc2".to_owned(),
        ..rig.auth.clone()
    };
    let mut theirs = request(&rig, 1);
    theirs.op = "export:inc2:1".to_owned();
    rig.channel.export(&neighbour, "a1", &theirs).unwrap();
    let mut under_a2 = request(&rig, 7);
    under_a2.op = "export:inc:7".to_owned();
    rig.channel
        .export(&bound_to(&rig.auth, "a2"), "a2", &under_a2)
        .unwrap();
    assert_eq!(
        rig.channel
            .export_status(&rig.auth, "export:inc:1")
            .unwrap()
            .status,
        ReceiptStatus::Exported
    );
    assert_eq!(
        rig.channel.export_status(&rig.auth, "export:inc2:1"),
        Err(out_of_scope()),
        "another incarnation's operation"
    );
    assert_eq!(
        rig.channel.export_status(&rig.auth, "export:inc:7"),
        Err(out_of_scope()),
        "an operation framed under another assignment"
    );
    let expired = Auth {
        expires: rig.clock.now(),
        ..rig.auth.clone()
    };
    assert_eq!(
        rig.channel.export_status(&expired, "export:inc:1"),
        Err(ChannelError::Other("credential-expired".to_owned()))
    );
    // A credential minted for another object prefix lands nothing under this one.
    let mut moved = fresh_rig(manifold(true));
    moved.auth.object_prefix = "other-bkt/cold/".to_owned();
    let answer = moved
        .channel
        .export(&moved.auth, "a1", &request(&moved, 1))
        .unwrap();
    assert_eq!(answer.status, ReceiptStatus::Refused);
    assert!(answer
        .refused
        .iter()
        .any(|entry| entry.name == "credential-out-of-scope"));
    assert!(answer.exported.is_empty());
    assert_eq!(moved.channel.puts, 0, "nothing was landed");
}

#[test]
fn the_destination_is_decided_by_kind_and_the_cold_home() {
    // A Manifold home with a client lands cold kinds off the node.
    let mut rig_m = fresh_rig(manifold(true));
    let answer = rig_m
        .channel
        .export(&rig_m.auth, "a1", &request(&rig_m, 1))
        .unwrap();
    let stores: Vec<&str> = answer
        .exported
        .iter()
        .map(|e| e.destination.store.as_str())
        .collect();
    assert_eq!(stores, ["manifold", "manifold", "manifold"]);
    assert!(answer.exported[0]
        .destination
        .locator
        .starts_with("bkt/cold/"));
    assert!(
        answer.cold_storage.contains("cold"),
        "the sentence says cold either way"
    );

    // No bucket: the objects stay on the node, and the sentence still says cold.
    let local = ChannelConfig {
        cold_home: ColdHome::Local {
            cold_root: "/cold".to_owned(),
        },
        manifold_client: false,
    };
    let mut rig_l = fresh_rig(local);
    let answer = rig_l
        .channel
        .export(&rig_l.auth, "a1", &request(&rig_l, 1))
        .unwrap();
    assert!(answer
        .exported
        .iter()
        .all(|e| e.destination.store == "local-only"));
    assert!(answer.exported.iter().all(|e| !e.destination.off_node()));
    assert!(answer.cold_storage.contains("cold"));

    // A bucket but no client that lands objects: refused by name.
    let mut rig_n = fresh_rig(manifold(false));
    let answer = rig_n
        .channel
        .export(&rig_n.auth, "a1", &request(&rig_n, 1))
        .unwrap();
    assert_eq!(answer.status, ReceiptStatus::Refused);
    assert!(names(&answer)
        .iter()
        .all(|name| name == "manifold-client-refused"));

    // An unreachable bucket: a named refusal with no destination.
    let mut rig_u = fresh_rig(manifold(true));
    rig_u.channel.bucket_unreachable = true;
    let answer = rig_u
        .channel
        .export(&rig_u.auth, "a1", &request(&rig_u, 1))
        .unwrap();
    assert!(names(&answer)
        .iter()
        .all(|name| name == "destination-unreachable"));

    // Coordination text goes to the tree, which is on the node.
    let mut rig_c = fresh_rig(manifold(true));
    rig_c
        .channel
        .create_assignment(
            "text",
            vec![DeclaredOutput {
                output_id: "note".to_owned(),
                path: "outputs/note.md".to_owned(),
                kind: OutputKind::CoordinationText,
            }],
        )
        .unwrap();
    rig_c.files.put("outputs/note.md", "sha-note", 5);
    let mut note = request(&rig_c, 1);
    note.rescue = RescueRequirement::NotRequired;
    let answer = rig_c
        .channel
        .export(&bound_to(&rig_c.auth, "text"), "text", &note)
        .unwrap();
    assert_eq!(answer.exported[0].destination.store, "tree");
    assert!(!answer.exported[0].destination.off_node());
}

#[test]
fn the_store_tag_is_read_by_exact_match_and_an_unknown_or_missing_store_fails_closed() {
    let tagged = |store: &str, locator: &str| Destination {
        store: store.to_owned(),
        locator: locator.to_owned(),
    };
    assert!(tagged("manifold", "b/p/s").off_node());
    for store in [
        "tree",
        "cold",
        "local-only",
        "",
        "Manifold",
        "manifold ",
        "manifold-ish",
    ] {
        assert!(
            !tagged(store, "manifold/looks/like/it").off_node(),
            "store {store:?}"
        );
    }
    assert_eq!(tagged("tree", "x").label(), "tree:x");
}

#[test]
fn a_deduplicated_object_lands_in_the_current_receipt_and_its_expiry_must_cover_ours() {
    let mut rig = fresh_rig(manifold(true));
    rig.channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    let again = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 2))
        .unwrap();
    assert_eq!(
        again.status,
        ReceiptStatus::Exported,
        "the same bytes land in this receipt too"
    );
    assert_eq!(again.exported.len(), 3);
    // Bytes already held under a shorter expiry refuse; a recomputed expiry would have done this.
    let mut longer = request(&rig, 3);
    longer.expires_at += 10;
    let answer = rig.channel.export(&rig.auth, "a1", &longer).unwrap();
    assert!(names(&answer)
        .iter()
        .all(|name| name == "output-expiry-shorter-than-requested"));
    assert_eq!(answer.status, ReceiptStatus::Refused);
}

#[test]
fn the_salvage_quota_is_separate_from_the_evidence_bound() {
    let mut rig = fresh_rig(manifold(true));
    let mut seed = StoreSeed::proposal();
    seed.quotas.evidence = 50; // below the evidence file and the handoff
    rig.channel
        .init_store(
            seed,
            vec![("reg".to_owned(), "reaper".to_owned())],
            &manifold(true).cold_home,
        )
        .unwrap();
    let answer = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    assert_eq!(answer.status, ReceiptStatus::Partial);
    assert!(
        answer
            .exported
            .iter()
            .any(|e| e.kind == OutputKind::RescueBundle),
        "the bundle still lands"
    );
    assert_eq!(names(&answer), ["quota-exceeded"]);
}

#[test]
fn the_listing_is_one_snapshot_in_journal_order_filtered_by_prefix() {
    let mut rig = fresh_rig(manifold(true));
    rig.channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    rig.channel
        .export(&rig.auth, "a1", &request(&rig, 2))
        .unwrap();
    let mut other = request(&rig, 1);
    other.op = "export:inc2:1".to_owned();
    let neighbour = Auth {
        incarnation: "inc2".to_owned(),
        ..rig.auth.clone()
    };
    rig.channel.export(&neighbour, "a1", &other).unwrap();
    let listing = rig
        .channel
        .export_operations(&rig.auth, "a1", "export:inc:")
        .unwrap();
    let ids: Vec<&str> = listing
        .operations
        .iter()
        .map(|op| op.operation_id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["export:inc:1", "export:inc:2"],
        "the closing colon keeps inc2 out"
    );
    assert!(listing
        .operations
        .iter()
        .all(|op| op.assignment_id.as_deref() == Some("a1")));
    assert_eq!(listing.op_prefix, "export:inc:");
    assert!(matches!(
        rig.channel
            .export_operations(&bound_to(&rig.auth, "nope"), "nope", "export:inc:"),
        Err(ChannelError::UnknownAssignment(_))
    ));
}

#[test]
fn status_rereads_destinations_and_an_unseen_id_reads_refused_with_nothing_held() {
    let mut rig = fresh_rig(manifold(true));
    let receipt = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    let held = rig
        .channel
        .export_status(&rig.auth, "export:inc:1")
        .unwrap();
    assert_eq!(held.status, ReceiptStatus::Exported);
    assert!(held.teardown_allowed && held.remaining.is_empty());
    // A prune removes one object: the same operation now reads partial.
    rig.channel.prune(&receipt.exported[0].destination.locator);
    let after = rig
        .channel
        .export_status(&rig.auth, "export:inc:1")
        .unwrap();
    assert_eq!(after.status, ReceiptStatus::Partial);
    assert_eq!(after.exported.len(), 2);
    assert_eq!(
        after.remaining[0].output_id.as_deref(),
        Some(receipt.exported[0].output_id.as_str())
    );
    // A transient read failure at listing time only ever under-reports.
    let mut flaky = fresh_rig(manifold(true));
    let first = flaky
        .channel
        .export(&flaky.auth, "a1", &request(&flaky, 1))
        .unwrap();
    flaky
        .channel
        .unreadable
        .insert(first.exported[1].destination.locator.clone());
    let report = flaky
        .channel
        .export_status(&flaky.auth, "export:inc:1")
        .unwrap();
    assert_eq!(report.exported.len(), 2);
    assert_eq!(report.remaining.len(), 1);
    flaky.channel.unreadable.clear();
    assert_eq!(
        flaky
            .channel
            .export_status(&flaky.auth, "export:inc:1")
            .unwrap()
            .status,
        ReceiptStatus::Exported
    );

    let unseen = rig
        .channel
        .export_status(&rig.auth, "export:inc:99")
        .unwrap();
    assert_eq!(unseen.status, ReceiptStatus::Refused);
    assert!(
        unseen.exported.is_empty() && unseen.remaining.is_empty() && unseen.assignment_id.is_none()
    );
}

#[test]
fn an_accepted_empty_rescue_counts_in_the_listing_without_a_bundle() {
    let mut rig = fresh_rig(manifold(true));
    rig.files.remove("outputs/rescue.bundle");
    let mut proof = request(&rig, 1);
    proof.empty_rescue = Some(clean_proof(&rig));
    rig.channel.export(&rig.auth, "a1", &proof).unwrap();
    let report = rig
        .channel
        .export_status(&rig.auth, "export:inc:1")
        .unwrap();
    assert_eq!(report.status, ReceiptStatus::Exported);
    assert!(report.empty_rescue.is_some() && report.remaining.is_empty());
}

#[test]
fn the_unknown_assignment_text_is_pinned_as_a_template_matched_with_the_assignment_id() {
    assert_eq!(UNKNOWN_BEFORE, "no assignment ");
    assert_eq!(UNKNOWN_AFTER, " in this store;");
    let text = unknown_assignment_text("lane-7");
    assert!(is_unknown_assignment(&text, "lane-7"));
    assert!(
        !is_unknown_assignment(&text, "lane-8"),
        "the id sits between the halves"
    );
    assert!(!is_unknown_assignment("something else entirely", "lane-7"));
    let mut rig = fresh_rig(manifold(true));
    let Err(ChannelError::UnknownAssignment(message)) =
        rig.channel
            .export(&bound_to(&rig.auth, "nope"), "nope", &request(&rig, 1))
    else {
        panic!("an unknown assignment is an error, not a receipt");
    };
    assert!(is_unknown_assignment(&message, "nope"));
    rig.channel.lose_store();
    assert!(matches!(
        rig.channel
            .export_operations(&rig.auth, "a1", "export:inc:"),
        Err(ChannelError::UnknownAssignment(_))
    ));
}

#[test]
fn an_expired_credential_and_an_unauthorized_actor_are_errors_and_frame_nothing() {
    let mut rig = fresh_rig(manifold(true));
    let expired = Auth {
        expires: rig.clock.now(),
        ..rig.auth.clone()
    };
    assert_eq!(
        rig.channel.export(&expired, "a1", &request(&rig, 1)),
        Err(ChannelError::Other("credential-expired".to_owned()))
    );
    let mut stranger = request(&rig, 1);
    stranger.actor.lane = "somebody-else".to_owned();
    assert_eq!(
        rig.channel.export(&rig.auth, "a1", &stranger),
        Err(ChannelError::Other("actor-not-authorized".to_owned()))
    );
    assert!(!rig.channel.framed("export:inc:1"));
    // The store's coordinator list holds registry and lane; a different digest is still the actor.
    let mut redigested = request(&rig, 1);
    redigested.actor.generation_digest = "digest-9".to_owned();
    assert!(rig.channel.export(&rig.auth, "a1", &redigested).is_ok());
}

#[test]
fn the_door_may_frame_an_operation_and_then_fail() {
    let mut rig = fresh_rig(manifold(true));
    rig.channel.fail_after_framing = Some("store-write-failed".to_owned());
    assert!(rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .is_err());
    assert!(
        rig.channel.framed("export:inc:1"),
        "the id is spent although no receipt came back"
    );
    rig.channel.fail_after_framing = None;
    let again = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    assert_eq!(names(&again), [SPENT_NAME]);
}

#[test]
fn the_store_seed_is_refused_for_another_cold_home_and_the_digest_follows_the_configuration() {
    let config = manifold(true);
    let mut rig = fresh_rig(config.clone());
    let other = ColdHome::Manifold {
        bucket: "other".to_owned(),
        prefix: "cold".to_owned(),
    };
    assert!(rig
        .channel
        .init_store(
            StoreSeed::proposal(),
            vec![("reg".to_owned(), "reaper".to_owned())],
            &other
        )
        .is_err());
    assert_eq!(config.digest(), manifold(true).digest());
    assert_ne!(config.digest(), manifold(false).digest());
    assert_eq!(rig.channel.read_assignment("a1").unwrap(), declared());
    assert!(rig.channel.read_assignment("zzz").is_none());
}

#[test]
fn the_door_collects_the_declared_outputs_and_the_request_carries_none() {
    let mut rig = fresh_rig(manifold(true));
    let answer = rig
        .channel
        .export(&rig.auth, "a1", &request(&rig, 1))
        .unwrap();
    let ids: Vec<&str> = answer
        .exported
        .iter()
        .map(|e| e.output_id.as_str())
        .collect();
    assert_eq!(ids, ["evidence", "handoff", "rescue"]);
    assert!(answer
        .exported
        .iter()
        .all(|e| e.owner == "lane-owner" && e.commit == "c0ffee"));
    assert!(answer.exported.iter().all(|e| e.expires_at == 5_000_000));
    assert_eq!(answer.deadline, Some(request(&rig, 1).deadline()));
}

#[test]
fn a_credential_frames_and_lists_only_its_own_incarnations_operations_and_spends_its_own_quota() {
    let mut rig = fresh_rig(manifold(true));
    let mut other = request(&rig, 1);
    other.op = "export:inc2:1".to_owned();
    assert_eq!(
        rig.channel.export(&rig.auth, "a1", &other),
        Err(ChannelError::Other("credential-out-of-scope".to_owned())),
        "another incarnation's id is not this credential's to frame"
    );
    assert!(!rig.channel.framed("export:inc2:1"));
    assert!(matches!(
        rig.channel.export_operations(&rig.auth, "a1", "export:inc2:"),
        Err(ChannelError::Other(text)) if text == "credential-out-of-scope"
    ));
    let expired = Auth {
        expires: rig.clock.now(),
        ..rig.auth.clone()
    };
    assert_eq!(
        rig.channel.export_operations(&expired, "a1", "export:inc:"),
        Err(ChannelError::Other("credential-expired".to_owned())),
        "listing is a read the credential makes: an expired one cannot"
    );
    // The quota one incarnation spends is its own: with room for exactly one export's worth,
    // a second incarnation under the same assignment still gets its own.
    let mut tight = fresh_rig(manifold(true));
    tight.channel.quota_override = Some(120);
    let first = tight
        .channel
        .export(&tight.auth, "a1", &request(&tight, 1))
        .unwrap();
    assert_eq!(first.status, ReceiptStatus::Exported);
    let neighbour = Auth {
        incarnation: "inc2".to_owned(),
        ..tight.auth.clone()
    };
    // New bytes for the neighbour to land (an object already held is not charged again).
    tight.files.put("outputs/ev.txt", "sha-ev-2", 100);
    let mut theirs = request(&tight, 1);
    theirs.op = "export:inc2:1".to_owned();
    let second = tight.channel.export(&neighbour, "a1", &theirs).unwrap();
    assert_eq!(
        second.status,
        ReceiptStatus::Exported,
        "{:?}",
        second.refused
    );
}
