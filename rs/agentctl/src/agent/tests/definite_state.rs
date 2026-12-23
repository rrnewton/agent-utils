//! #2874 agentctl-send-pending-no-recipient and #2875 agentctl-misroute-quarantine-busy-target:
//! every delivery ends in a definite state. A send's deadline never cuts a prompt it is typing,
//! a confirmed delivery records the pane it reached, and a delivery filed failed records whether
//! its text reached the target pane, decided from what the delivery itself observed. Fake panes
//! and fake clocks only: time moves when the delivery polls, never by a sleep.

use super::*;

/// A runtime on a fake clock that a signal cuts as soon as Herdr confirms the paste: the moment
/// a stop or a sender's tool timeout lands between the paste and its verification.
#[derive(Default)]
struct CutAfterPaste {
    clock: FakeRuntime,
    cut: AtomicBool,
}

impl AgentRuntime for CutAfterPaste {
    fn monotonic(&self) -> Duration {
        self.clock.monotonic()
    }
    fn sleep(&self, duration: Duration) {
        self.clock.sleep(duration);
    }
    fn cancelled(&self) -> bool {
        self.cut.load(AtomicOrdering::SeqCst)
    }
    fn note_input_written(&self, kind: &str) {
        if kind == INPUT_PASTE {
            self.cut.store(true, AtomicOrdering::SeqCst);
        }
    }
}

fn quick() -> DrainOptions {
    DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_millis(50),
        ..DrainOptions::default()
    }
}

#[test]
fn a_send_deadline_reached_while_typing_does_not_cut_the_prompt() {
    // The deadline is one millisecond on a fake clock that only the delivery's own polls move:
    // it passes after the paste, while the submission is being verified, and nowhere else. The
    // deadline ends a send's waits, but the prompt it is typing is typed to its end; cut there,
    // it was filed possibly submitted and never retried.
    let directory = TestDirectory::new("deadline-while-typing");
    let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
        .on_pane("w1:p-2874-deadline");
    let runtime = FakeRuntime::default();
    let outcome = send_identified_with_runtime(
        &fake,
        &target_for("w1:p-2874-deadline"),
        directory.path(),
        "finish typing this prompt",
        DrainOptions {
            deadline: Some(Duration::from_millis(1)),
            ..DrainOptions::default()
        },
        &runtime,
        Some("deadline-typing-1"),
    );
    assert!(
        runtime.monotonic() >= Duration::from_millis(1),
        "the deadline passed during the send"
    );
    let result = outcome.expect("typed to its end");
    assert_eq!(result.delivered, ["deadline-typing-1"], "{result:?}");
    assert!(
        !directory
            .path()
            .join("failed/deadline-typing-1.json")
            .exists(),
        "never filed possibly submitted"
    );
    assert_eq!(
        fake.screen.as_ref().unwrap().state().submitted,
        ["finish typing this prompt"]
    );
}

#[test]
fn a_confirmed_delivery_records_the_pane_it_reached() {
    let directory = TestDirectory::new("delivered-pane");
    enqueue(directory.path(), "deliver me", Some("delivered-pane-1")).unwrap();
    let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
        .on_pane("w1:p-2874-delivered");
    let result = drain_with_runtime(
        &fake,
        &target_for("w1:p-2874-delivered"),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.delivered, ["delivered-pane-1"], "{result:?}");
    let record =
        read_private_json(&directory.path().join("processed/delivered-pane-1.json")).unwrap();
    assert_eq!(record["delivery_pane"], "w1:p-2874-delivered", "{record}");
    let (receipt, code) = receipt(directory.path(), "delivered-pane-1").unwrap();
    assert_eq!(code, 0, "{receipt}");
    assert_eq!(receipt["state"], "delivered", "{receipt}");
    assert_eq!(receipt["pane"], "w1:p-2874-delivered", "{receipt}");
}

#[test]
fn a_delivery_cut_after_its_paste_is_filed_as_having_reached_the_pane() {
    // The cut lands right after Herdr confirmed the paste. The prompt is filed possibly
    // submitted, never retried, and the filing says its text is in the target pane, so its
    // sender must not send it again.
    let directory = TestDirectory::new("cut-after-paste");
    enqueue(directory.path(), "pasted and then cut", Some("cut-after-1")).unwrap();
    let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
        .on_pane("w1:p-2874-cut");
    let runtime = CutAfterPaste::default();
    let result = drain_with_runtime(
        &fake,
        &target_for("w1:p-2874-cut"),
        directory.path(),
        quick(),
        &runtime,
    )
    .unwrap();
    assert_eq!(result.quarantined, ["cut-after-1"], "{result:?}");
    let record = read_private_json(&directory.path().join("failed/cut-after-1.json")).unwrap();
    assert_eq!(record["reached_pane"], "yes", "{record}");
    let evidence = record["reached_pane_evidence"].as_str().unwrap_or_default();
    assert!(evidence.contains("w1:p-2874-cut"), "{evidence}");
    assert_eq!(record["delivery_pane"], "w1:p-2874-cut", "{record}");
    let (receipt, code) = receipt(directory.path(), "cut-after-1").unwrap();
    assert_eq!(code, RECEIPT_FAILED, "{receipt}");
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("no"),
        "{receipt}"
    );
}

/// [`reached_pane`] against a fake Claude Code pane whose composer holds `composer`.
fn reach(composer: Option<&str>, written: &[&str], typing_began: bool, misroute: bool) -> Reach {
    let screen = crate::submission::fake::FakeScreen::new("claude", false);
    if let Some(text) = composer {
        screen.leave_draft(text);
    }
    let fake = FakeAgent::with_screen(screen).on_pane("w1:p-2874-reach");
    // Herdr reports the harness the pane draws.
    let mut info = fake.pane_info("w1:p-2874-reach").unwrap();
    info.agent = Some("claude".to_owned());
    let mut stamps = Map::new();
    for field in written {
        stamps.insert((*field).to_owned(), json!(1.0));
    }
    reached_pane(
        &fake,
        &info,
        "the prompt being delivered here",
        &DeliveryEvidence {
            written: &stamps,
            typing_began,
            baseline: None,
        },
        "cannot invoke Herdr: control command was cancelled",
        misroute,
        false,
    )
}

