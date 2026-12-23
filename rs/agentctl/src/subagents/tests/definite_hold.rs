//! #2874 MUST (d): a token-matched rename carries its queued prompts; while the recipient's
//! generation is unsure (a rename left incomplete), a queued prompt is HELD: never typed, its
//! receipt says held and why, and the watcher's probe names it to tell the sender. The registry,
//! the queue and the pane are this fixture's own; the rename is cut by the existing crash
//! injection, never by a clock.
use super::*;
use crate::agent_watch::{Probe, SenderStateKind};

const FROM_BYSTANDER: &str = "[from bystander via agentctl · reply: agentctl send bystander]\n\
                              a prompt the bystander queued for the worker";

fn runs(fixture: &Fixture) -> Vec<String> {
    fixture.client.runs.lock().unwrap().clone()
}

fn quick() -> DrainOptions {
    DrainOptions {
        ready_timeout: Duration::ZERO,
        ..DrainOptions::default()
    }
}

#[test]
fn a_prompt_queued_while_a_rename_is_incomplete_is_held_untyped_then_carried() {
    let fixture = Fixture::new();
    fixture.start(None);
    let queued = fixture
        .manager()
        .queue_identified("worker", FROM_BYSTANDER, None, None, Some("held-1"))
        .unwrap();
    assert_eq!(queued.pending, ["held-1"]);
    let typed_before = runs(&fixture).len();
    // The rename is cut between its journal and its directory move: which name the generation
    // answers to is unsure until it is rerun.
    FAIL_RENAME_DIRECTORY_MOVE.with(|fail_once| fail_once.set(true));
    fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("injected crash");

    // Held: the receipt says so and why, and tells the sender not to resend.
    let (receipt, code) = fixture.manager().receipt("worker", "held-1").unwrap();
    assert_eq!(code, agent::RECEIPT_IN_TRANSIT, "{receipt}");
    assert_eq!(receipt["state"], "held", "{receipt}");
    let reason = receipt["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("rename of 'worker' to 'reviewer' is incomplete"),
        "{receipt}"
    );
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("no"),
        "{receipt}"
    );
    // Never typed while held: a drain refuses before it types anything.
    fixture
        .manager()
        .drain("worker", quick())
        .expect_err("held while the rename is incomplete");
    assert_eq!(runs(&fixture).len(), typed_before, "nothing typed");
    // The watcher's probe reads the hold from the real queue and names the sender.
    let registry = fixture.root.join("registry");
    // The fake keeps no snapshot or pass deadline, so it is both clients.
    let mut probe = crate::agent_watch::ManagedProbe::new(
        &fixture.client,
        &fixture.client,
        &registry,
        "coordinator",
    );
    let states = probe.sender_states().expect("queues read");
    let held = states
        .iter()
        .find(|state| state.id == "held-1")
        .expect("the held prompt is listed");
    assert_eq!(held.sender, "bystander");
    assert!(
        matches!(&held.kind, SenderStateKind::Held(reason) if reason.contains("incomplete")),
        "{:?}",
        held.kind
    );

    // Once the rename completes the same generation carries the prompt under its new name.
    fixture.manager().rename("worker", "reviewer").unwrap();
    let delivered = fixture.manager().drain("reviewer", quick()).unwrap();
    assert_eq!(delivered.delivered, ["held-1"], "{delivered:?}");
    let (receipt, code) = fixture.manager().receipt("reviewer", "held-1").unwrap();
    assert_eq!(code, 0, "{receipt}");
    assert_eq!(receipt["state"], "delivered", "{receipt}");
}

#[test]
fn a_token_matched_rename_carries_a_queued_prompt_and_the_old_name_reaches_the_same_agent() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .manager()
        .queue_identified("worker", FROM_BYSTANDER, None, None, Some("carried-1"))
        .unwrap();
    fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    // Not held: the rename is complete and the token matches.
    let (receipt, _) = fixture.manager().receipt("worker", "carried-1").unwrap();
    assert_eq!(receipt["state"], "pending", "{receipt}");
    assert_eq!(receipt["agent"], "reviewer", "{receipt}");
    let delivered = fixture.manager().drain("worker", quick()).unwrap();
    assert_eq!(delivered.delivered, ["carried-1"], "{delivered:?}");
    assert!(runs(&fixture)
        .last()
        .is_some_and(|typed| typed.contains("a prompt the bystander queued for the worker")));
}

