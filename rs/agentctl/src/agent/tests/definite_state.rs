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
        &stamps,
        typing_began,
        "cannot invoke Herdr: control command was cancelled",
        misroute,
    )
}

#[test]
fn a_prompt_left_in_the_target_composer_reached_the_pane() {
    let answer = reach(Some("the prompt being delivered here"), &[], true, false);
    assert!(answer.reached, "{answer:?}");
    assert!(answer.evidence.contains("unsubmitted"), "{answer:?}");
}

#[test]
fn a_paste_herdr_confirmed_reached_the_pane() {
    let answer = reach(None, &["paste_written_at", "key_sent_at"], true, false);
    assert!(answer.reached, "{answer:?}");
    assert!(answer.evidence.contains("paste and a key"), "{answer:?}");
    assert!(answer.evidence.contains("no longer holds it"), "{answer:?}");
    let native = reach(None, &["prompt_written_at"], true, false);
    assert!(native.reached, "{native:?}");
}

#[test]
fn a_paste_cut_before_herdr_confirmed_it_never_reached_the_pane() {
    // Typing began, Herdr confirmed no write, and the composer does not hold the prompt: the
    // write was cut before it landed, and no submission key can have followed it.
    let answer = reach(None, &[], true, false);
    assert!(!answer.reached, "{answer:?}");
    assert!(
        answer.evidence.contains("cut before Herdr confirmed"),
        "{answer:?}"
    );
    let untyped = reach(None, &[], false, false);
    assert!(!untyped.reached, "{untyped:?}");
    assert!(
        untyped.evidence.contains("nothing was typed"),
        "{untyped:?}"
    );
}

#[test]
fn a_probable_misroute_never_reached_the_target() {
    // Even with the paste confirmed: it went to another program.
    let answer = reach(None, &["paste_written_at"], true, true);
    assert!(!answer.reached, "{answer:?}");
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
        "reached_pane": "yes", "reached_pane_evidence": "Herdr confirmed the paste",
        "delivery_pane": "w1:p1", "paste_written_at": 2.0, "key_sent_at": 3.0,
        "prompt_written_at": 4.0,
    });
    let item: agent_queue::schema::QueueItem = serde_json::from_value(failed.clone()).unwrap();
    assert_eq!(item.extra["reached_pane"], "yes");
    assert_eq!(serde_json::to_value(&item).unwrap(), failed);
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
    // the new receipt as not recorded, with the decision left to reading the target.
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
            .starts_with("decide"),
        "{receipt}"
    );
}