#[test]
fn a_prompt_left_in_the_target_composer_reached_the_pane() {
    let answer = reach(Some("the prompt being delivered here"), &[], true, false);
    assert!(answer.reached(), "{answer:?}");
    assert!(answer.evidence.contains("unsubmitted"), "{answer:?}");
}

#[test]
fn a_paste_herdr_confirmed_reached_the_pane() {
    let answer = reach(None, &["paste_written_at", "key_sent_at"], true, false);
    assert!(answer.reached(), "{answer:?}");
    assert!(answer.evidence.contains("paste and a key"), "{answer:?}");
    let native = reach(None, &["prompt_written_at"], true, false);
    assert!(native.reached(), "{native:?}");
}

#[test]
fn a_repeat_of_text_already_above_the_composer_is_not_proved_taken() {
    // #2874/#2875 differential parity: the screen transcript-region proof is
    // baseline-aware. The same prompt text an earlier send left above the
    // composer does not prove a second delivery whose submission was cut;
    // only a copy beyond the pre-typing baseline proves it taken, and staged
    // composer text never counts.
    let screen = crate::submission::fake::FakeScreen::new("claude", false);
    screen
        .state()
        .transcript
        .push("❯ the prompt being delivered here".to_owned());
    let fake = FakeAgent::with_screen(screen).on_pane("w1:p-2874-repeat");
    let mut info = fake.pane_info("w1:p-2874-repeat").unwrap();
    info.agent = Some("claude".to_owned());
    let baseline = TranscriptBaseline {
        visible: Some(1),
        scrollback: None,
    };
    let document = json!({
        "text": "the prompt being delivered here",
        "possibly_submitted": true,
        "typing_began": true,
        "inflight_at": 1.0,
        "transcript_baseline": {"visible": 1, "scrollback": null},
    });
    let document = document.as_object().unwrap();
    assert_eq!(
        delivery_proof(
            &fake,
            &info,
            "the prompt being delivered here",
            document,
            &FakeRuntime::default(),
            false,
        ),
        None,
        "the earlier copy vouched for this delivery"
    );
    let answer = reached_pane(
        &fake,
        &info,
        "the prompt being delivered here",
        &DeliveryEvidence {
            written: &Map::new(),
            typing_began: true,
            baseline: Some(&baseline),
        },
        "transport lost after write",
        false,
        false,
    );
    assert_eq!(
        answer.verdict,
        agent_queue::queue::ReachedTarget::ProvenNot,
        "{answer:?}"
    );
    // A second copy above the composer is this delivery, taken.
    fake.screen
        .as_ref()
        .unwrap()
        .state()
        .transcript
        .push("❯ the prompt being delivered here".to_owned());
    let proof = delivery_proof(
        &fake,
        &info,
        "the prompt being delivered here",
        document,
        &FakeRuntime::default(),
        false,
    )
    .expect("the new copy proves the delivery taken");
    assert!(
        proof.contains("shows the prompt above its composer, taken"),
        "{proof}"
    );
}

#[test]
fn a_paste_cut_before_herdr_confirmed_it_never_reached_the_pane() {
    // Typing began, Herdr confirmed no write, and the composer does not hold the prompt: the
    // write was cut before it landed, and no submission key can have followed it.
    let answer = reach(None, &[], true, false);
    assert!(!answer.reached(), "{answer:?}");
    assert!(
        answer.evidence.contains("cut before it landed"),
        "{answer:?}"
    );
    let untyped = reach(None, &[], false, false);
    assert!(!untyped.reached(), "{untyped:?}");
    assert!(
        untyped.evidence.contains("nothing was typed"),
        "{untyped:?}"
    );
}

#[test]
fn a_probable_misroute_never_reached_the_target() {
    // Even with the paste confirmed: it went to another program.
    let answer = reach(None, &["paste_written_at"], true, true);
    assert!(!answer.reached(), "{answer:?}");
}

/// Rewrite the queued item `id` in `root` so it was queued `seconds_ago` before `now`: the
/// pending bound's test reading, carried by the item itself, never waited for.
fn age_item(root: &Path, id: &str, now_seconds: f64, seconds_ago: f64) {
    let path = root.join("inbox").join(format!("{id}.json"));
    let mut document = read_private_json(&path).unwrap();
    document["queued_at"] = json!(now_seconds - seconds_ago);
    atomic_json(&path, &document).unwrap();
}

#[test]
fn a_prompt_past_the_pending_bound_is_set_aside_untyped_and_a_fresh_one_waits() {
    // #2874 MUST (b): the bound is a named setting the managed paths pass; here the test
    // injects it (one hour) and the items carry their own queued_at, so nothing waits. The pane
    // is working and nothing is typed: the old prompt ends set aside as expired, the fresh one
    // stays pending, and a prompt an earlier pass typed (stranded) is never set aside this way.
    let directory = TestDirectory::new("pending-bound");
    let root = directory.path();
    enqueue(root, "waited too long", Some("old-1")).unwrap();
    enqueue(root, "just queued", Some("new-1")).unwrap();
    enqueue(root, "typed by an earlier pass", Some("stranded-1")).unwrap();
    let now = unix_seconds();
    age_item(root, "old-1", now, 7_200.0);
    age_item(root, "stranded-1", now, 7_200.0);
    let stranded = root.join("inbox/stranded-1.json");
    let mut document = read_private_json(&stranded).unwrap();
    document["stranded_at"] = json!(now - 7_000.0);
    document["typed_as"] = json!("typed by an earlier pass");
    atomic_json(&stranded, &document).unwrap();
    let fake = FakeAgent::with_pane(&["working"], "w1:p-2874-bound");
    let result = drain_with_runtime(
        &fake,
        &target_for("w1:p-2874-bound"),
        root,
        DrainOptions {
            pending_expiry: Some(Duration::from_secs(3_600)),
            ..quick()
        },
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.cancelled, ["old-1"], "{result:?}");
    assert!(fake.runs().is_empty(), "nothing typed");
    let record = read_private_json(&root.join("cancelled/old-1.json")).unwrap();
    assert_eq!(record["cancel_reason"], "expired", "{record}");
    assert!(
        record["cancel_detail"]
            .as_str()
            .unwrap_or_default()
            .starts_with("pending_expiry:"),
        "{record}"
    );
    assert!(root.join("inbox/new-1.json").exists());
    assert!(root.join("inbox/stranded-1.json").exists());
    let (receipt, code) = receipt(root, "old-1").unwrap();
    assert_eq!(code, RECEIPT_SET_ASIDE, "{receipt}");
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("yes"),
        "never typed, so resending is safe: {receipt}"
    );
}