#[test]
fn a_journal_held_barrier_and_an_archived_hold_keep_honest_wording() {
    // Owner 358 review: a barrier is exempt from the pending bound,
    // so its journal hold must not promise that ending, and an
    // archived held copy must not keep the live drain's promise.
    let fixture = Fixture::new();
    fixture.start(None);
    let queue = fixture.manager().queue("worker").unwrap();
    agent_queue::queue::prepare(&queue).unwrap();
    let item = |id: &str, text: &str, order: Value| {
        let mut document = json!({
            "id": id, "text": text, "queued_at": 1_700_000_000.0,
            "delivery_attempts": 0,
        });
        if !order.is_null() {
            document["delivery_order"] = order;
        }
        agent::atomic_json(&queue.join("inbox").join(format!("{id}.json")), &document).unwrap();
    };
    item("old-1", "carried work", Value::Null);
    item(
        "teach-1",
        "the teaching",
        json!({"kind": "barrier", "sequence": 0}),
    );
    FAIL_RENAME_DIRECTORY_MOVE.with(|fail_once| fail_once.set(true));
    fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("injected crash");
    let (barrier, _) = fixture.manager().receipt("worker", "teach-1").unwrap();
    assert_eq!(barrier["state"], "held", "{barrier}");
    assert!(
        barrier["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("incomplete"),
        "{barrier}"
    );
    assert_eq!(
        barrier["resend"],
        "no: it is held untyped until that completes, and the pending bound won't \
         set it aside; a drain then delivers it under its delivery order",
        "{barrier}"
    );
    // Ordinary work the barrier holds is exempt too: the journal
    // hold used to promise it the pending bound anyway, beside the
    // null deadline the queue reader had already given it.
    let (ordinary, _) = fixture.manager().receipt("worker", "old-1").unwrap();
    assert_eq!(ordinary["deadline"], Value::Null, "{ordinary}");
    assert_eq!(
        ordinary["resend"],
        "no: it is held untyped until that completes, and the pending bound won't \
         set it aside; a drain then delivers it under its delivery order",
        "{ordinary}"
    );

    // Work a barrier has held keeps the exemption on the item after
    // the barrier settles, so the journal sentence mustn't bring the
    // pending bound back for it either.
    fs::remove_file(queue.join("inbox/teach-1.json")).unwrap();
    let old = queue.join("inbox/old-1.json");
    let mut document = agent_queue::queue::load_message(&old).unwrap();
    document.insert(
        agent_queue::queue::DELIVERY_ORDER_HELD_AT.to_owned(),
        json!(1_700_000_100.0),
    );
    agent::atomic_json(&old, &Value::Object(document)).unwrap();
    let (stamped, _) = fixture.manager().receipt("worker", "old-1").unwrap();
    assert_eq!(stamped["deadline"], Value::Null, "{stamped}");
    assert_eq!(
        stamped["resend"],
        "no: it is held untyped until that completes, and the pending bound won't \
         set it aside; a drain then delivers it",
        "{stamped}"
    );
    item(
        "teach-1",
        "the teaching",
        json!({"kind": "barrier", "sequence": 0}),
    );

    // Finish the rename, then archive the generation as a stop
    // would leave it: the archived reader judges the queue alone.
    fixture.manager().rename("worker", "reviewer").unwrap();
    let registry = fixture.root.join("registry");
    fs::create_dir_all(registry.join("archive")).unwrap();
    fs::rename(
        registry.join("agents/reviewer"),
        registry.join("archive/reviewer-1"),
    )
    .unwrap();
    let (archived, code) = fixture.manager().receipt("reviewer", "old-1").unwrap();
    assert_eq!(code, agent::RECEIPT_IN_TRANSIT, "{archived}");
    assert_eq!(archived["state"], "held", "{archived}");
    assert_eq!(archived["archived"], true, "{archived}");
    assert!(
        archived["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("held by delivery order"),
        "{archived}"
    );
    assert_eq!(
        archived["resend"],
        "yes, if still wanted: the recipient was archived while a delivery order \
         held this copy, so no live drain will settle that order or type it",
        "{archived}"
    );
}

#[test]
fn an_archived_receipt_offers_no_cancel_recheck_or_deadline() {
    // The Python edition pins these same words. Only pending and held
    // advice used to be rewritten, so a filed barrier in an archived
    // queue still offered the cancel verb and a same-id recheck
    // against an agent that no longer exists, and an in-flight copy
    // claimed a drain was typing it now.
    let fixture = Fixture::new();
    fixture.start(None);
    let registry = fixture.root.join("registry");
    fs::create_dir_all(registry.join("archive")).unwrap();
    fs::rename(
        registry.join("agents/worker"),
        registry.join("archive/worker-1"),
    )
    .unwrap();
    let queue = registry.join("archive/worker-1/queue");
    let put = |lane: &str, id: &str, extra: Value| {
        fs::create_dir_all(queue.join(lane)).unwrap();
        let mut document = json!({
            "id": id, "text": "work", "queued_at": 1_700_000_000.0,
        });
        for (key, value) in extra.as_object().unwrap() {
            document[key] = value.clone();
        }
        agent::atomic_json(&queue.join(lane).join(format!("{id}.json")), &document).unwrap();
    };
    put(
        "inbox",
        "plain-1",
        json!({"not_after": 1_800_000_000_000u64}),
    );
    let (pending, _) = fixture.manager().receipt("worker", "plain-1").unwrap();
    assert_eq!(pending["state"], "pending", "{pending}");
    assert_eq!(pending["deadline"], Value::Null, "{pending}");
    put(
        "inflight",
        "barrier-1",
        json!({"delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    put("inflight", "typing-1", json!({}));
    put(
        "failed",
        "teach-1",
        json!({"delivery_order": {"kind": "barrier", "sequence": 0},
               "delivery_error": "possibly submitted", "reached_target": "unproven"}),
    );
    put(
        "failed",
        "never-1",
        json!({"delivery_error": "blocked", "reached_target": "proven_not"}),
    );
    put(
        "failed",
        "there-1",
        json!({"delivery_error": "misroute", "reached_target": "proven"}),
    );
    put("failed", "bare-1", json!({"delivery_error": "old filing"}));
    put(
        "cancelled",
        "aside-1",
        json!({"cancel_reason": "expired", "cancel_detail": "too old"}),
    );
    for id in ["barrier-1", "typing-1"] {
        let (receipt, code) = fixture.manager().receipt("worker", id).unwrap();
        assert_eq!(code, agent::RECEIPT_IN_TRANSIT, "{receipt}");
        assert_eq!(receipt["deadline"], Value::Null, "{receipt}");
        assert_eq!(
            receipt["resend"],
            "not yet: the recipient was archived while this copy was in \
             flight, so no live drain will settle it and whether it typed \
             is unknown; inspect the archived record before sending it again",
            "{receipt}"
        );
    }
    let (failed, code) = fixture.manager().receipt("worker", "teach-1").unwrap();
    assert_eq!(code, agent::RECEIPT_FAILED, "{failed}");
    assert_eq!(
        failed["resend"],
        "not yet: whether it reached the target pane is unproven, and the \
         recipient was archived, so no cancel or same-id recheck can run \
         against it; inspect the archived record before sending it again",
        "{failed}"
    );
    let resend = |id: &str| fixture.manager().receipt("worker", id).unwrap().0["resend"].clone();
    assert_eq!(
        resend("never-1"),
        "yes, if still wanted, to a live agent: it never reached the target \
         pane, and the recipient was archived, so there's no queue left to \
         cancel or recheck against"
    );
    assert_eq!(
        resend("there-1"),
        "no: it reached the target pane before the recipient was archived, \
         so sending it again would duplicate it"
    );
    assert_eq!(
        resend("bare-1"),
        "not yet: this filing records no reach verdict, and the recipient \
         was archived, so no cancel or same-id recheck can run against it; \
         inspect the archived record before sending it again"
    );
    assert_eq!(
        resend("aside-1"),
        "yes, if still wanted, to a live agent: the recipient was archived \
         and this copy was set aside untyped"
    );
}