#[test]
fn the_pending_bound_sets_aside_a_queue_no_drain_can_type() {
    // A held or blocked agent's queue is never drained, so the watcher sets its expired prompts
    // aside directly, under the queue's delivery lock, with the clock reading it is given.
    let directory = TestDirectory::new("pending-bound-held");
    let root = directory.path();
    enqueue(root, "held too long", Some("held-1")).unwrap();
    let now = unix_seconds();
    age_item(root, "held-1", now, 30.0);
    let none = expire_pending(root, Duration::from_secs(60), (now * 1000.0) as u64).unwrap();
    assert!(none.is_empty(), "not yet past the bound: {none:?}");
    let later = ((now + 31.0) * 1000.0) as u64;
    let expired = expire_pending(root, Duration::from_secs(60), later).unwrap();
    assert_eq!(expired, ["held-1"]);
    assert!(root.join("cancelled/held-1.json").exists());
}

#[test]
fn a_pending_send_still_queued_is_not_safe_to_retry() {
    // #2874 MUST (c): the drain left the prompt in its queue, so a resend under a new id would
    // deliver it twice; the error says so through still_queued and resend.
    let directory = TestDirectory::new("pending-not-safe");
    let fake = FakeAgent::with_pane(&["working"], "w1:p-2874-pending");
    let error = send_with_runtime(
        &fake,
        &target_for("w1:p-2874-pending"),
        directory.path(),
        "still queued",
        DrainOptions {
            ready_timeout: Duration::ZERO,
            ..DrainOptions::default()
        },
        &FakeRuntime::default(),
    )
    .unwrap_err();
    assert_eq!(error.outcome(), Some(QueueOutcome::Pending));
    assert!(error.still_queued());
    assert!(!error.safe_to_retry());
    assert!(
        error.resend().starts_with("do not resend"),
        "{}",
        error.resend()
    );
}

#[test]
fn reader_skew_new_fields_round_trip_through_the_shared_item_schema() {
    // #2874 MUST (a), new to old: the fields this change records ride the queue item's
    // permissive extra map, which every build shares; a reader that knows none of them parses
    // the item, and one that rewrites it keeps them. The expiry set-aside uses the existing
    // `expired` cancel reason, which every build's enum already has.
    let failed = json!({
        "text": "a filed prompt", "id": "skew-1", "queued_at": 1.0,
        "possibly_submitted": true, "delivery_error": "cut",
        "reached_target": "unproven", "reached_pane": "yes",
        "reached_pane_evidence": "its composer could not be read",
        "reached_other": "w1:p9", "typing_began": true,
        "delivery_pane": "w1:p1", "paste_written_at": 2.0, "key_sent_at": 3.0,
        "prompt_written_at": 4.0,
        "recipient_agent": "reviewer", "recipient_token": "sha256:0123456789ab",
        "sender_agent": "coordinator",
        "blocked_reason": "foreign_draft", "blocked_passes": 3,
        "blocked_screen": "abc", "requeues": 1, "requeued_at": 5.0,
        "recipient_changed": true,
    });
    let item: agent_queue::schema::QueueItem = serde_json::from_value(failed.clone()).unwrap();
    assert_eq!(item.extra["reached_pane"], "yes");
    assert_eq!(item.extra["reached_target"], "unproven");
    assert_eq!(serde_json::to_value(&item).unwrap(), failed);
    // An old-shape reader of this record sees reached_pane "yes" — the conservative
    // mapping — while a new reader reads the three-state verdict.
    let document = failed.as_object().unwrap();
    assert_eq!(
        agent_queue::queue::ReachedTarget::from_document(document),
        Some(agent_queue::queue::ReachedTarget::Unproven)
    );
    assert_eq!(
        agent_queue::queue::ReachedTarget::Unproven.legacy_pane_value(),
        "yes"
    );
    let expired = json!({
        "text": "set aside", "id": "skew-2", "delivery_state": "cancelled",
        "cancel_reason": "expired", "cancel_detail": "pending_expiry: queued 7200 s before",
    });
    let item: agent_queue::schema::QueueItem = serde_json::from_value(expired).unwrap();
    assert_eq!(
        item.cancel_reason,
        Some(agent_queue::schema::CancelReason::Expired)
    );
}

#[test]
fn reader_skew_an_old_filing_reads_as_not_recorded() {
    // #2874 MUST (a), old to new: a filing made before drains recorded reached_pane is read by
    // the new receipt as not recorded, and its resend guidance is the same-id recheck.
    let directory = TestDirectory::new("skew-old-filing");
    let root = directory.path();
    prepare(root).unwrap();
    let failed = root.join("failed");
    fs::create_dir_all(&failed).unwrap();
    fs::set_permissions(&failed, fs::Permissions::from_mode(0o700)).unwrap();
    atomic_json(
        &failed.join("legacy-1.json"),
        &json!({"text": "filed long ago", "id": "legacy-1", "queued_at": 1.0,
                "possibly_submitted": true,
                "delivery_error": "control command was cancelled"}),
    )
    .unwrap();
    let (receipt, code) = receipt(root, "legacy-1").unwrap();
    assert_eq!(code, RECEIPT_FAILED, "{receipt}");
    assert_eq!(receipt["reached_pane"], "not recorded", "{receipt}");
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("same id, which rechecks arrival"),
        "{receipt}"
    );
}

/// A failed filing for `id` under `root`, as a drain would file it.
fn file_failed(root: &Path, id: &str, extra: Value) {
    prepare(root).unwrap();
    let failed = root.join("failed");
    fs::create_dir_all(&failed).unwrap();
    fs::set_permissions(&failed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut document = json!({
        "text": "the filed prompt text", "id": id, "queued_at": 1.0,
        "inflight_at": 1.0, "possibly_submitted": true,
        "delivery_error": "cannot invoke Herdr: control command was cancelled",
        "delivery_attempts": 1,
    });
    for (key, value) in extra.as_object().unwrap() {
        document[key] = value.clone();
    }
    atomic_json(&failed.join(format!("{id}.json")), &document).unwrap();
    failed_metadata(
        &failed.join(format!("{id}.json")),
        "possibly_submitted",
        "cannot invoke Herdr: control command was cancelled",
    )
    .unwrap();
}

/// The target binding a Claude Code fake pane answers to.
fn claude_target(pane: &str) -> Target {
    Target {
        pane_id: Some(pane.to_owned()),
        session_agent: Some("claude".to_owned()),
        session_value: Some("session-1".to_owned()),
        expected_agent: Some("claude".to_owned()),
        expected_workspace: Some("acme".to_owned()),
        expected_cwd: Some(PathBuf::from("/work/mtg")),
    }
}

/// A fake Claude Code pane on `pane` with an empty composer: Herdr reports the harness
/// the pane draws, as the reach and recheck reads rely on it.
fn claude_fake(pane: &str) -> FakeAgent {
    let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
        .on_pane(pane);
    {
        let mut state = fake.state.lock().unwrap();
        let info = state.infos.get_mut(pane).expect("fake pane");
        info.agent = Some("claude".to_owned());
        info.session_agent = Some("claude".to_owned());
    }
    fake
}

#[test]
fn an_unreadable_composer_leaves_reach_unproven_not_no() {
    // #2875: typing began, no write was confirmed, and the composer cannot be read: the
    // verdict is unproven, never "no" — "no" invited a duplicate resend.
    let screen = crate::submission::fake::FakeScreen::new("claude", false);
    screen.state().screen_override = Some("a grid with no composer at all".to_owned());
    let fake = FakeAgent::with_screen(screen).on_pane("w1:p-2875-unproven");
    let mut info = fake.pane_info("w1:p-2875-unproven").unwrap();
    info.agent = Some("claude".to_owned());
    let answer = reached_pane(
        &fake,
        &info,
        "the prompt being delivered here",
        &DeliveryEvidence {
            written: &Map::new(),
            typing_began: true,
            baseline: None,
        },
        "cannot invoke Herdr: control command was cancelled",
        false,
        false,
    );
    assert_eq!(
        answer.verdict,
        agent_queue::queue::ReachedTarget::Unproven,
        "{answer:?}"
    );
    // Persisted additively: the legacy field maps unproven to the answer old readers
    // treat as do-not-resend, and the three-state field carries the truth.
    let mut document = Map::new();
    answer.record(&mut document, "w1:p-2875-unproven");
    assert_eq!(document["reached_target"], "unproven");
    assert_eq!(document["reached_pane"], "yes");
    assert_eq!(
        agent_queue::queue::ReachedTarget::from_document(&document),
        Some(agent_queue::queue::ReachedTarget::Unproven)
    );
}

#[test]
fn transcript_proof_rescues_a_would_be_misroute_filing() {
    // #2875: the read-back calls it a probable misroute, but the target's transcript
    // proves it took the prompt: delivered, never quarantined, typed once.
    let directory = TestDirectory::new("misroute-rescue");
    let fake = claude_fake("w1:p-2875-rescue");
    {
        let mut state = fake.state.lock().unwrap();
        state.probable_misroute_submit = true;
        state.transcript_proof =
            Some("the fake transcript records the prompt as a user turn".to_owned());
    }
    let result = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2875-rescue"),
        directory.path(),
        "busy target took this",
        quick(),
        &FakeRuntime::default(),
        Some("rescue-1"),
    )
    .unwrap();
    assert_eq!(result.delivered, ["rescue-1"], "{result:?}");
    assert!(result.quarantined.is_empty(), "{result:?}");
    let record = read_private_json(&directory.path().join("processed/rescue-1.json")).unwrap();
    assert_eq!(
        record["transcript_proof"],
        "the fake transcript records the prompt as a user turn"
    );
}

#[test]
fn a_probable_misroute_without_proof_records_reached_other() {
    let directory = TestDirectory::new("misroute-other");
    let fake = claude_fake("w1:p-2875-other");
    fake.state.lock().unwrap().probable_misroute_submit = true;
    let result = drain_with_runtime(
        &fake,
        &claude_target("w1:p-2875-other"),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    let _ = result;
    enqueue(directory.path(), "went astray", Some("other-1")).unwrap();
    let result = drain_with_runtime(
        &fake,
        &claude_target("w1:p-2875-other"),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["other-1"], "{result:?}");
    let record = read_private_json(&directory.path().join("failed/other-1.json")).unwrap();
    assert_eq!(record["reached_target"], "proven_not", "{record}");
    assert_eq!(record["reached_other"], "w1:p9", "{record}");
    let (receipt, code) = receipt(directory.path(), "other-1").unwrap();
    assert_eq!(code, RECEIPT_FAILED);
    assert_eq!(receipt["reached_pane"], "no", "{receipt}");
    assert_eq!(receipt["reached_other"], "w1:p9", "{receipt}");
}

#[test]
fn a_recovered_inflight_prompt_records_reach_from_its_stamps() {
    // #2874: a delivery that died after Herdr confirmed its paste is filed reached-yes;
    // one that died with typing begun and no confirmed write is filed unproven.
    for (id, stamps, verdict, pane_answer) in [
        ("rec-yes", json!({"paste_written_at": 5.0}), "proven", "yes"),
        (
            "rec-unproven",
            json!({"paste_started_at": 5.0}),
            "unproven",
            "unproven",
        ),
    ] {
        let directory = TestDirectory::new("recover-reach");
        let root = directory.path();
        prepare(root).unwrap();
        let directories = QueueDirectories::new(root);
        let mut document = json!({
            "text": "died in flight", "id": id, "queued_at": 1.0, "inflight_at": 2.0,
            "possibly_submitted": true, "paste_tracking": true,
        });
        for (key, value) in stamps.as_object().unwrap() {
            document[key] = value.clone();
        }
        atomic_json(&directories.inflight.join(format!("{id}.json")), &document).unwrap();
        let recovered = agent_queue::queue::recover_inflight(&directories).unwrap();
        assert_eq!(recovered, [id]);
        let record = read_private_json(&directories.failed.join(format!("{id}.json"))).unwrap();
        assert_eq!(record["reached_target"], verdict, "{record}");
        let (receipt, code) = receipt(root, id).unwrap();
        assert_eq!(code, RECEIPT_FAILED);
        assert_eq!(receipt["reached_pane"], pane_answer, "{receipt}");
    }
}

#[test]
fn a_same_id_resend_of_a_delivered_prompt_answers_delivered_and_types_nothing() {
    let directory = TestDirectory::new("same-id-delivered");
    let fake = claude_fake("w1:p-2874-same-delivered");
    let runtime = FakeRuntime::default();
    let first = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-same-delivered"),
        directory.path(),
        "deliver once",
        quick(),
        &runtime,
        Some("same-1"),
    )
    .unwrap();
    assert_eq!(first.delivered, ["same-1"]);
    let again = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-same-delivered"),
        directory.path(),
        "deliver once",
        quick(),
        &runtime,
        Some("same-1"),
    )
    .unwrap();
    assert_eq!(again.delivered, ["same-1"], "{again:?}");
    assert_eq!(
        fake.screen.as_ref().unwrap().state().submitted,
        ["deliver once"],
        "typed exactly once"
    );
}

#[test]
fn a_same_id_resend_of_a_pending_prompt_drains_its_one_copy() {
    let directory = TestDirectory::new("same-id-pending");
    enqueue(directory.path(), "queued once", Some("pend-1")).unwrap();
    let fake = claude_fake("w1:p-2874-same-pending");
    let result = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-same-pending"),
        directory.path(),
        "queued once",
        quick(),
        &FakeRuntime::default(),
        Some("pend-1"),
    )
    .unwrap();
    assert_eq!(result.delivered, ["pend-1"], "{result:?}");
    assert_eq!(
        fake.screen.as_ref().unwrap().state().submitted,
        ["queued once"]
    );
}

#[test]
fn a_same_id_resend_requeues_only_on_proven_non_arrival() {
    // Proven-not: the same id goes back to pending and this send types it once.
    let directory = TestDirectory::new("same-id-requeue");
    file_failed(
        directory.path(),
        "filed-no",
        json!({"reached_target": "proven_not", "reached_pane": "no",
               "reached_pane_evidence": "nothing was typed", "typing_began": true}),
    );
    let fake = claude_fake("w1:p-2874-requeue");
    let result = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-requeue"),
        directory.path(),
        "the filed prompt text",
        quick(),
        &FakeRuntime::default(),
        Some("filed-no"),
    )
    .unwrap();
    assert_eq!(result.delivered, ["filed-no"], "{result:?}");
    assert_eq!(
        fake.screen.as_ref().unwrap().state().submitted,
        ["the filed prompt text"]
    );
    let record = read_private_json(&directory.path().join("processed/filed-no.json")).unwrap();
    assert_eq!(record["requeues"], 1, "{record}");
}

#[test]
fn a_same_id_resend_of_an_unproven_filing_types_nothing_until_proof_decides() {
    // Unproven with no arrival evidence either way: the resend answers the filing and
    // types nothing. When the transcript later proves arrival, the same resend
    // reclassifies it delivered — still typing nothing.
    let directory = TestDirectory::new("same-id-unproven");
    file_failed(
        directory.path(),
        "filed-maybe",
        json!({"reached_target": "unproven", "reached_pane": "yes",
               "reached_pane_evidence": "composer unreadable", "typing_began": true}),
    );
    let fake = claude_fake("w1:p-2874-unproven");
    // The composer cannot be read, so the recheck stays unproven.
    fake.screen.as_ref().unwrap().state().screen_override =
        Some("a grid with no composer at all".to_owned());
    let error = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-unproven"),
        directory.path(),
        "the filed prompt text",
        quick(),
        &FakeRuntime::default(),
        Some("filed-maybe"),
    )
    .unwrap_err();
    assert_eq!(
        error.outcome(),
        Some(QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(error.to_string().contains("unproven"), "{error}");
    assert!(
        fake.screen.as_ref().unwrap().state().submitted.is_empty(),
        "nothing typed"
    );
    assert!(directory.path().join("failed/filed-maybe.json").exists());
    // Later transcript proof: the same resend reclassifies, still typing nothing.
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt as a user turn".to_owned());
    let result = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-unproven"),
        directory.path(),
        "the filed prompt text",
        quick(),
        &FakeRuntime::default(),
        Some("filed-maybe"),
    )
    .unwrap();
    assert_eq!(result.delivered, ["filed-maybe"], "{result:?}");
    assert!(
        fake.screen.as_ref().unwrap().state().submitted.is_empty(),
        "still nothing typed"
    );
    let record = read_private_json(&directory.path().join("processed/filed-maybe.json")).unwrap();
    assert!(record["reclassified_at"].is_number(), "{record}");
}

#[test]
fn a_drain_reclassifies_a_filing_the_transcript_now_proves() {
    let directory = TestDirectory::new("reclassify-sweep");
    file_failed(
        directory.path(),
        "swept-1",
        json!({"reached_target": "unproven", "reached_pane": "yes", "typing_began": true}),
    );
    let fake = claude_fake("w1:p-2875-sweep");
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt as a user turn".to_owned());
    let result = drain_with_runtime(
        &fake,
        &claude_target("w1:p-2875-sweep"),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.delivered, ["swept-1"], "{result:?}");
    assert!(directory.path().join("processed/swept-1.json").exists());
    assert!(!directory.path().join("failed/swept-1.json").exists());
}

#[test]
fn enqueue_records_the_recipient_and_sender_and_the_receipt_names_the_deadline() {
    let directory = TestDirectory::new("enqueue-stamps");
    let stamps = EnqueueStamps {
        recipient_agent: Some("reviewer".to_owned()),
        recipient_token: Some("raw-token-value".to_owned()),
        sender_agent: Some("coordinator".to_owned()),
        raw_slash: None,
        pacing_tier: Some("blocker".to_owned()),
        pacing_reason: Some("gate red".to_owned()),
        pacing_owed_since: None,
        pacing_entry_count: None,
        delivery_order: None,
        no_derived_sender: false,
    };
    let enqueued = enqueue_internal(
        directory.path(),
        "stamped prompt",
        Some("stamped-1"),
        true,
        None,
        false,
        None,
        &SystemRuntime::default(),
        &stamps,
        SendKind::Ordinary,
    )
    .unwrap();
    assert_eq!(enqueued.id, "stamped-1");
    let record = read_private_json(&directory.path().join("inbox/stamped-1.json")).unwrap();
    assert_eq!(record["recipient_agent"], "reviewer", "{record}");
    assert_eq!(record["sender_agent"], "coordinator", "{record}");
    assert_eq!(record["pacing_tier"], "blocker", "{record}");
    assert_eq!(record["pacing_reason"], "gate red", "{record}");
    let marker = record["recipient_token"].as_str().unwrap_or_default();
    assert!(marker.starts_with("sha256:"), "{marker}");
    assert_eq!(marker.len(), "sha256:".len() + 12, "{marker}");
    assert!(!record.to_string().contains("raw-token-value"), "{record}");
    let (receipt, code) = receipt(directory.path(), "stamped-1").unwrap();
    assert_eq!(code, RECEIPT_IN_TRANSIT, "{receipt}");
    assert_eq!(receipt["state"], "pending", "{receipt}");
    assert_eq!(receipt["recipient_agent"], "reviewer", "{receipt}");
    assert_eq!(receipt["recipient_token"], marker, "{receipt}");
    assert_eq!(receipt["sender"], "coordinator", "{receipt}");
    let queued_at = record["queued_at"].as_f64().unwrap();
    let deadline = receipt["deadline"].as_f64().expect("a deadline");
    assert!(
        (deadline - queued_at - 21_600.0).abs() < 1.0,
        "deadline is queued_at plus the default bound: {receipt}"
    );
    assert!(
        !receipt.to_string().contains("raw-token-value"),
        "{receipt}"
    );
}

#[test]
fn a_permanently_blocked_head_files_at_the_bound_and_its_follower_delivers() {
    // #2874: a foreign draft refuses the head on every pass. After BLOCKED_PASS_BOUND
    // settled passes the head files failed reached-no; the follower then delivers.
    let directory = TestDirectory::new("blocked-head");
    enqueue(directory.path(), "blocked head", Some("head-1")).unwrap();
    enqueue(directory.path(), "waiting follower", Some("follower-1")).unwrap();
    let fake = claude_fake("w1:p-2874-blocked");
    fake.screen.as_ref().unwrap().leave_draft("a human draft");
    let runtime = FakeRuntime::default();
    for pass in 1..BLOCKED_PASS_BOUND {
        let result = drain_with_runtime(
            &fake,
            &claude_target("w1:p-2874-blocked"),
            directory.path(),
            quick(),
            &runtime,
        )
        .unwrap();
        let mut pending = result.pending.clone();
        pending.sort();
        assert_eq!(pending, ["follower-1", "head-1"], "pass {pass}: {result:?}");
        let record = read_private_json(&directory.path().join("inbox/head-1.json")).unwrap();
        assert_eq!(record["blocked_reason"], "foreign_draft", "{record}");
        assert_eq!(record["blocked_passes"], pass, "{record}");
    }
    let result = drain_with_runtime(
        &fake,
        &claude_target("w1:p-2874-blocked"),
        directory.path(),
        quick(),
        &runtime,
    )
    .unwrap();
    assert_eq!(result.quarantined, ["head-1"], "{result:?}");
    let record = read_private_json(&directory.path().join("failed/head-1.json")).unwrap();
    assert_eq!(record["reached_target"], "proven_not", "{record}");
    assert!(
        record["delivery_error"]
            .as_str()
            .unwrap_or_default()
            .contains("blocked_foreign_draft"),
        "{record}"
    );
    // The draft clears; the follower delivers on the next drain.
    fake.screen.as_ref().unwrap().state().composer.clear();
    let result = drain_with_runtime(
        &fake,
        &claude_target("w1:p-2874-blocked"),
        directory.path(),
        quick(),
        &runtime,
    )
    .unwrap();
    assert_eq!(result.delivered, ["follower-1"], "{result:?}");
}

#[test]
fn a_busy_lane_never_files_for_busyness() {
    // #2874: a working pane's passes record the busy class and count nothing, however
    // many drains run.
    let directory = TestDirectory::new("busy-lane");
    enqueue(directory.path(), "wait for idle", Some("busy-1")).unwrap();
    let fake = FakeAgent::with_pane(&["working"], "w1:p-2874-busy");
    let runtime = FakeRuntime::default();
    for _ in 0..(BLOCKED_PASS_BOUND + 2) {
        let result = drain_with_runtime(
            &fake,
            &target_for("w1:p-2874-busy"),
            directory.path(),
            quick(),
            &runtime,
        )
        .unwrap();
        assert_eq!(result.pending, ["busy-1"], "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
    }
    let record = read_private_json(&directory.path().join("inbox/busy-1.json")).unwrap();
    assert_eq!(record["blocked_reason"], "busy", "{record}");
    assert!(record.get("blocked_passes").is_none(), "{record}");
}

#[test]
fn an_enqueue_cancel_with_a_queued_copy_is_not_safe_to_retry() {
    // #2874: the deadline ends the enqueue's lock wait while a copy already queues
    // under the explicit id: still_queued reads the queue, so safe_to_retry is false.
    let directory = TestDirectory::new("enqueue-cancel-queued");
    enqueue(directory.path(), "already queued", Some("cancel-1")).unwrap();
    // Hold the delivery lock so the explicit-id enqueue waits, then give up at once.
    let held = agent_queue::queue::lock_delivery(
        directory.path(),
        agent_queue::queue::directory_identity(directory.path()).unwrap(),
        &RuntimeWaiter(&SystemRuntime::default()),
    )
    .unwrap();
    let fake = claude_fake("w1:p-2874-cancel");
    let runtime = FakeRuntime::default();
    let error = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-cancel"),
        directory.path(),
        "already queued",
        DrainOptions {
            deadline: Some(Duration::ZERO),
            ..quick()
        },
        &runtime,
        Some("cancel-1"),
    )
    .unwrap_err();
    drop(held);
    assert_eq!(error.outcome(), Some(QueueOutcome::Pending), "{error}");
    assert!(error.still_queued(), "{error}");
    assert!(!error.safe_to_retry(), "{error}");
}

#[test]
fn a_legacy_reached_pane_no_filing_reads_unproven_and_its_resend_stays_filed() {
    // #2874/#2875 G1: a filing from the binary writers carries `reached_pane: "no"`
    // with no `reached_target`; that `no` also covered unproven cases, so the receipt
    // reads unproven with same-id-recheck guidance, and a same-id resend against a
    // readable empty composer stays filed — the recheck may prove arrival, never
    // non-arrival on a legacy record, however often it runs. Transcript proof still
    // reclassifies it delivered.
    let directory = TestDirectory::new("legacy-no");
    file_failed(
        directory.path(),
        "legacy-no",
        json!({"reached_pane": "no",
               "reached_pane_evidence": "cut before Herdr confirmed it"}),
    );
    let (receipt, code) = receipt(directory.path(), "legacy-no").unwrap();
    assert_eq!(code, RECEIPT_FAILED, "{receipt}");
    assert_eq!(receipt["reached_pane"], "unproven", "{receipt}");
    assert_eq!(receipt["reached_target"], "unproven", "{receipt}");
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("same id, which rechecks arrival"),
        "{receipt}"
    );
    let fake = claude_fake("w1:p-2874-legacy-no");
    for _ in 0..2 {
        let error = send_identified_with_runtime(
            &fake,
            &claude_target("w1:p-2874-legacy-no"),
            directory.path(),
            "the filed prompt text",
            quick(),
            &FakeRuntime::default(),
            Some("legacy-no"),
        )
        .unwrap_err();
        assert_eq!(
            error.outcome(),
            Some(QueueOutcome::PossiblySubmitted),
            "{error}"
        );
        assert!(error.to_string().contains("unproven"), "{error}");
        assert!(
            fake.screen.as_ref().unwrap().state().submitted.is_empty(),
            "nothing typed"
        );
        assert!(directory.path().join("failed/legacy-no.json").exists());
    }
    // Transcript proof reclassifies it delivered, still typing nothing.
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt as a user turn".to_owned());
    let result = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-legacy-no"),
        directory.path(),
        "the filed prompt text",
        quick(),
        &FakeRuntime::default(),
        Some("legacy-no"),
    )
    .unwrap();
    assert_eq!(result.delivered, ["legacy-no"], "{result:?}");
    assert!(
        fake.screen.as_ref().unwrap().state().submitted.is_empty(),
        "still nothing typed"
    );
    assert!(directory.path().join("processed/legacy-no.json").exists());
}

#[test]
fn a_legacy_reached_pane_yes_filing_stays_proven() {
    // #2874/#2875 G1: a legacy `yes` was only written on proof, so it stays proven
    // and its resend types nothing, even with the composer now readable and empty.
    let directory = TestDirectory::new("legacy-yes");
    file_failed(
        directory.path(),
        "legacy-yes",
        json!({"reached_pane": "yes",
               "reached_pane_evidence": "Herdr confirmed the paste"}),
    );
    let (receipt, code) = receipt(directory.path(), "legacy-yes").unwrap();
    assert_eq!(code, RECEIPT_FAILED, "{receipt}");
    assert_eq!(receipt["reached_pane"], "yes", "{receipt}");
    assert_eq!(receipt["reached_target"], "proven", "{receipt}");
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("no"),
        "{receipt}"
    );
    let fake = claude_fake("w1:p-2874-legacy-yes");
    let error = send_identified_with_runtime(
        &fake,
        &claude_target("w1:p-2874-legacy-yes"),
        directory.path(),
        "the filed prompt text",
        quick(),
        &FakeRuntime::default(),
        Some("legacy-yes"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("duplicate"), "{error}");
    assert!(
        fake.screen.as_ref().unwrap().state().submitted.is_empty(),
        "nothing typed"
    );
    assert!(directory.path().join("failed/legacy-yes.json").exists());
}

#[test]
fn an_undeliverable_head_files_proven_not() {
    // #2875 G3: `file_undelivered` records reach — text that can never be typed is
    // proven-not, so its receipt invites the resend.
    let directory = TestDirectory::new("undeliverable-reach");
    // Enqueue refuses blank text at the sender; a blank item reaches a drain
    // only from an older writer, so the fixture writes it directly.
    prepare(directory.path()).unwrap();
    let directories = QueueDirectories::new(directory.path());
    atomic_json(
        &directories.inbox.join("blank-1.json"),
        &json!({"text": "   ", "id": "blank-1", "queued_at": 1.0,
                "delivery_attempts": 0}),
    )
    .unwrap();
    let fake = claude_fake("w1:p-2875-undeliverable");
    let result = drain_with_runtime(
        &fake,
        &claude_target("w1:p-2875-undeliverable"),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["blank-1"], "{result:?}");
    let record = read_private_json(&directory.path().join("failed/blank-1.json")).unwrap();
    assert_eq!(record["reached_target"], "proven_not", "{record}");
    assert_eq!(record["reached_pane"], "no", "{record}");
    assert!(
        record["reached_pane_evidence"]
            .as_str()
            .unwrap_or_default()
            .contains("nothing was typed"),
        "{record}"
    );
    let (receipt, code) = receipt(directory.path(), "blank-1").unwrap();
    assert_eq!(code, RECEIPT_FAILED, "{receipt}");
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("yes"),
        "{receipt}"
    );
}

#[test]
fn an_out_of_attempts_filing_records_the_reach_its_stamps_prove() {
    // #2875 G3: out of attempts takes the recovered reach from its stamps — a
    // confirmed paste proves arrival; no stamps prove neither way.
    for (id, stamps, verdict, pane_answer) in [
        (
            "spent-yes",
            json!({"paste_written_at": 5.0}),
            "proven",
            "yes",
        ),
        ("spent-maybe", json!({}), "unproven", "unproven"),
        (
            "spent-started",
            json!({"paste_started_at": 5.0}),
            "unproven",
            "unproven",
        ),
    ] {
        let directory = TestDirectory::new("out-of-attempts-reach");
        let root = directory.path();
        enqueue(root, "spent prompt", Some(id)).unwrap();
        let path = root.join(format!("inbox/{id}.json"));
        let mut document = read_private_json(&path).unwrap();
        document["delivery_attempts"] = json!(3);
        for (key, value) in stamps.as_object().unwrap() {
            document[key] = value.clone();
        }
        atomic_json(&path, &document).unwrap();
        let fake = claude_fake("w1:p-2875-spent");
        let result = drain_with_runtime(
            &fake,
            &claude_target("w1:p-2875-spent"),
            root,
            quick(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.quarantined, [id], "{result:?}");
        let record = read_private_json(&root.join(format!("failed/{id}.json"))).unwrap();
        assert_eq!(record["reached_target"], verdict, "{record}");
        assert!(
            record["delivery_error"]
                .as_str()
                .unwrap_or_default()
                .starts_with("out_of_attempts"),
            "{record}"
        );
        let (receipt, code) = receipt(root, id).unwrap();
        assert_eq!(code, RECEIPT_FAILED, "{receipt}");
        assert_eq!(receipt["reached_pane"], pane_answer, "{receipt}");
    }
}

#[test]
fn a_delivered_receipt_names_what_proved_it_and_never_claims_the_transcript() {
    // #3160 delivered-transcript-proof: three sends a recipient said it
    // never saw were in its transcript as user turns all along, but the
    // screen path had short-circuited past the transcript and thrown its
    // own evidence away, so the receipt could answer the claim with
    // nothing. A confirmed record now takes one positive transcript
    // look before it closes, and the receipt grades what it found.
    let directory = TestDirectory::new("delivered-transcript-proof");
    let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
        .on_pane("w1:p-3160-transcript");
    fake.state.lock().unwrap().transcript_proof =
        Some("Claude Code's transcript records the prompt as a user turn".to_owned());
    enqueue(
        directory.path(),
        "the transcript has this",
        Some("proved-1"),
    )
    .unwrap();
    let result = drain_with_runtime(
        &fake,
        &target_for("w1:p-3160-transcript"),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.delivered, ["proved-1"], "{result:?}");
    let record = read_private_json(&directory.path().join("processed/proved-1.json")).unwrap();
    assert_eq!(record["delivery_proof"], "harness_transcript", "{record}");
    assert_eq!(
        record["delivery_evidence"], "Claude Code's transcript records the prompt as a user turn",
        "{record}"
    );
    let (receipt_json, code) = receipt(directory.path(), "proved-1").unwrap();
    assert_eq!(code, 0, "{receipt_json}");
    assert_eq!(
        receipt_json["proof"], "harness_transcript",
        "{receipt_json}"
    );
    assert_eq!(receipt_json["transcript"], "proved", "{receipt_json}");
    assert_eq!(
        fake.screen.as_ref().unwrap().state().submitted,
        ["the transcript has this"],
        "proved once, typed once"
    );

    // The same screen delivery with no transcript entry keeps its
    // verdict and its screen evidence. It is not downgraded to pending
    // or quarantined, because queued behind a turn, no adapter, and not
    // flushed yet all look like this, and it is never typed again.
    let directory = TestDirectory::new("delivered-screen-proof");
    let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
        .on_pane("w1:p-3160-screen");
    enqueue(
        directory.path(),
        "only the screen saw this",
        Some("screen-1"),
    )
    .unwrap();
    let result = drain_with_runtime(
        &fake,
        &target_for("w1:p-3160-screen"),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.delivered, ["screen-1"], "{result:?}");
    assert!(
        result.pending.is_empty() && result.quarantined.is_empty(),
        "{result:?}"
    );
    let (receipt_json, code) = receipt(directory.path(), "screen-1").unwrap();
    assert_eq!(code, 0, "{receipt_json}");
    assert_eq!(receipt_json["proof"], "screen", "{receipt_json}");
    assert_eq!(receipt_json["transcript"], "unproven", "{receipt_json}");
    assert!(
        receipt_json["evidence"]
            .as_str()
            .is_some_and(|evidence| !evidence.is_empty()),
        "the screen evidence the drain saw survives: {receipt_json}"
    );
    assert!(
        receipt_json["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("no blind retype"),
        "{receipt_json}"
    );
    assert_eq!(
        fake.screen.as_ref().unwrap().state().submitted,
        ["only the screen saw this"],
        "an unproven transcript never earns a second typing"
    );

    // A lifecycle working wait names no prompt at all, and says so.
    let directory = TestDirectory::new("delivered-lifecycle-proof");
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-3160-lifecycle");
    enqueue(
        directory.path(),
        "the pane went working",
        Some("lifecycle-1"),
    )
    .unwrap();
    drain_with_runtime(
        &fake,
        &target_for("w1:p-3160-lifecycle"),
        directory.path(),
        DrainOptions::default(),
        &FakeRuntime::default(),
    )
    .unwrap();
    let (receipt_json, code) = receipt(directory.path(), "lifecycle-1").unwrap();
    assert_eq!(code, 0, "{receipt_json}");
    assert_eq!(receipt_json["proof"], "lifecycle", "{receipt_json}");
    assert_eq!(receipt_json["transcript"], "unproven", "{receipt_json}");
}

#[test]
fn an_older_processed_record_is_graded_by_the_stamps_it_still_carries() {
    // #3160: the three case-study records predate the new fields and
    // carry only `verified_submission` and a paste label, so their
    // receipts read as screen proof with the transcript unproven. The
    // screen-region rescue that rides in `transcript_proof` is screen
    // proof too, however the field is named.
    let directory = TestDirectory::new("delivered-legacy-proof");
    let root = directory.path();
    for (id, fields, proof) in [
        (
            "legacy-screen",
            json!({"verified_submission": true, "paste_label": "[Pastedtext#746+8lines]",
                   "confirmed_at": 1.0, "delivery_pane": "w1:p1"}),
            json!("screen"),
        ),
        (
            "legacy-region",
            json!({"verified_submission": true, "confirmed_at": 1.0, "delivery_pane": "w1:p1",
                   "transcript_proof": "pane w1:p1 shows the prompt above its composer, taken"}),
            json!("screen"),
        ),
        (
            "legacy-transcript",
            json!({"verified_submission": true, "confirmed_at": 1.0, "delivery_pane": "w1:p1",
                   "transcript_proof": "Claude Code's transcript records the prompt as a user turn"}),
            json!("harness_transcript"),
        ),
        ("legacy-nothing", json!({}), Value::Null),
    ] {
        enqueue(root, "a prompt", Some(id)).unwrap();
        let queued = root.join(format!("inbox/{id}.json"));
        let mut document = load_message(&queued).unwrap();
        document.extend(fields.as_object().expect("fields").clone());
        atomic_json(&queued, &Value::Object(document)).unwrap();
        fs::create_dir_all(root.join("processed")).unwrap();
        fs::rename(&queued, root.join(format!("processed/{id}.json"))).unwrap();
        let (receipt, code) = receipt(root, id).unwrap();
        assert_eq!(code, 0, "{receipt}");
        assert_eq!(receipt["proof"], proof, "{id}: {receipt}");
    }
}
