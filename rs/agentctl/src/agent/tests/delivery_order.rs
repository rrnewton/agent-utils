//! Owner 358: the drain enforces `delivery_order`, whatever pane it
//! finds. These tests turn the fakes' knobs the first round didn't — a
//! pane that refuses, one that's working, a stalled paste — because an
//! always-ready pane can't see the ordering invert.

use super::*;
use agent_queue::queue::DeliveryOrder;

fn put(root: &Path, id: &str, queued_at: f64, text: &str, order: Option<Value>) {
    let mut document = json!({
        "id": id, "text": text, "queued_at": queued_at, "delivery_attempts": 0,
    });
    if let Some(order) = order {
        document["delivery_order"] = order;
    }
    fs::write(root.join(format!("inbox/{id}.json")), document.to_string()).unwrap();
}

fn barrier(sequence: u32) -> Option<Value> {
    Some(serde_json::to_value(DeliveryOrder::Barrier { sequence }).unwrap())
}

fn after(id: &str) -> Option<Value> {
    Some(serde_json::to_value(DeliveryOrder::After { id: id.to_owned() }).unwrap())
}

fn drain(fake: &FakeAgent, pane: &str, root: &Path, options: DrainOptions) -> QueueResult {
    drain_with_runtime(
        fake,
        &target_for(pane),
        root,
        options,
        &FakeRuntime::default(),
    )
    .unwrap()
}

fn quick() -> DrainOptions {
    DrainOptions {
        ready_timeout: Duration::ZERO,
        ..DrainOptions::default()
    }
}

#[test]
fn barriers_type_before_older_work_the_owner_and_each_other() {
    let directory = TestDirectory::new("order-barriers");
    let root = directory.path();
    prepare(root).unwrap();
    let chat = chat_request_id('a');
    put(root, "older", 1.0, "older carried work", None);
    put(root, &chat, 2.0, "the owner asks", None);
    put(root, "notice", 3.0, "the fresh notice", barrier(1));
    put(root, "teach", 4.0, "the orientation", barrier(0));
    // A receipt says held, by name, rather than promising the next drain.
    let (held, code) = receipt(root, "older").unwrap();
    assert_eq!(code, RECEIPT_IN_TRANSIT);
    assert_eq!(held["state"], "held", "{held}");
    assert!(
        held["reason"]
            .as_str()
            .is_some_and(|why| why.contains("barrier prompt teach (sequence 0)")),
        "{held}"
    );
    assert_eq!(receipt(root, "teach").unwrap().0["state"], "pending");
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-barriers");
    let result = drain(&fake, "w1:p-order-barriers", root, quick());
    assert_eq!(
        result.delivered,
        ["teach", "notice", chat.as_str(), "older"],
        "{result:?}"
    );
    assert_eq!(
        fake.runs(),
        [
            "the orientation",
            "the fresh notice",
            "the owner asks",
            "older carried work"
        ]
    );
}

#[test]
fn a_refusing_pane_types_nothing_behind_a_barrier_and_the_result_names_the_gate() {
    let directory = TestDirectory::new("order-refused");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    put(root, "teach", 2.0, "the orientation", barrier(0));
    let fake = FakeAgent::with_pane(&["blocked"], "w1:p-order-refused");
    // Enough settled passes to file an ordinary prompt for a permanent
    // block. The barrier is exempt, so the queue stays whole and untaught
    // work never slips past it.
    let mut result = None;
    for _ in 0..4 {
        result = Some(drain(&fake, "w1:p-order-refused", root, quick()));
    }
    let result = result.unwrap();
    assert!(result.delivered.is_empty(), "{result:?}");
    assert!(fake.runs().is_empty(), "{:?}", fake.runs());
    assert_eq!(result.pending, ["older", "teach"], "{result:?}");
    assert!(
        result.blocked.as_deref().is_some_and(
            |why| why.contains("held by delivery order: older waits for barrier prompt teach")
        ),
        "{result:?}"
    );
    assert!(root.join("inbox/teach.json").exists());
    // The gate's own words classify as other in both readers, so an
    // urgent send held by one won't press Escape on a quiet pane.
    let detail = order_hold("older", "barrier prompt teach (sequence 0)");
    assert_eq!(classify_pending(&detail), PendingReason::Other);
    assert_eq!(classify_blocked(&detail), BlockedReason::Other);
    // The pane frees, and one drain types the teaching before the work.
    let idle = FakeAgent::with_pane(&["idle"], "w1:p-order-refused");
    assert_eq!(
        drain(&idle, "w1:p-order-refused", root, quick()).delivered,
        ["teach", "older"]
    );
}

#[test]
fn a_barrier_that_arrives_during_the_readiness_wait_still_holds_the_claim() {
    // The decisive check is at claim time. Selection saw only the
    // ordinary prompt; the barrier lands while the drain waits without
    // the queue lock, and the prompt must not type when the pane frees.
    struct ArrivingRuntime {
        root: PathBuf,
        millis: AtomicU64,
        arrived: AtomicBool,
    }
    impl AgentRuntime for ArrivingRuntime {
        fn monotonic(&self) -> Duration {
            Duration::from_millis(self.millis.load(AtomicOrdering::SeqCst))
        }
        fn sleep(&self, duration: Duration) {
            if !self.arrived.swap(true, AtomicOrdering::SeqCst) {
                put(&self.root, "teach", 9.0, "the orientation", barrier(0));
            }
            self.millis.fetch_add(
                u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                AtomicOrdering::SeqCst,
            );
            std::thread::yield_now();
        }
    }
    let directory = TestDirectory::new("order-claim");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    // Working for the first looks, then idle for good.
    let fake = FakeAgent::with_pane(
        &["working"; 12]
            .iter()
            .copied()
            .chain(["idle"])
            .collect::<Vec<_>>(),
        "w1:p-order-claim",
    );
    let runtime = ArrivingRuntime {
        root: root.to_owned(),
        millis: AtomicU64::new(0),
        arrived: AtomicBool::new(false),
    };
    let result = drain_with_runtime(
        &fake,
        &target_for("w1:p-order-claim"),
        root,
        DrainOptions {
            ready_timeout: Duration::from_secs(30),
            idle_only: true,
            ..DrainOptions::default()
        },
        &runtime,
    )
    .unwrap();
    assert!(runtime.arrived.load(AtomicOrdering::SeqCst));
    assert!(result.delivered.is_empty(), "{result:?}");
    assert!(fake.runs().is_empty(), "{:?}", fake.runs());
    assert!(
        result
            .blocked
            .as_deref()
            .is_some_and(|why| why.contains("held by delivery order")),
        "{result:?}"
    );
}

#[test]
fn a_priority_drain_types_the_barriers_and_skips_the_backlog() {
    let directory = TestDirectory::new("order-priority");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "backlog", 1.0, "carried backlog", None);
    put(root, "urgent", 2.0, "the urgent prompt", None);
    put(root, "notice", 3.0, "the fresh notice", barrier(1));
    put(root, "teach", 4.0, "the orientation", barrier(0));
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-priority");
    let result = drain_with_runtime_binding(
        &fake,
        &target_for("w1:p-order-priority"),
        root,
        quick(),
        &FakeRuntime::default(),
        false,
        Some("urgent".to_owned()),
    )
    .unwrap();
    assert_eq!(
        result.delivered,
        ["teach", "notice", "urgent"],
        "{result:?}"
    );
    assert_eq!(result.pending, ["backlog"], "{result:?}");
}

#[test]
fn a_priority_drain_of_a_dependent_brings_its_slash_and_nothing_else() {
    let directory = TestDirectory::new("order-priority-after");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "backlog", 1.0, "carried backlog", None);
    put(root, "teach", 2.0, "the orientation", after("goal-1"));
    put(root, "goal-1", 3.0, "/goal finish it", None);
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-priority-after");
    let result = drain_with_runtime_binding(
        &fake,
        &target_for("w1:p-order-priority-after"),
        root,
        quick(),
        &FakeRuntime::default(),
        false,
        Some("teach".to_owned()),
    )
    .unwrap();
    assert_eq!(result.delivered, ["goal-1", "teach"], "{result:?}");
    assert_eq!(result.pending, ["backlog"], "{result:?}");
}

#[test]
fn pacing_passes_the_teaching_and_the_retry_chooses_it() {
    let directory = TestDirectory::new("order-pacing");
    let root = directory.path();
    prepare(root).unwrap();
    let now = unix_seconds();
    fs::write(
        root.join("processed/done-1.json"),
        json!({"id": "done-1", "text": "earlier", "confirmed_at": now - 5.0}).to_string(),
    )
    .unwrap();
    put(root, "update-1", now, "held update", None);
    // A notice that somehow kept a pacing tier still passes: pacing
    // judges the order, not the tier a writer left beside it.
    let mut notice = json!({
        "id": "notice", "text": "the fresh notice", "queued_at": now + 2.0,
        "delivery_attempts": 0, "pacing_tier": "update",
    });
    notice["delivery_order"] = barrier(1).unwrap();
    fs::write(root.join("inbox/notice.json"), notice.to_string()).unwrap();
    put(root, "teach", now + 1.0, "the orientation", barrier(0));
    let options = DrainOptions {
        pace_messages: true,
        ..quick()
    };
    assert_eq!(
        pacing_retry_candidate(root, None, &options).0.as_deref(),
        Some("teach"),
        "the retry can't spend itself behind the barrier"
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-pacing");
    let result = drain(&fake, "w1:p-order-pacing", root, options);
    assert_eq!(result.delivered, ["teach", "notice"], "{result:?}");
    assert_eq!(result.pending, ["update-1"], "{result:?}");
}

#[test]
fn a_stalled_paste_from_the_dead_generation_doesnt_deadlock_the_barrier() {
    let directory = TestDirectory::new("order-stalled");
    let root = directory.path();
    prepare(root).unwrap();
    let now = unix_seconds();
    fs::write(
        root.join("inbox/stalled-1.json"),
        json!({
            "id": "stalled-1", "text": "staged paste", "queued_at": 1.0,
            "delivery_attempts": 0, "stranded_at": now,
            "delivery_error": "input_stalled: pane w1:p1 never drew it",
        })
        .to_string(),
    )
    .unwrap();
    put(root, "teach", 2.0, "the orientation", barrier(0));
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-stalled");
    let result = drain(&fake, "w1:p-order-stalled", root, quick());
    assert_eq!(
        result.delivered.first().map(String::as_str),
        Some("teach"),
        "{result:?}"
    );
}

#[test]
fn an_orientation_waits_for_its_slash_while_ordinary_work_passes() {
    let directory = TestDirectory::new("order-after");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "goal-1", 1.0, "/goal finish this task", None);
    put(root, "teach", 2.0, "the orientation", after("goal-1"));
    put(root, "followup-1", 3.0, "meanwhile, check the logs", None);
    let screen = crate::submission::fake::FakeScreen::new("codex", true);
    let fake = FakeAgent::with_screen(screen).on_pane("w1:p-order-after");
    {
        let mut state = fake.state.lock().expect("fake state");
        state.states.clear();
        state.last_state = "working".to_owned();
    }
    // Status counts only the ordinary prompt behind the slash. The
    // orientation can't pass it, so it isn't ordinary-behind either.
    let block = status(&fake, &target_for("w1:p-order-after"), root)
        .unwrap()
        .head_of_line_block
        .expect("head-of-line block");
    assert_eq!(block.ordinary_behind, 1, "{block:?}");
    let result = drain(&fake, "w1:p-order-after", root, DrainOptions::default());
    assert_eq!(result.delivered, ["followup-1"], "{result:?}");
    assert!(
        result
            .blocked
            .as_deref()
            .is_some_and(|why| why.contains(HEAD_OF_LINE_SLASH_HELD)
                && why.contains("teach waits for prompt goal-1")),
        "{result:?}"
    );
    assert_eq!(receipt(root, "teach").unwrap().0["state"], "held");
    // The pane frees. One drain types the slash and then its teaching,
    // because the gate is judged again at each claim.
    let idle = FakeAgent::with_pane(&["idle"], "w1:p-order-after");
    let result = drain(&idle, "w1:p-order-after", root, quick());
    assert_eq!(result.delivered, ["goal-1", "teach"], "{result:?}");
    assert_eq!(idle.runs(), ["/goal finish this task", "the orientation"]);
}

#[test]
fn a_settled_or_missing_dependency_releases_the_teaching() {
    for (label, lane) in [
        ("processed", Some("processed")),
        ("failed", Some("failed")),
        ("cancelled", Some("cancelled")),
        ("missing", None),
    ] {
        let directory = TestDirectory::new(&format!("order-after-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        if let Some(lane) = lane {
            let directory = root.join(lane);
            fs::create_dir_all(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(
                directory.join("goal-1.json"),
                json!({"id": "goal-1", "text": "/goal finish it", "queued_at": 1.0}).to_string(),
            )
            .unwrap();
        }
        put(root, "teach", 2.0, "the orientation", after("goal-1"));
        let pane = format!("w1:p-order-after-{label}");
        let fake = FakeAgent::with_pane(&["idle"], &pane);
        assert_eq!(
            drain(&fake, &pane, root, quick()).delivered,
            ["teach"],
            "{label}"
        );
    }
}

#[test]
fn a_live_inflight_barrier_or_dependency_holds_everything_pending() {
    for (label, claimed, pending) in [
        ("barrier", barrier(0), None),
        ("dependency", None, after("claimed")),
    ] {
        let directory = TestDirectory::new(&format!("order-inflight-{label}"));
        let root = directory.path();
        let directories = prepare(root).unwrap();
        let mut document = json!({
            "id": "claimed", "text": "being typed now", "queued_at": 1.0,
            "delivery_attempts": 0, "paste_tracking": true, "inflight_from": "inbox",
        });
        if let Some(order) = claimed {
            document["delivery_order"] = order;
        }
        fs::write(root.join("inflight/claimed.json"), document.to_string()).unwrap();
        // A live claim, as a concurrent drain typing it holds.
        let _claim =
            agent_queue::queue::take_claim_lock(&directories, std::ffi::OsStr::new("claimed.json"))
                .unwrap()
                .expect("claim");
        put(root, "waiting", 2.0, "must not pass", pending);
        let pane = format!("w1:p-order-inflight-{label}");
        let fake = FakeAgent::with_pane(&["idle"], &pane);
        let result = drain(&fake, &pane, root, quick());
        assert!(result.delivered.is_empty(), "{label}: {result:?}");
        assert!(fake.runs().is_empty(), "{label}");
        assert!(
            result
                .blocked
                .as_deref()
                .is_some_and(|why| why.contains("held by delivery order")),
            "{label}: {result:?}"
        );
    }
}

#[test]
fn a_malformed_order_files_invalid_at_its_turn_and_types_nothing_first() {
    let directory = TestDirectory::new("order-malformed");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    put(
        root,
        "bad",
        2.0,
        "hand-edited teaching",
        Some(json!({"kind": "barrier", "sequence": "0"})),
    );
    put(root, "teach", 3.0, "the orientation", barrier(0));
    assert_eq!(receipt(root, "older").unwrap().0["state"], "held");
    assert_eq!(receipt(root, "bad").unwrap().0["state"], "held");
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-malformed");
    let result = drain(&fake, "w1:p-order-malformed", root, quick());
    assert_eq!(result.quarantined, ["bad"], "{result:?}");
    // The teaching is still the teaching however its order was written,
    // so the invalid filing keeps holding the queue from `failed/`.
    assert!(result.delivered.is_empty(), "{result:?}");
    assert!(fake.runs().is_empty(), "{:?}", fake.runs());
    assert!(
        result
            .blocked
            .as_deref()
            .is_some_and(|why| { why.contains("filed failed and keeps holding the queue") }),
        "{result:?}"
    );
    let filed = load_message(&root.join("failed/bad.json")).unwrap();
    assert!(
        filed["delivery_error"]
            .as_str()
            .is_some_and(|why| why.contains("invalid delivery_order")),
        "{filed:?}"
    );
    assert_eq!(receipt(root, "bad").unwrap().0["reached_pane"], "no");
    // An operator's cancel is the escape, and only then does the queue go.
    assert_eq!(
        cancel(root, "bad", "hand edit, not wanted").unwrap(),
        CancelOutcome::SetAside
    );
    assert_eq!(
        drain(&fake, "w1:p-order-malformed", root, quick()).delivered,
        ["teach", "older"]
    );
}

#[test]
fn the_pending_bound_never_ends_the_teaching() {
    let directory = TestDirectory::new("order-expiry");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    put(root, "teach", 2.0, "the orientation", barrier(0));
    // Neither the teaching nor the work it holds: a failed barrier can
    // hold carried work for as long as an operator takes to answer it.
    let expired = expire_pending(root, Duration::from_secs(60), now_millis()).unwrap();
    assert!(expired.is_empty(), "{expired:?}");
    assert!(root.join("inbox/teach.json").exists());
    assert!(root.join("inbox/older.json").exists());
    assert!(receipt(root, "older").unwrap().0["deadline"].is_null());
    // Its receipt promises no deadline the bound won't keep.
    assert!(receipt(root, "teach").unwrap().0["deadline"].is_null());
}

#[test]
fn an_ordering_item_never_starts_or_joins_a_batch() {
    let directory = TestDirectory::new("order-batch");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "note-a", 1.0, "[from a via agentctl] note a", None);
    put(root, "note-b", 2.0, "[from b via agentctl] note b", None);
    put(root, "teach", 3.0, "the orientation", barrier(0));
    let screen = crate::submission::fake::FakeScreen::new("claude", true);
    let (fake, target) = working_claude(screen);
    let fake = fake.on_pane("w1:p-order-batch");
    let target = Target {
        pane_id: Some("w1:p-order-batch".to_owned()),
        ..target
    };
    let result = drain_with_runtime(
        &fake,
        &target,
        root,
        while_working_batched(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(
        result.delivered.first().map(String::as_str),
        Some("teach"),
        "{result:?}"
    );
    let pastes = fake.screen.as_ref().unwrap().state().pastes.clone();
    assert_eq!(
        pastes.first().map(String::as_str),
        Some("the orientation"),
        "{pastes:?}"
    );
    assert!(
        pastes[1..]
            .iter()
            .all(|paste| !paste.contains("the orientation")),
        "{pastes:?}"
    );
}

#[test]
fn internal_stamps_clear_pacing_and_derive_no_sender() {
    let directory = TestDirectory::new("order-stamps");
    let root = directory.path();
    let stamps = EnqueueStamps {
        recipient_agent: Some("lane".to_owned()),
        pacing_tier: Some("update".to_owned()),
        pacing_reason: Some("because".to_owned()),
        delivery_order: Some(DeliveryOrder::Barrier { sequence: 0 }),
        no_derived_sender: true,
        ..EnqueueStamps::default()
    };
    let plain = EnqueueStamps::default();
    queue_internal_items(
        &target_for("w1:p-order-stamps"),
        root,
        &[
            InternalQueueItem {
                id: "teach",
                text: "[from someone via agentctl]\nthe orientation",
                stamps: &stamps,
                kind: SendKind::Orientation,
            },
            InternalQueueItem {
                id: "work",
                text: "the brief beside it",
                stamps: &plain,
                kind: SendKind::Brief,
            },
        ],
    )
    .unwrap();
    // Each item keeps its own kind, so the lesson can't borrow the
    // brief's work and the brief doesn't lose its own.
    assert_eq!(
        load_message(&root.join("inbox/work.json")).unwrap()["send_kind"],
        "brief"
    );
    let stored = load_message(&root.join("inbox/teach.json")).unwrap();
    assert_eq!(
        stored["delivery_order"],
        json!({"kind": "barrier", "sequence": 0})
    );
    assert_eq!(stored["send_kind"], "orientation", "{stored:?}");
    assert!(stored.get("pacing_tier").is_none(), "{stored:?}");
    assert!(stored.get("sender_agent").is_none(), "{stored:?}");
    assert!(
        !root.join("inbox.v2").exists(),
        "ordinary inbox, both editions"
    );
    // A rerun of the same item is done, but a different text under the
    // deterministic id isn't this item, and saying so beats carrying a
    // queue in behind a teaching nobody checked.
    assert_eq!(
        queue_internal_items(
            &target_for("w1:p-order-stamps"),
            root,
            &[InternalQueueItem {
                id: "teach",
                text: "[from someone via agentctl]\nthe orientation",
                stamps: &stamps,
                kind: SendKind::Orientation,
            }],
        )
        .unwrap(),
        [false]
    );
    let error = queue_internal_items(
        &target_for("w1:p-order-stamps"),
        root,
        &[InternalQueueItem {
            id: "teach",
            text: "again",
            stamps: &stamps,
            kind: SendKind::Orientation,
        }],
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("different text"), "{error}");
}

#[test]
fn a_requeued_barrier_keeps_its_order_and_gates_again() {
    let directory = TestDirectory::new("order-requeue");
    let root = directory.path();
    prepare(root).unwrap();
    let mut document = json!({
        "id": "teach", "text": "the orientation", "queued_at": 2.0,
        "delivery_attempts": 1, "delivery_error": "blocked", "possibly_submitted": true,
    });
    document["delivery_order"] = barrier(0).unwrap();
    fs::write(root.join("failed/teach.json"), document.to_string()).unwrap();
    requeue_failed_id(
        root,
        "teach",
        &root.join("failed/teach.json"),
        &SystemRuntime::default(),
    )
    .unwrap();
    assert!(
        root.join("inbox/teach.json").exists(),
        "inbox, not the v2 lane"
    );
    put(root, "older", 1.0, "older work", None);
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-requeue");
    assert_eq!(
        drain(&fake, "w1:p-order-requeue", root, quick()).delivered,
        ["teach", "older"]
    );
}

#[test]
fn the_stamp_restores_a_sender_the_framing_moved_off_the_first_line() {
    // A hand-written header under an orientation: the audit row and the
    // owner's standing both come from the enqueue's stamp now.
    let document: Map<String, Value> = json!({
        "id": "brief-1",
        "text": "You are lane.\n\n[from human@host-a via agentctl]\nplease now",
        "sender_agent": "human@host-a",
    })
    .as_object()
    .unwrap()
    .clone();
    assert_eq!(audit_sender_of(&document), "human@host-a");
    assert!(owner_prompt("brief-1", &document));
    // The header still wins where it stands first, so existing audit
    // rows keep their meaning.
    let document: Map<String, Value> = json!({
        "id": "x", "text": "[from lead via agentctl]\nwork", "sender_agent": "other",
    })
    .as_object()
    .unwrap()
    .clone();
    assert_eq!(audit_sender_of(&document), "lead");
}

fn put_failed(root: &Path, lane: &str, id: &str, text: &str, order: Option<Value>) {
    let directory = root.join(lane);
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let mut document = json!({
        "id": id, "text": text, "queued_at": 2.0, "delivery_attempts": 3,
        "delivery_error": "out_of_attempts: it will not be retried",
        "possibly_submitted": true, "reached_target": "unproven",
        "reached_pane": "yes", "reached_pane_evidence": "stamps prove neither way",
    });
    if let Some(order) = order {
        document["delivery_order"] = order;
    }
    fs::write(directory.join(format!("{id}.json")), document.to_string()).unwrap();
}

#[test]
fn a_barrier_filed_at_the_attempt_bound_holds_the_same_drain() {
    let directory = TestDirectory::new("order-attempt-bound");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    put(root, "notice", 3.0, "the fresh notice", barrier(1));
    put(root, "teach", 4.0, "the orientation", barrier(0));
    let path = root.join("inbox/teach.json");
    let mut document = load_message(&path).unwrap();
    document.insert("delivery_attempts".to_owned(), json!(3));
    atomic_json(&path, &Value::Object(document)).unwrap();
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-attempts");
    let result = drain(&fake, "w1:p-order-attempts", root, quick());
    // Filed, as an ordinary prompt at the bound is, and nothing behind
    // it typed in the drain that filed it.
    assert_eq!(result.quarantined, ["teach"], "{result:?}");
    assert!(result.delivered.is_empty(), "{result:?}");
    assert!(fake.runs().is_empty(), "{:?}", fake.runs());
    assert!(root.join("failed/teach.json").exists());
    let filed = load_message(&root.join("failed/teach.json")).unwrap();
    assert!(
        filed["delivery_error"]
            .as_str()
            .is_some_and(|why| why.starts_with("out_of_attempts:")),
        "{filed:?}"
    );
    let held = receipt(root, "older").unwrap().0;
    assert_eq!(held["state"], "held", "{held}");
    assert!(held["deadline"].is_null(), "{held}");
    assert!(
        held["reason"].as_str().is_some_and(|why| {
            why.contains("barrier prompt teach (sequence 0), which is filed failed")
        }),
        "{held}"
    );
    // Carried work doesn't quietly expire while it waits for an operator.
    assert!(expire_pending(root, Duration::from_secs(60), now_millis())
        .unwrap()
        .is_empty());
    // An attempt-bound filing never requeues, so cancel is the way
    // back, and the rest of the queue then goes in order.
    let error = requeue_failed_id(
        root,
        "teach",
        &root.join("failed/teach.json"),
        &SystemRuntime::default(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("it will not be requeued"),
        "{error}"
    );
    assert_eq!(
        cancel(root, "teach", "go without it").unwrap(),
        CancelOutcome::SetAside
    );
    assert_eq!(
        drain(&fake, "w1:p-order-attempts", root, quick()).delivered,
        ["notice", "older"]
    );
}

#[test]
fn every_failed_barrier_holds_and_an_explicit_cancel_releases_it() {
    // A proven non-arrival filed during this drain, an untracked claim
    // crash recovery quarantines, and an acknowledged archive: none of
    // them is a settled teaching.
    for label in ["proven-not", "recovered", "archived"] {
        let directory = TestDirectory::new(&format!("order-failed-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        put(root, "older", 1.0, "older carried work", None);
        match label {
            "proven-not" => put(root, "teach", 2.0, "   ", barrier(0)),
            "recovered" => {
                put_failed(root, "inflight", "teach", "the orientation", barrier(0));
            }
            _ => put_failed(
                root,
                "failed-archive-2026-12-16",
                "teach",
                "the orientation",
                barrier(0),
            ),
        }
        let pane = format!("w1:p-order-failed-{label}");
        let fake = FakeAgent::with_pane(&["idle"], &pane);
        let result = drain(&fake, &pane, root, quick());
        assert!(result.delivered.is_empty(), "{label}: {result:?}");
        assert!(fake.runs().is_empty(), "{label}");
        assert_eq!(result.pending, ["older"], "{label}: {result:?}");
        if label == "proven-not" {
            assert_eq!(receipt(root, "teach").unwrap().0["reached_pane"], "no");
        }
        assert_eq!(
            cancel(root, "teach", "operator said go").unwrap(),
            CancelOutcome::SetAside,
            "{label}"
        );
        // The filing keeps its failure; only the release was added.
        let lane = if label == "archived" {
            "failed-archive-2026-12-16"
        } else {
            "failed"
        };
        let filed = load_message(&root.join(lane).join("teach.json")).unwrap();
        assert!(
            filed.contains_key("delivery_order_released_at"),
            "{filed:?}"
        );
        assert!(filed.contains_key("delivery_error"), "{filed:?}");
        assert_eq!(
            drain(&fake, &pane, root, quick()).delivered,
            ["older"],
            "{label}"
        );
    }
}

#[test]
fn a_duplicated_acknowledged_id_answers_from_the_first_dated_archive() {
    // Python sorts the archive names; this reader used read_dir
    // order, so the same duplicated id could answer from different
    // copies in the two editions. Create the later archive first,
    // because directory order is exactly what mustn't decide it.
    let directory = TestDirectory::new("order-archive-sort");
    let root = directory.path();
    prepare(root).unwrap();
    for (lane, why) in [
        ("failed-archive-2026-12-23", "the later copy"),
        ("failed-archive-2026-12-16", "the earlier copy"),
    ] {
        put_failed(root, lane, "teach", "the orientation", barrier(0));
        let path = root.join(lane).join("teach.json");
        let mut document = load_message(&path).unwrap();
        document.insert("delivery_error".to_owned(), json!(why));
        atomic_json(&path, &Value::Object(document)).unwrap();
    }
    let (archived, code) = receipt(root, "teach").unwrap();
    assert_eq!(code, RECEIPT_FAILED, "{archived}");
    assert_eq!(archived["acknowledged"], true, "{archived}");
    assert_eq!(archived["reason"], "the earlier copy", "{archived}");
    assert!(
        archived["record"]
            .as_str()
            .is_some_and(|path| path.contains("failed-archive-2026-12-16")),
        "{archived}"
    );
    // An in-flight barrier in a pane queue keeps its exemption too.
    put_failed(root, "inflight", "typing", "the teaching", barrier(0));
    assert_eq!(receipt(root, "typing").unwrap().0["deadline"], Value::Null);
}

#[test]
fn a_pending_barrier_types_in_front_of_a_failed_later_one() {
    let directory = TestDirectory::new("order-failed-sequence");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    put(root, "teach", 2.0, "the orientation", barrier(0));
    put_failed(root, "failed", "notice", "the fresh notice", barrier(1));
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-failed-seq");
    let result = drain(&fake, "w1:p-order-failed-seq", root, quick());
    assert_eq!(result.delivered, ["teach"], "{result:?}");
    assert_eq!(result.pending, ["older"], "{result:?}");
}

#[test]
fn a_cancelled_orientation_behind_its_slash_settles_and_status_names_no_held_slash() {
    let directory = TestDirectory::new("order-cancel-parity");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "goal-1", 1.0, "/goal finish it", None);
    put(root, "teach", 2.0, "the orientation", after("goal-1"));
    put(root, "followup", 3.0, "meanwhile", None);
    // The tombstone by hand, so no cancel call can set it aside first.
    let cancel_dir = root.join("cancel");
    fs::create_dir_all(&cancel_dir).unwrap();
    fs::set_permissions(&cancel_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        cancel_dir.join("teach.json"),
        json!({"id": "teach", "reason": "not wanted", "cancelled_at": 1.0}).to_string(),
    )
    .unwrap();
    let fake = FakeAgent::with_pane(&["working"], "w1:p-order-cancel");
    let _ = drain(&fake, "w1:p-order-cancel", root, quick());
    assert!(
        root.join("cancelled/teach.json").exists(),
        "cancellation wins over the gate"
    );

    // Status: a slash behind a barrier isn't the head of anything, since
    // the ordinary work behind it may not pass it either.
    let directory = TestDirectory::new("order-status-slash");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "goal-1", 1.0, "/goal finish it", None);
    put(root, "followup", 2.0, "meanwhile", None);
    put(root, "teach", 3.0, "the orientation", barrier(0));
    let fake = FakeAgent::with_pane(&["working"], "w1:p-order-status");
    assert!(status(&fake, &target_for("w1:p-order-status"), root)
        .unwrap()
        .head_of_line_block
        .is_none());
    put_failed(root, "failed", "gone", "x", barrier(0));
    fs::remove_file(root.join("inbox/teach.json")).unwrap();
    assert!(
        status(&fake, &target_for("w1:p-order-status"), root)
            .unwrap()
            .head_of_line_block
            .is_none(),
        "a failed barrier holds the slash too"
    );
}

#[test]
fn a_released_teaching_breaks_a_batch_instead_of_joining_it() {
    // The shape that can actually join one: ordinary notes first, then a
    // teaching whose slash already settled, then another note.
    let directory = TestDirectory::new("order-batch-after");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "note-a", 1.0, "[from a via agentctl] note a", None);
    put(root, "note-b", 2.0, "[from b via agentctl] note b", None);
    put(root, "teach", 3.0, "the orientation", after("gone-1"));
    put(root, "note-c", 4.0, "[from c via agentctl] note c", None);
    let screen = crate::submission::fake::FakeScreen::new("claude", true);
    let (fake, target) = working_claude(screen);
    let fake = fake.on_pane("w1:p-order-batch-after");
    let target = Target {
        pane_id: Some("w1:p-order-batch-after".to_owned()),
        ..target
    };
    let result = drain_with_runtime(
        &fake,
        &target,
        root,
        while_working_batched(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(
        result.delivered,
        ["note-a", "note-b", "teach", "note-c"],
        "{result:?}"
    );
    let pastes = fake.screen.as_ref().unwrap().state().pastes.clone();
    assert_eq!(pastes.len(), 3, "{pastes:?}");
    assert!(
        pastes[0].contains("note a") && pastes[0].contains("note b"),
        "{pastes:?}"
    );
    assert!(!pastes[0].contains("the orientation"), "{pastes:?}");
    assert_eq!(pastes[1], "the orientation", "{pastes:?}");
    assert!(pastes[2].contains("note c"), "{pastes:?}");
}

#[test]
fn a_self_dependency_is_judged_by_filename_and_a_cycle_holds_every_member() {
    let directory = TestDirectory::new("order-self-cycle");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    let mut document = json!({
        "id": "other", "text": "the orientation", "queued_at": 2.0,
        "delivery_attempts": 0,
    });
    document["delivery_order"] = after("teach").unwrap();
    fs::write(root.join("inbox/teach.json"), document.to_string()).unwrap();
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-self");
    let result = drain(&fake, "w1:p-order-self", root, quick());
    assert_eq!(result.quarantined, ["other"], "{result:?}");
    assert!(result.delivered.is_empty(), "{result:?}");

    let directory = TestDirectory::new("order-cycle");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "a-1", 1.0, "a", after("b-1"));
    put(root, "b-1", 2.0, "b", after("a-1"));
    put(root, "free", 3.0, "free work", None);
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-cycle");
    let result = drain(&fake, "w1:p-order-cycle", root, quick());
    assert_eq!(result.delivered, ["free"], "{result:?}");
    assert_eq!(receipt(root, "a-1").unwrap().0["state"], "held");
    assert_eq!(receipt(root, "b-1").unwrap().0["state"], "held");
}

#[test]
fn a_journal_rerun_checks_phase_text_and_order_before_writing() {
    let stamps = EnqueueStamps {
        delivery_order: Some(DeliveryOrder::Barrier { sequence: 0 }),
        no_derived_sender: true,
        ..EnqueueStamps::default()
    };
    let notice = EnqueueStamps {
        delivery_order: Some(DeliveryOrder::Barrier { sequence: 1 }),
        no_derived_sender: true,
        ..EnqueueStamps::default()
    };
    for label in ["failed", "expired", "order", "cancelled", "processed"] {
        let directory = TestDirectory::new(&format!("order-rerun-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        let pair = [
            InternalQueueItem {
                id: "teach",
                text: "the orientation",
                stamps: &stamps,
                kind: SendKind::Orientation,
            },
            InternalQueueItem {
                id: "notice",
                text: "the fresh notice",
                stamps: &notice,
                // The fresh notice tells the lane to continue its
                // previous task, so production queues it as a brief.
                kind: SendKind::Brief,
            },
        ];
        assert_eq!(
            queue_internal_items(&target_for("w1:p-rerun"), root, &pair).unwrap(),
            [true, true]
        );
        // An exact rerun writes nothing.
        assert_eq!(
            queue_internal_items(&target_for("w1:p-rerun"), root, &pair).unwrap(),
            [false, false],
            "{label}"
        );
        match label {
            "failed" => {
                fs::rename(
                    root.join("inbox/teach.json"),
                    root.join("failed/teach.json"),
                )
                .unwrap();
                fs::remove_file(root.join("inbox/notice.json")).unwrap();
            }
            "expired" | "cancelled" => {
                let cancelled = root.join("cancelled");
                fs::create_dir_all(&cancelled).unwrap();
                fs::set_permissions(&cancelled, fs::Permissions::from_mode(0o700)).unwrap();
                let path = root.join("inbox/teach.json");
                let mut document = load_message(&path).unwrap();
                document.insert("cancel_reason".to_owned(), json!(label));
                atomic_json(&path, &Value::Object(document)).unwrap();
                fs::rename(&path, cancelled.join("teach.json")).unwrap();
                fs::remove_file(root.join("inbox/notice.json")).unwrap();
            }
            "order" => {
                let path = root.join("inbox/teach.json");
                let mut document = load_message(&path).unwrap();
                document.insert(
                    "delivery_order".to_owned(),
                    json!({"kind": "barrier", "sequence": 7}),
                );
                atomic_json(&path, &Value::Object(document)).unwrap();
                fs::remove_file(root.join("inbox/notice.json")).unwrap();
            }
            _ => {
                fs::rename(
                    root.join("inbox/teach.json"),
                    root.join("processed/teach.json"),
                )
                .unwrap();
            }
        }
        let rerun = queue_internal_items(&target_for("w1:p-rerun"), root, &pair);
        match label {
            "cancelled" => assert_eq!(rerun.unwrap(), [false, true], "{label}"),
            "processed" => assert_eq!(rerun.unwrap(), [false, false], "{label}"),
            _ => {
                let error = rerun.unwrap_err().to_string();
                assert!(error.contains("teach"), "{label}: {error}");
                assert!(
                    !root.join("inbox/notice.json").exists(),
                    "{label}: a bad rerun left half a pair"
                );
            }
        }
        if label == "failed" {
            // The operator's cancel is the escape the error names.
            cancel(root, "teach", "go without it").unwrap();
            assert_eq!(
                queue_internal_items(&target_for("w1:p-rerun"), root, &pair).unwrap(),
                [false, true]
            );
        }
    }
}

#[test]
fn a_priority_drain_brings_the_whole_dependency_chain() {
    let directory = TestDirectory::new("order-priority-chain");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "backlog", 1.0, "carried backlog", None);
    put(root, "teach", 2.0, "the orientation", after("middle"));
    put(root, "middle", 3.0, "the middle", after("goal-1"));
    put(root, "goal-1", 4.0, "/goal finish it", None);
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-chain");
    let result = drain_with_runtime_binding(
        &fake,
        &target_for("w1:p-order-chain"),
        root,
        quick(),
        &FakeRuntime::default(),
        false,
        Some("teach".to_owned()),
    )
    .unwrap();
    assert_eq!(
        result.delivered,
        ["goal-1", "middle", "teach"],
        "{result:?}"
    );
    assert_eq!(result.pending, ["backlog"], "{result:?}");
}

fn claude_order_fake(pane: &str) -> (FakeAgent, Target) {
    let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
        .on_pane(pane);
    {
        let mut state = fake.state.lock().unwrap();
        let info = state.infos.get_mut(pane).expect("fake pane");
        info.agent = Some("claude".to_owned());
        info.session_agent = Some("claude".to_owned());
    }
    let target = Target {
        session_agent: Some("claude".to_owned()),
        expected_agent: Some("claude".to_owned()),
        ..target_for(pane)
    };
    (fake, target)
}

fn expiring() -> DrainOptions {
    DrainOptions {
        pending_expiry: Some(Duration::from_secs(60)),
        ..quick()
    }
}

#[test]
fn an_archived_barriers_recheck_writes_the_archive_it_read() {
    // The recheck used to derive `failed/` from the identifier, so a
    // verdict-changing resend duplicated an acknowledged barrier and
    // transcript proof then moved the copy, leaving the archive
    // holding beside a processed record.
    let directory = TestDirectory::new("order-archived-recheck");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    put_failed(
        root,
        "failed-archive-2026-12-16",
        "teach",
        "the orientation",
        barrier(0),
    );
    let archived = root.join("failed-archive-2026-12-16/teach.json");
    let mut document = load_message(&archived).unwrap();
    document.insert("typing_began".to_owned(), json!(true));
    document.insert("inflight_at".to_owned(), json!(1.0));
    atomic_json(&archived, &Value::Object(document)).unwrap();
    let (fake, target) = claude_order_fake("w1:p-order-archived");
    fake.screen.as_ref().unwrap().leave_draft("the orientation");
    let error = send_identified_with_runtime(
        &fake,
        &target,
        root,
        "the orientation",
        expiring(),
        &FakeRuntime::default(),
        Some("teach"),
    )
    .unwrap_err();
    let archive = root.join("failed-archive-2026-12-16");
    assert!(
        error
            .to_string()
            .contains(&format!("retained under {}", archive.display())),
        "{error}"
    );
    assert!(!root.join("failed/teach.json").exists(), "no duplicate");
    let stored = load_message(&archive.join("teach.json")).unwrap();
    assert_eq!(stored["reached_target"], "proven", "{stored:?}");
    assert_eq!(
        receipt(root, "teach").unwrap().0["reached_target"],
        "proven"
    );

    // Transcript proof reclassifies that same copy, and the ancient
    // work it held drains rather than expiring.
    fake.screen.as_ref().unwrap().state().composer.clear();
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt as a user turn".to_owned());
    let result = send_identified_with_runtime(
        &fake,
        &target,
        root,
        "the orientation",
        expiring(),
        &FakeRuntime::default(),
        Some("teach"),
    )
    .unwrap();
    assert_eq!(result.delivered, ["teach"], "{result:?}");
    assert!(root.join("processed/teach.json").exists());
    assert!(!archive.join("teach.json").exists() && !root.join("failed/teach.json").exists());
    fake.state.lock().unwrap().transcript_proof = None;
    assert_eq!(
        drain_with_runtime(&fake, &target, root, expiring(), &FakeRuntime::default())
            .unwrap()
            .delivered,
        ["older"]
    );
}

#[test]
fn held_work_keeps_its_exemption_after_the_barrier_settles() {
    // Cancelling a failed barrier is meant to release the backlog. It
    // used to expire ancient carried work at the next drain, although
    // its held receipt had promised no deadline.
    let directory = TestDirectory::new("order-held-cancel");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    put_failed(root, "failed", "teach", "the orientation", barrier(0));
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-held-cancel");
    assert!(drain(&fake, "w1:p-order-held-cancel", root, expiring())
        .delivered
        .is_empty());
    let old = load_message(&root.join("inbox/older.json")).unwrap();
    assert!(old["delivery_order_held_at"].is_number(), "{old:?}");
    assert_eq!(
        cancel(root, "teach", "go without it").unwrap(),
        CancelOutcome::SetAside
    );
    let pending = receipt(root, "older").unwrap().0;
    assert_eq!(pending["state"], "pending", "{pending}");
    assert!(pending["deadline"].is_null(), "{pending}");
    // Claiming it doesn't bring the bound back: the claim keeps the
    // stamp, expiry honours it, and the receipt used to be the only
    // reader that forgot. A writer's own not_after still shows.
    fs::rename(
        root.join("inbox/older.json"),
        root.join("inflight/older.json"),
    )
    .unwrap();
    let claimed = receipt(root, "older").unwrap().0;
    assert_eq!(claimed["state"], "inflight", "{claimed}");
    assert!(claimed["deadline"].is_null(), "{claimed}");
    let mut bounded = load_message(&root.join("inflight/older.json")).unwrap();
    bounded.insert("not_after".to_owned(), json!(1_800_000_000_000u64));
    atomic_json(&root.join("inflight/older.json"), &Value::Object(bounded)).unwrap();
    assert_eq!(
        receipt(root, "older").unwrap().0["deadline"],
        1_800_000_000.0
    );
    fs::rename(
        root.join("inflight/older.json"),
        root.join("inbox/older.json"),
    )
    .unwrap();
    let mut unbound = load_message(&root.join("inbox/older.json")).unwrap();
    unbound.remove("not_after");
    atomic_json(&root.join("inbox/older.json"), &Value::Object(unbound)).unwrap();
    assert_eq!(
        drain(&fake, "w1:p-order-held-cancel", root, expiring()).delivered,
        ["older"]
    );
    assert!(!root.join("cancelled/older.json").exists());

    // A priority drain stamps the backlog it skips, and a limited
    // drain plus a blocked pane can't leave it to expire either.
    for label in ["priority", "limited"] {
        let directory = TestDirectory::new(&format!("order-held-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        put(root, "backlog", 1.0, "carried backlog", None);
        put(root, "urgent", 2.0, "the urgent prompt", None);
        put(root, "teach", 3.0, "the orientation", barrier(0));
        let pane = format!("w1:p-order-held-{label}");
        let fake = FakeAgent::with_pane(&["idle"], &pane);
        if label == "priority" {
            let result = drain_with_runtime_binding(
                &fake,
                &target_for(&pane),
                root,
                expiring(),
                &FakeRuntime::default(),
                false,
                Some("urgent".to_owned()),
            )
            .unwrap();
            assert_eq!(result.delivered, ["teach", "urgent"], "{result:?}");
        } else {
            let result = drain(
                &fake,
                &pane,
                root,
                DrainOptions {
                    max_items: Some(1),
                    ..expiring()
                },
            );
            assert_eq!(result.delivered, ["teach"], "{result:?}");
            let blocked = FakeAgent::with_pane(&["blocked"], &pane);
            assert!(drain(&blocked, &pane, root, expiring())
                .delivered
                .is_empty());
            assert!(root.join("inbox/backlog.json").exists(), "{label}");
        }
        let backlog = load_message(&root.join("inbox/backlog.json")).unwrap();
        assert!(
            backlog["delivery_order_held_at"].is_number(),
            "{label}: {backlog:?}"
        );
        assert!(
            drain(&fake, &pane, root, expiring())
                .delivered
                .contains(&"backlog".to_owned()),
            "{label}"
        );
    }

    // A barrier that settled before the stamp existed still rescues
    // the work it held, while work queued after it keeps the bound
    // and a writer's own not_after still ends stamped work.
    let directory = TestDirectory::new("order-held-legacy");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 0.0, "older work", None);
    put(root, "later", 60_000.0, "later work", None);
    put(root, "bounded", 0.0, "bounded work", None);
    let bounded = root.join("inbox/bounded.json");
    let mut document = load_message(&bounded).unwrap();
    document.insert("delivery_order_held_at".to_owned(), json!(50_000.0));
    document.insert("not_after".to_owned(), json!(1000));
    atomic_json(&bounded, &Value::Object(document)).unwrap();
    put_failed(root, "failed", "teach", "the orientation", barrier(0));
    let teach = root.join("failed/teach.json");
    let mut document = load_message(&teach).unwrap();
    document.insert("delivery_order_released_at".to_owned(), json!(50_000.0));
    atomic_json(&teach, &Value::Object(document)).unwrap();
    assert_eq!(
        expire_pending(root, Duration::from_secs(3600), 100_000_000).unwrap(),
        ["bounded", "later"]
    );
    let old = load_message(&root.join("inbox/older.json")).unwrap();
    assert_eq!(old["delivery_order_held_at"], 100_000.0, "{old:?}");
}

#[test]
fn an_attempt_bound_filing_never_qualifies_for_a_requeue() {
    // A settled empty composer judges only the latest attempt, and an
    // earlier one may have typed what has since scrolled away.
    let directory = TestDirectory::new("order-attempt-recheck");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    put_failed(root, "failed", "teach", "the orientation", barrier(0));
    let teach = root.join("failed/teach.json");
    let mut document = load_message(&teach).unwrap();
    document.insert("typing_began".to_owned(), json!(true));
    document.insert("inflight_at".to_owned(), json!(1.0));
    atomic_json(&teach, &Value::Object(document.clone())).unwrap();
    let (fake, target) = claude_order_fake("w1:p-order-attempt-recheck");
    let error = send_identified_with_runtime(
        &fake,
        &target,
        root,
        "the orientation",
        quick(),
        &FakeRuntime::default(),
        Some("teach"),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains(
            "reached the delivery-attempt bound, so a later look cannot prove \
             non-arrival: earlier attempts may have typed"
        ),
        "{error}"
    );
    assert!(teach.exists() && !root.join("inbox/teach.json").exists());

    // The same shape without the out_of_attempts words is barred too,
    // while a never-typed filing at the count still requeues.
    let mut stopped = document.clone();
    stopped.insert(
        "delivery_error".to_owned(),
        json!("delivery stopped after 3 attempts"),
    );
    assert!(attempt_bound_filing(&stopped));
    stopped.insert("possibly_submitted".to_owned(), json!(false));
    assert!(!attempt_bound_filing(&stopped));

    // Transcript proof still reclassifies the filing delivered.
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt as a user turn".to_owned());
    assert_eq!(
        send_identified_with_runtime(
            &fake,
            &target,
            root,
            "the orientation",
            quick(),
            &FakeRuntime::default(),
            Some("teach"),
        )
        .unwrap()
        .delivered,
        ["teach"]
    );
    assert!(root.join("processed/teach.json").exists());
}

#[test]
fn proof_and_requeue_settle_every_duplicate_filing_copy() {
    // Failed beside an archive, proved by the drain's own scan: the
    // scan used to rewrite the archive as queued, drop its
    // possibly-submitted flag, and swallow the transition's failure,
    // so the barrier held beside the processed record forever.
    let directory = TestDirectory::new("order-duplicate-proof");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    put_failed(root, "failed", "teach", "the orientation", barrier(0));
    put_failed(
        root,
        "failed-archive-2026-12-16",
        "teach",
        "the orientation",
        barrier(0),
    );
    for path in [
        root.join("failed/teach.json"),
        root.join("failed-archive-2026-12-16/teach.json"),
    ] {
        let mut document = load_message(&path).unwrap();
        document.insert("typing_began".to_owned(), json!(true));
        document.insert("inflight_at".to_owned(), json!(1.0));
        atomic_json(&path, &Value::Object(document)).unwrap();
    }
    let (fake, target) = claude_order_fake("w1:p-order-duplicate-proof");
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt".to_owned());
    let result =
        drain_with_runtime(&fake, &target, root, quick(), &FakeRuntime::default()).unwrap();
    assert!(result.delivered.contains(&"teach".to_owned()), "{result:?}");
    assert!(result.delivered.contains(&"older".to_owned()), "{result:?}");
    assert_eq!(
        agent_queue::queue::queue_copies_for(&QueueDirectories::new(root), "teach")
            .unwrap()
            .len(),
        1
    );
    assert!(root.join("processed/teach.json").exists());

    // Two archives requeue as the one filing they are, and the drain
    // behind the requeue isn't held by the copy it left.
    let directory = TestDirectory::new("order-duplicate-requeue");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    for lane in ["failed-archive-2026-12-16", "failed-archive-2026-12-17"] {
        let directory = root.join(lane);
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let mut document = json!({
            "id": "teach", "text": "the orientation", "queued_at": 2.0,
            "delivery_attempts": 1, "delivery_error": "blocked",
            "possibly_submitted": true, "reached_target": "proven_not",
            "reached_pane": "no",
        });
        document["delivery_order"] = barrier(0).unwrap();
        fs::write(directory.join("teach.json"), document.to_string()).unwrap();
    }
    let Some(ExistingId::Failed { path, .. }) = existing_id(root, "teach").unwrap() else {
        panic!("two archives answer as one filing");
    };
    requeue_failed_id(root, "teach", &path, &SystemRuntime::default()).unwrap();
    assert_eq!(
        agent_queue::queue::queue_copies_for(&QueueDirectories::new(root), "teach")
            .unwrap()
            .len(),
        1
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-duplicate-requeue");
    assert_eq!(
        drain(&fake, "w1:p-order-duplicate-requeue", root, quick()).delivered,
        ["teach", "older"]
    );

    // A processed record beside a holding archive needs no transcript
    // look: a resend clears the stale filing, and a pending duplicate
    // beside a proved filing isn't typed again.
    let directory = TestDirectory::new("order-duplicate-processed");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    put_failed(root, "processed", "teach", "the orientation", barrier(0));
    put_failed(
        root,
        "failed-archive-2026-12-16",
        "teach",
        "the orientation",
        barrier(0),
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-duplicate-processed");
    assert_eq!(
        drain(&fake, "w1:p-order-duplicate-processed", root, quick()).delivered,
        ["teach", "older"]
    );
    assert_eq!(
        agent_queue::queue::queue_copies_for(&QueueDirectories::new(root), "teach")
            .unwrap()
            .len(),
        1
    );

    // A same-id resend's proof settles the set in the same way.
    let directory = TestDirectory::new("order-duplicate-resend");
    let root = directory.path();
    prepare(root).unwrap();
    put_failed(root, "failed", "teach", "the orientation", barrier(0));
    put_failed(
        root,
        "failed-archive-2026-12-16",
        "teach",
        "the orientation",
        barrier(0),
    );
    for path in [
        root.join("failed/teach.json"),
        root.join("failed-archive-2026-12-16/teach.json"),
    ] {
        let mut document = load_message(&path).unwrap();
        document.insert("typing_began".to_owned(), json!(true));
        document.insert("inflight_at".to_owned(), json!(1.0));
        atomic_json(&path, &Value::Object(document)).unwrap();
    }
    let (fake, target) = claude_order_fake("w1:p-order-duplicate-resend");
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt".to_owned());
    assert_eq!(
        send_identified_with_runtime(
            &fake,
            &target,
            root,
            "the orientation",
            quick(),
            &FakeRuntime::default(),
            Some("teach"),
        )
        .unwrap()
        .delivered,
        ["teach"]
    );
    assert_eq!(
        agent_queue::queue::queue_copies_for(&QueueDirectories::new(root), "teach")
            .unwrap()
            .len(),
        1
    );

    let directory = TestDirectory::new("order-duplicate-pending-proof");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older carried work", None);
    put(root, "teach", 2.0, "the orientation", barrier(0));
    put_failed(
        root,
        "failed-archive-2026-12-16",
        "teach",
        "the orientation",
        barrier(0),
    );
    let archive = root.join("failed-archive-2026-12-16/teach.json");
    let mut document = load_message(&archive).unwrap();
    document.insert("typing_began".to_owned(), json!(true));
    document.insert("inflight_at".to_owned(), json!(1.0));
    atomic_json(&archive, &Value::Object(document)).unwrap();
    let (fake, target) = claude_order_fake("w1:p-order-duplicate-pending");
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt".to_owned());
    let result =
        drain_with_runtime(&fake, &target, root, quick(), &FakeRuntime::default()).unwrap();
    assert!(result.delivered.contains(&"older".to_owned()), "{result:?}");
    assert!(
        !fake
            .runs()
            .iter()
            .any(|run| run.contains("the orientation")),
        "proved work isn't typed again: {:?}",
        fake.runs()
    );
    assert!(root.join("processed/teach.json").exists());
    assert!(!root.join("inbox/teach.json").exists());
}

#[test]
fn a_proof_settlement_that_refuses_leaves_every_copy_unwritten() {
    let directory = TestDirectory::new("order-duplicate-conflict");
    let root = directory.path();
    prepare(root).unwrap();
    put_failed(root, "failed", "teach", "the orientation", barrier(0));
    put_failed(
        root,
        "failed-archive-2026-12-16",
        "teach",
        "a different prompt",
        barrier(0),
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-order-duplicate-conflict");
    fake.state.lock().unwrap().transcript_proof =
        Some("the fake transcript records the prompt".to_owned());
    let error = drain_with_runtime(
        &fake,
        &target_for("w1:p-order-duplicate-conflict"),
        root,
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("disagree on text"), "{error}");
    // Wholesale, before a rewrite: the archive still says what it said,
    // so a later scan can try it once an operator settles the pair.
    let archive = load_message(&root.join("failed-archive-2026-12-16/teach.json")).unwrap();
    assert_eq!(archive["possibly_submitted"], true);
    assert!(!archive.contains_key("transcript_proof"));
    assert!(!root.join("processed/teach.json").exists());

    // A requeue beside a claim refuses by name in the same way; a
    // pending copy beside the filing heals into it instead, which
    // the resend tests below drive through a real send.
    let directory = TestDirectory::new("order-duplicate-requeue-refusal");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "teach", 2.0, "the orientation", barrier(0));
    fs::rename(
        root.join("inbox/teach.json"),
        root.join("inflight/teach.json"),
    )
    .unwrap();
    put_failed(root, "failed", "teach", "the orientation", barrier(0));
    let error = requeue_failed_id(
        root,
        "teach",
        &root.join("failed/teach.json"),
        &SystemRuntime::default(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("outside its failed filings"),
        "{error}"
    );
}

#[test]
fn receipts_ask_the_settled_barrier_question_expiry_asks() {
    let directory = TestDirectory::new("order-legacy-receipt");
    let root = directory.path();
    prepare(root).unwrap();
    // A barrier settled before held stamps existed, with unstamped
    // work queued on both sides of it.
    let mut settled = json!({
        "id": "teach", "text": "the orientation", "queued_at": 900.0,
        "confirmed_at": 5000.0,
    });
    settled["delivery_order"] = barrier(0).unwrap();
    fs::write(root.join("processed/teach.json"), settled.to_string()).unwrap();
    put(root, "legacy", 1000.0, "carried work", None);
    put(root, "later", 6000.0, "later work", None);
    assert_eq!(
        receipt(root, "legacy").unwrap().0["deadline"],
        Value::Null,
        "expiry would rescue it, so the receipt promises no bound"
    );
    assert!(receipt(root, "later").unwrap().0["deadline"].is_number());

    // The exemption doesn't end at the claim, stamped or legacy.
    for (id, queued_at, stamped) in [
        ("claimed-stamped", 6000.0, true),
        ("claimed-legacy", 1000.0, false),
        ("claimed-later", 6000.0, false),
    ] {
        let mut document = json!({
            "id": id, "text": "work", "queued_at": queued_at,
            "inflight_from": "inbox", "paste_tracking": true,
        });
        if stamped {
            document["delivery_order_held_at"] = json!(6500.0);
        }
        fs::write(
            root.join(format!("inflight/{id}.json")),
            document.to_string(),
        )
        .unwrap();
        let deadline = &receipt(root, id).unwrap().0["deadline"];
        if id == "claimed-later" {
            assert!(deadline.is_number(), "{id}");
        } else {
            assert_eq!(*deadline, Value::Null, "{id}");
        }
    }

    // An attempt-bound filing's resend can prove arrival and no more.
    put_failed(root, "failed", "bound", "bound work", barrier(0));
    let (bound, _) = receipt(root, "bound").unwrap();
    let resend = bound["resend"].as_str().unwrap();
    assert!(
        resend.contains("never requeue it") && resend.contains("cancel verb"),
        "{resend}"
    );
    // Beside a journal that recheck waits for the rerun, while the
    // cancel in the holding suffix still works.
    let (bound, _, _) = receipt_for(root, "bound", ReceiptContext::Journal).unwrap();
    let resend = bound["resend"].as_str().unwrap();
    assert!(
        resend.contains("once the journal completes, a same-id resend can only")
            && resend.contains("never requeue it")
            && resend.contains("works beside the journal"),
        "{resend}"
    );
}

fn plant_copy(root: &Path, lane: &str, id: &str, mut document: Value) {
    let directory = root.join(lane);
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    if document.get("id").is_none() {
        document["id"] = json!(id);
    }
    fs::write(directory.join(format!("{id}.json")), document.to_string()).unwrap();
}

fn copy_document(text: &str, order: Option<Value>) -> Value {
    let mut document = json!({"text": text, "queued_at": 2.0, "delivery_attempts": 0});
    if let Some(order) = order {
        document["delivery_order"] = order;
    }
    document
}

fn unsafe_filing(text: &str, order: Option<Value>) -> Value {
    let mut document = copy_document(text, order);
    document["delivery_attempts"] = json!(1);
    document["possibly_submitted"] = json!(true);
    document["typing_began"] = json!(true);
    document["paste_written_at"] = json!(2.0);
    document["delivery_error"] = json!("possibly submitted");
    document["reached_target"] = json!("unproven");
    document["reached_pane"] = json!("yes");
    document
}

fn lanes_holding(root: &Path, id: &str) -> Vec<String> {
    let mut lanes: Vec<String> = fs::read_dir(root)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().join(format!("{id}.json")).exists())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    lanes.sort();
    lanes
}

#[test]
fn a_pending_duplicate_of_typed_work_settles_or_holds_never_types() {
    // A processed record settles the set, barrier and ordinary
    // alike, and the work around it goes in the same drain.
    for (label, order) in [("barrier", barrier(0)), ("ordinary", None)] {
        let directory = TestDirectory::new(&format!("dup-processed-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        put(root, "older", 1.0, "older work", None);
        plant_copy(
            root,
            "inbox",
            "teach",
            copy_document("the orientation", order.clone()),
        );
        let mut processed = copy_document("the orientation", order);
        processed["confirmed_at"] = json!(3.0);
        plant_copy(root, "processed", "teach", processed);
        let fake = FakeAgent::with_pane(&["idle"], &format!("w1:p-dup-proc-{label}"));
        let result = drain(&fake, &format!("w1:p-dup-proc-{label}"), root, quick());
        assert_eq!(fake.runs(), ["older work"], "{label}: {result:?}");
        assert_eq!(result.reclassified, ["teach"], "{label}");
        assert!(result.delivered.contains(&"teach".to_owned()), "{label}");
        assert_eq!(lanes_holding(root, "teach"), ["processed"], "{label}");
    }

    // A clean claim beside a failed barrier doesn't come back to
    // pending: recovery consolidates it into the filing, and the
    // queue stays held rather than typing the teaching again.
    let directory = TestDirectory::new("dup-never-typed");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    let mut claim = copy_document("the orientation", barrier(0));
    claim["paste_tracking"] = json!(true);
    claim["inflight_from"] = json!("inbox");
    plant_copy(root, "inflight", "teach", claim);
    plant_copy(
        root,
        "failed",
        "teach",
        unsafe_filing("the orientation", barrier(0)),
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-dup-never");
    let result = drain(&fake, "w1:p-dup-never", root, quick());
    assert!(fake.runs().is_empty(), "{result:?}");
    assert_eq!(result.pending, ["older"]);
    assert_eq!(lanes_holding(root, "teach"), ["failed"]);

    // An ordinary decisive filing holds just its own prompt, in words
    // the result names; ordinary work passes it. An unsafe archive
    // does the same, and a pending barrier beside its holding filing
    // ranks as the filing, so nothing behind it goes either.
    for (label, lane, order, older_goes) in [
        ("failed", "failed", None, true),
        ("unsafe-archive", "failed-archive-1", None, true),
        ("failed-barrier", "failed", barrier(0), false),
    ] {
        let directory = TestDirectory::new(&format!("dup-held-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        put(root, "older", 1.0, "older work", None);
        plant_copy(
            root,
            "inbox",
            "teach",
            copy_document("the orientation", order.clone()),
        );
        plant_copy(root, lane, "teach", unsafe_filing("the orientation", order));
        let fake = FakeAgent::with_pane(&["idle"], &format!("w1:p-dup-{label}"));
        let result = drain(&fake, &format!("w1:p-dup-{label}"), root, quick());
        assert_eq!(result.outcome, QueueOutcome::Pending, "{label}: {result:?}");
        assert_eq!(
            fake.runs(),
            if older_goes {
                vec!["older work"]
            } else {
                Vec::new()
            },
            "{label}"
        );
        assert!(result.pending.contains(&"teach".to_owned()), "{label}");
        let blocked = result.blocked.as_deref().unwrap_or_default();
        assert!(
            blocked.contains(&format!(
                "held by duplicate queue copies: teach also stands filed failed ({}), so \
                 this drain won't type its pending copy; resend under the same id to \
                 recheck arrival, or cancel it with the Rust edition's cancel verb",
                root.join(lane).join("teach.json").display()
            )),
            "{label}: {blocked}"
        );
        if !older_goes {
            assert!(blocked.contains("held by delivery order"), "{blocked}");
        }
    }

    // A safe archive doesn't bar a fresh copy, and the delivery
    // consolidates it away.
    let directory = TestDirectory::new("dup-safe-archive");
    let root = directory.path();
    prepare(root).unwrap();
    plant_copy(
        root,
        "inbox",
        "teach",
        copy_document("the orientation", None),
    );
    let mut archive = copy_document("the orientation", None);
    archive["delivery_error"] = json!("blocked: nothing was typed");
    archive["reached_target"] = json!("proven_not");
    plant_copy(root, "failed-archive-1", "teach", archive);
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-dup-safe");
    let result = drain(&fake, "w1:p-dup-safe", root, quick());
    assert_eq!(fake.runs(), ["the orientation"], "{result:?}");
    assert_eq!(lanes_holding(root, "teach"), ["processed"]);

    // A live claim holds its pending copy without stopping the drain,
    // and a tombstone beside a filing is still the escape.
    let directory = TestDirectory::new("dup-inflight");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    plant_copy(
        root,
        "inbox",
        "teach",
        copy_document("the orientation", None),
    );
    plant_copy(
        root,
        "inflight",
        "teach",
        copy_document("the orientation", None),
    );
    let _claim = agent_queue::queue::take_claim_lock(
        &QueueDirectories::new(root),
        std::ffi::OsStr::new("teach.json"),
    )
    .unwrap()
    .unwrap();
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-dup-inflight");
    let result = drain(&fake, "w1:p-dup-inflight", root, quick());
    assert_eq!(fake.runs(), ["older work"], "{result:?}");
    assert!(
        result
            .blocked
            .as_deref()
            .is_some_and(|why| why.contains("also stands in flight")
                && why.contains("wait for that claim to settle, then drain again")),
        "{result:?}"
    );
    drop(_claim);

    let directory = TestDirectory::new("dup-cancel-escape");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    plant_copy(
        root,
        "inbox",
        "teach",
        copy_document("the orientation", None),
    );
    plant_copy(
        root,
        "failed",
        "teach",
        unsafe_filing("the orientation", None),
    );
    plant_copy(
        root,
        "cancel",
        "teach",
        json!({"reason": "go without it", "cancelled_at": 4.0}),
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-dup-cancel");
    let result = drain(&fake, "w1:p-dup-cancel", root, quick());
    assert_eq!(fake.runs(), ["older work"], "{result:?}");
    assert_eq!(result.cancelled, ["teach"]);
    assert_eq!(lanes_holding(root, "teach"), ["cancelled", "failed"]);
}

#[test]
fn two_pending_lanes_merge_once_and_a_duplicate_candidate_ends_a_batch() {
    // Canonical lane, seen where a refusing pane leaves the copy: an
    // ordering item in inbox/, anything else that needed v2 in v2.
    for (label, order, canonical) in [
        ("ordinary", None, "inbox.v2"),
        ("barrier", barrier(0), "inbox"),
    ] {
        let directory = TestDirectory::new(&format!("dup-two-lanes-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        plant_copy(
            root,
            "inbox",
            "teach",
            copy_document("the orientation", order.clone()),
        );
        let mut v2 = copy_document("the orientation", order);
        v2["delivery_attempts"] = json!(1);
        plant_copy(root, "inbox.v2", "teach", v2);
        let fake = FakeAgent::with_pane(&["blocked"], &format!("w1:p-dup-lanes-{label}"));
        let result = drain(&fake, &format!("w1:p-dup-lanes-{label}"), root, quick());
        assert_eq!(
            lanes_holding(root, "teach"),
            [canonical],
            "{label}: {result:?}"
        );
        assert_eq!(result.pending, ["teach"], "{label}");
        assert_eq!(
            load_message(&root.join(canonical).join("teach.json")).unwrap()["delivery_attempts"],
            1,
            "{label}: the merged record keeps the careful count"
        );
        // And it types once when the pane frees, with no ENOENT after.
        let idle = FakeAgent::with_pane(&["idle"], &format!("w1:p-dup-lanes-{label}"));
        assert_eq!(
            drain(&idle, &format!("w1:p-dup-lanes-{label}"), root, quick()).delivered,
            ["teach"],
            "{label}"
        );
        assert_eq!(lanes_holding(root, "teach"), ["processed"], "{label}");
    }

    // Two lanes that merge into an ordering item carrying a deadline
    // refuse by name with nothing moved, as a disagreeing or torn
    // duplicate does.
    for label in ["order-deadline", "disagree", "torn"] {
        let directory = TestDirectory::new(&format!("dup-refuse-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        put(root, "older", 1.0, "older work", None);
        match label {
            "order-deadline" => {
                plant_copy(
                    root,
                    "inbox",
                    "teach",
                    copy_document("the orientation", barrier(0)),
                );
                let mut v2 = copy_document("the orientation", barrier(0));
                v2["not_after"] = json!(9_999_999_999_999_u64);
                plant_copy(root, "inbox.v2", "teach", v2);
            }
            "disagree" => {
                plant_copy(
                    root,
                    "inbox",
                    "teach",
                    copy_document("the orientation", None),
                );
                let mut filing = copy_document("a different prompt", None);
                filing["delivery_error"] = json!("blocked");
                plant_copy(root, "failed", "teach", filing);
            }
            _ => {
                plant_copy(
                    root,
                    "inbox",
                    "teach",
                    copy_document("the orientation", None),
                );
                let archive = root.join("failed-archive-1");
                fs::create_dir_all(&archive).unwrap();
                fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
                fs::write(archive.join("teach.json"), "{torn").unwrap();
            }
        }
        let before = lanes_holding(root, "teach");
        let fake = FakeAgent::with_pane(&["idle"], &format!("w1:p-dup-refuse-{label}"));
        let error = drain_with_runtime(
            &fake,
            &target_for(&format!("w1:p-dup-refuse-{label}")),
            root,
            quick(),
            &FakeRuntime::default(),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(lanes_holding(root, "teach"), before, "{label}: {error}");
        assert!(
            !fake.runs().iter().any(|run| run.contains("orientation")),
            "{label}: {error}"
        );
        if label == "order-deadline" {
            assert!(
                error.contains("merge into a delivery_order item carrying not_after")
                    && error.contains("nothing was moved"),
                "{error}"
            );
        } else if label == "disagree" {
            assert!(error.contains("disagree on text"), "{error}");
        }
    }

    // A duplicated candidate ends a working batch and takes its own
    // turn, even when that turn finds it clear beside a safe archive.
    let directory = TestDirectory::new("dup-batch");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "note-a", 1.0, "[from a via agentctl] note a", None);
    put(root, "note-b", 2.0, "[from b via agentctl] note b", None);
    let mut teach = copy_document("the orientation", None);
    teach["queued_at"] = json!(3.0);
    plant_copy(root, "inbox", "teach", teach);
    let mut archive = copy_document("the orientation", None);
    archive["delivery_error"] = json!("blocked: nothing was typed");
    archive["reached_target"] = json!("proven_not");
    plant_copy(root, "failed-archive-1", "teach", archive);
    let screen = crate::submission::fake::FakeScreen::new("claude", true);
    let (fake, target) = working_claude(screen);
    let fake = fake.on_pane("w1:p-dup-batch");
    let target = Target {
        pane_id: Some("w1:p-dup-batch".to_owned()),
        ..target
    };
    let result = drain_with_runtime(
        &fake,
        &target,
        root,
        while_working_batched(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(
        result.delivered,
        ["note-a", "note-b", "teach"],
        "{result:?}"
    );
    let pastes = fake.screen.as_ref().unwrap().state().pastes.clone();
    assert_eq!(pastes.len(), 2, "{pastes:?}");
    assert!(!pastes[0].contains("the orientation"), "{pastes:?}");
    assert_eq!(lanes_holding(root, "teach"), ["processed"]);
}

#[test]
fn a_copy_arriving_during_readiness_doesnt_bypass_the_attempt_bound() {
    // The bound was checked before the lock dropped and never again,
    // so a second lane merging a spent count in during the wait typed
    // a prompt whose earlier attempts may already have typed it. The
    // same document standing at its turn files possibly submitted,
    // and Python answers the racing shape in these same words.
    type Arrival = Box<dyn FnOnce(&Path) + Send>;
    struct ArrivingRuntime {
        root: PathBuf,
        millis: AtomicU64,
        act: Mutex<Option<Arrival>>,
    }
    impl AgentRuntime for ArrivingRuntime {
        fn monotonic(&self) -> Duration {
            Duration::from_millis(self.millis.load(AtomicOrdering::SeqCst))
        }
        fn sleep(&self, duration: Duration) {
            if let Some(act) = self.act.lock().unwrap().take() {
                act(&self.root);
            }
            self.millis.fetch_add(
                u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                AtomicOrdering::SeqCst,
            );
            std::thread::yield_now();
        }
    }
    fn racing(
        label: &str,
        order: Option<Value>,
        max_attempts: u64,
        act: impl FnOnce(&Path) + Send + 'static,
    ) -> (TestDirectory, FakeAgent, QueueResult) {
        let directory = TestDirectory::new(&format!("dup-race-attempts-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        plant_copy(
            root,
            "inbox",
            "teach",
            copy_document("the orientation", order),
        );
        put(root, "later", 9.0, "later work", None);
        let pane = format!("w1:p-dup-race-{label}");
        // Working for the first looks, so the wait sleeps without the
        // queue lock, then idle for good.
        let fake = FakeAgent::with_pane(
            &["working"; 12]
                .iter()
                .copied()
                .chain(["idle"])
                .collect::<Vec<_>>(),
            &pane,
        );
        let runtime = ArrivingRuntime {
            root: root.to_owned(),
            millis: AtomicU64::new(0),
            act: Mutex::new(Some(Box::new(act))),
        };
        let result = drain_with_runtime(
            &fake,
            &target_for(&pane),
            root,
            DrainOptions {
                ready_timeout: Duration::from_secs(30),
                idle_only: true,
                max_attempts,
                ..DrainOptions::default()
            },
            &runtime,
        )
        .unwrap();
        (directory, fake, result)
    }
    fn second_lane(attempts: u64, order: Option<Value>) -> impl FnOnce(&Path) {
        move |root: &Path| {
            let mut v2 = copy_document("the orientation", order);
            v2["delivery_attempts"] = json!(attempts);
            v2["tui_delivery_attempts"] = json!(attempts);
            plant_copy(root, "inbox.v2", "teach", v2);
        }
    }

    // At the queue's own bound the merged prompt files, and the work
    // behind an ordinary filing goes on in the same drain.
    let (directory, fake, result) =
        racing("spent", None, DEFAULT_MAX_ATTEMPTS, second_lane(99, None));
    let root = directory.path();
    assert_eq!(fake.runs(), ["later work"], "{result:?}");
    assert_eq!(result.quarantined, ["teach"], "{result:?}");
    assert_eq!(result.delivered, ["later"], "{result:?}");
    assert_eq!(result.outcome, QueueOutcome::PossiblySubmitted);
    assert!(result.blocked.is_none(), "{result:?}");
    assert_eq!(lanes_holding(root, "teach"), ["failed"]);
    let filed = load_message(&root.join("failed/teach.json")).unwrap();
    assert_eq!(
        filed["delivery_error"],
        "out_of_attempts: message teach reached the maximum delivery-attempt \
         count (99 >= 3); it will not be retried",
        "{filed:?}"
    );
    assert_eq!(filed["possibly_submitted"], true);
    assert_eq!(filed["delivery_attempts"], 99);

    // A caller's smaller budget keeps it pending at its canonical
    // copy and stops the drain, rather than typing or reading done.
    let (directory, fake, result) = racing("budget", None, 2, second_lane(2, None));
    let root = directory.path();
    assert!(fake.runs().is_empty(), "{result:?}");
    assert_eq!(result.outcome, QueueOutcome::Pending);
    assert_eq!(result.blocked_id.as_deref(), Some("teach"));
    assert_eq!(
        result.blocked.as_deref(),
        Some(
            "message teach reached the maximum delivery-attempt count (2 >= 2); \
             retained pending"
        ),
        "{result:?}"
    );
    assert_eq!(lanes_holding(root, "teach"), ["inbox.v2"]);
    let standing = load_message(&root.join("inbox.v2/teach.json")).unwrap();
    assert_eq!(standing["delivery_state"], "pending");
    assert_eq!(standing["delivery_error"], json!(result.blocked));

    // A barrier filed this way keeps holding the queue behind it.
    let (directory, fake, result) = racing(
        "barrier",
        barrier(0),
        DEFAULT_MAX_ATTEMPTS,
        second_lane(99, barrier(0)),
    );
    assert!(fake.runs().is_empty(), "{result:?}");
    assert_eq!(lanes_holding(directory.path(), "teach"), ["failed"]);
    assert_eq!(result.pending, ["later"], "{result:?}");
    assert_eq!(result.outcome, QueueOutcome::Pending);
    assert!(
        result.blocked.as_deref().is_some_and(
            |why| why.contains("held by delivery order: later waits for barrier prompt teach")
        ),
        "{result:?}"
    );

    // Retirement still wins over the bound, as at the turn: a merged
    // copy whose own deadline passed goes aside untyped, not filed
    // as though its attempts had run out.
    let (directory, fake, result) = racing("expired", None, DEFAULT_MAX_ATTEMPTS, |root| {
        let mut v2 = copy_document("the orientation", None);
        v2["delivery_attempts"] = json!(99);
        v2["not_after"] = json!(1000_u64);
        plant_copy(root, "inbox.v2", "teach", v2);
    });
    assert_eq!(fake.runs(), ["later work"], "{result:?}");
    assert_eq!(result.cancelled, ["teach"], "{result:?}");
    assert!(result.quarantined.is_empty(), "{result:?}");
    assert_eq!(lanes_holding(directory.path(), "teach"), ["cancelled"]);

    // A count that isn't a count quarantines the raw bytes. The merge
    // keeps a valid count beside an invalid one, so this shape edits
    // the lone copy the way a hand edit during the wait would.
    let (directory, fake, result) = racing("invalid", None, DEFAULT_MAX_ATTEMPTS, |root| {
        let mut document = copy_document("the orientation", None);
        document["delivery_attempts"] = json!("many");
        plant_copy(root, "inbox", "teach", document);
    });
    let root = directory.path();
    assert_eq!(fake.runs(), ["later work"], "{result:?}");
    assert_eq!(result.quarantined, ["teach"], "{result:?}");
    assert_eq!(lanes_holding(root, "teach"), ["failed"]);
    let sidecar: Value =
        serde_json::from_str(&fs::read_to_string(root.join("failed/teach.json.error")).unwrap())
            .unwrap();
    assert_eq!(sidecar["outcome"], "invalid_message", "{sidecar}");
    assert!(
        sidecar["error"]
            .as_str()
            .is_some_and(|why| why.contains("invalid nonnegative integer delivery_attempts")),
        "{sidecar}"
    );
}

#[test]
fn expiry_never_mislabels_an_aged_duplicate() {
    // Aged and already delivered: expiry settles it and the drain
    // counts it, rather than ending it as untyped work.
    let directory = TestDirectory::new("dup-expiry-processed");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", unix_seconds(), "older work", None);
    plant_copy(
        root,
        "inbox",
        "teach",
        copy_document("the orientation", None),
    );
    plant_copy(
        root,
        "processed",
        "teach",
        copy_document("the orientation", None),
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-dup-expiry-proc");
    let result = drain(&fake, "w1:p-dup-expiry-proc", root, expiring());
    assert!(result.cancelled.is_empty(), "{result:?}");
    assert_eq!(result.reclassified, ["teach"]);
    assert_eq!(fake.runs(), ["older work"]);

    // Aged and filed: the claim holds it by name, and expiry doesn't
    // set it aside first. A retired aged copy keeps its own reason.
    for (label, lane, document) in [
        ("filed", "failed", unsafe_filing("the orientation", None)),
        (
            "retired",
            "cancel",
            json!({"reason": "go without it", "cancelled_at": 4.0}),
        ),
    ] {
        let directory = TestDirectory::new(&format!("dup-expiry-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        plant_copy(
            root,
            "inbox",
            "teach",
            copy_document("the orientation", None),
        );
        plant_copy(root, lane, "teach", document);
        assert!(
            expire_pending(root, Duration::from_secs(60), now_millis())
                .unwrap()
                .is_empty(),
            "{label}"
        );
        assert!(root.join("inbox/teach.json").exists(), "{label}");
    }

    // Clear shapes still expire once, at the canonical copy.
    for label in ["two-lanes", "safe-archive"] {
        let directory = TestDirectory::new(&format!("dup-expiry-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        plant_copy(
            root,
            "inbox",
            "teach",
            copy_document("the orientation", None),
        );
        if label == "two-lanes" {
            plant_copy(
                root,
                "inbox.v2",
                "teach",
                copy_document("the orientation", None),
            );
        } else {
            let mut archive = copy_document("the orientation", None);
            archive["delivery_error"] = json!("blocked: nothing was typed");
            archive["reached_target"] = json!("proven_not");
            plant_copy(root, "failed-archive-1", "teach", archive);
        }
        assert_eq!(
            expire_pending(root, Duration::from_secs(60), now_millis()).unwrap(),
            ["teach"],
            "{label}"
        );
        assert!(root.join("cancelled/teach.json").exists(), "{label}");
        assert!(!root.join("inbox/teach.json").exists(), "{label}");
        assert!(!root.join("inbox.v2/teach.json").exists(), "{label}");
    }
}

#[test]
fn a_resend_reads_every_phase_pair_in_one_precedence() {
    fn name(existing: &Option<ExistingId>) -> &'static str {
        match existing {
            None => "none",
            Some(ExistingId::Delivered) => "delivered",
            Some(ExistingId::Pending) => "pending",
            Some(ExistingId::Inflight) => "inflight",
            Some(ExistingId::Failed { .. }) => "failed",
            Some(ExistingId::Cancelled(_)) => "cancelled",
        }
    }
    fn plant(root: &Path, lane: &str) {
        let mut document = copy_document("the orientation", None);
        match lane {
            "failed" | "failed-archive-1" => document = unsafe_filing("the orientation", None),
            "cancelled" => {
                document["cancel_reason"] = json!("cancelled");
                document["cancel_detail"] = json!("go without it");
            }
            _ => {}
        }
        plant_copy(root, lane, "teach", document);
    }
    // Every pair of phases, plus both pending lanes: a claim, then a
    // processed record, then a decisive filing, then a retirement.
    for (lanes, expected) in [
        (vec!["inbox", "inflight"], "inflight"),
        (vec!["inbox", "processed"], "delivered"),
        (vec!["inbox", "failed"], "failed"),
        (vec!["inbox", "cancelled"], "cancelled"),
        (vec!["inflight", "processed"], "inflight"),
        (vec!["inflight", "failed"], "inflight"),
        (vec!["inflight", "cancelled"], "inflight"),
        (vec!["processed", "failed"], "delivered"),
        (vec!["processed", "cancelled"], "delivered"),
        (vec!["failed", "cancelled"], "failed"),
        (vec!["inbox", "inbox.v2"], "pending"),
        (vec!["inbox", "failed-archive-1"], "failed"),
        (vec!["processed", "failed-archive-1"], "delivered"),
        (vec!["failed-archive-1"], "none"),
    ] {
        let directory = TestDirectory::new(&format!("dup-pair-{}", lanes.join("-")));
        let root = directory.path();
        prepare(root).unwrap();
        for lane in &lanes {
            plant(root, lane);
        }
        assert_eq!(
            name(&existing_id(root, "teach").unwrap()),
            expected,
            "{lanes:?}"
        );
    }
    // Archives by their safety, a torn lone archive, and sets that
    // refuse: ordinary archives alone stay acknowledged, a barrier
    // archive still answers, and a safe archive beside live work
    // doesn't outrank it.
    let safe = || {
        let mut document = copy_document("the orientation", None);
        document["delivery_error"] = json!("blocked: nothing was typed");
        document["reached_target"] = json!("proven_not");
        document
    };
    for (label, setup, expected) in [
        ("barrier-archive", 0, "failed"),
        ("safe-pending", 1, "pending"),
        ("safe-cancelled", 2, "cancelled"),
        ("torn-archive", 3, "none"),
    ] {
        let directory = TestDirectory::new(&format!("dup-archive-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        match setup {
            0 => plant_copy(
                root,
                "failed-archive-1",
                "teach",
                unsafe_filing("the orientation", barrier(0)),
            ),
            1 => {
                plant_copy(root, "failed-archive-1", "teach", safe());
                plant(root, "inbox");
            }
            2 => {
                plant_copy(root, "failed-archive-1", "teach", safe());
                plant(root, "cancelled");
            }
            _ => {
                let archive = root.join("failed-archive-1");
                fs::create_dir_all(&archive).unwrap();
                fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
                fs::write(archive.join("teach.json"), "{torn").unwrap();
            }
        }
        assert_eq!(
            name(&existing_id(root, "teach").unwrap()),
            expected,
            "{label}"
        );
        if label == "safe-pending" {
            let (receipt, _) = receipt(root, "teach").unwrap();
            assert_eq!(receipt["state"], "pending", "{receipt}");
            assert_eq!(
                receipt["record"],
                root.join("inbox/teach.json").display().to_string()
            );
        }
        if label == "barrier-archive" {
            let (receipt, _) = receipt(root, "teach").unwrap();
            assert_eq!(receipt["state"], "failed", "{receipt}");
            assert_eq!(receipt["acknowledged"], true, "{receipt}");
        }
    }
    for label in ["torn-duplicate", "disagree"] {
        let directory = TestDirectory::new(&format!("dup-existing-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        plant(root, "inbox");
        if label == "torn-duplicate" {
            fs::write(root.join("failed/teach.json"), "{torn").unwrap();
        } else {
            plant_copy(
                root,
                "failed",
                "teach",
                unsafe_filing("a different prompt", None),
            );
        }
        assert!(existing_id(root, "teach").is_err(), "{label}");
    }
    // Ordinary archives alone stay acknowledged before any merge,
    // so copies a merge would refuse still leave the id free for a
    // fresh send, exactly as the other edition answers them.
    let directory = TestDirectory::new("dup-archives-disagree");
    let root = directory.path();
    prepare(root).unwrap();
    let mut first = unsafe_filing("the orientation", None);
    first["send_kind"] = json!("brief");
    plant_copy(root, "failed-archive-1", "teach", first);
    let mut second = unsafe_filing("a different prompt", None);
    second["send_kind"] = json!("orientation");
    plant_copy(root, "failed-archive-2", "teach", second);
    assert_eq!(name(&existing_id(root, "teach").unwrap()), "none");
    // A lone archive naming another prompt isn't torn forensic
    // material, though: it refuses by name.
    let directory = TestDirectory::new("dup-archive-misnamed");
    let root = directory.path();
    prepare(root).unwrap();
    let mut misnamed = unsafe_filing("the orientation", None);
    misnamed["id"] = json!("other");
    plant_copy(root, "failed-archive-1", "teach", misnamed);
    assert!(existing_id(root, "teach")
        .unwrap_err()
        .to_string()
        .contains("different message id"),);
    // Internal work counts any filing, safe archive included, and a
    // processed copy beside one is done for the caller to settle.
    let directory = TestDirectory::new("dup-internal");
    let root = directory.path();
    prepare(root).unwrap();
    let stamps = EnqueueStamps {
        no_derived_sender: true,
        ..EnqueueStamps::default()
    };
    let item = InternalQueueItem {
        id: "teach",
        text: "the orientation",
        stamps: &stamps,
        kind: SendKind::Orientation,
    };
    let mut archive = copy_document("the orientation", None);
    archive["delivery_error"] = json!("blocked");
    archive["reached_target"] = json!("proven_not");
    plant_copy(root, "failed-archive-1", "teach", archive.clone());
    let directories = QueueDirectories::new(root);
    assert!(
        internal_item_standing(&directories, &item).is_err(),
        "any filing counts"
    );
    plant_copy(
        root,
        "processed",
        "teach",
        copy_document("the orientation", None),
    );
    assert!(internal_item_standing(&directories, &item).unwrap());
}

#[test]
fn a_resend_settles_or_heals_the_pending_copy_it_finds() {
    // Processed beside a filing: delivered, with the filing gone, in
    // both the draining and the queue-only answer.
    for label in ["draining", "queue-only"] {
        let directory = TestDirectory::new(&format!("dup-resend-proc-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        plant_copy(
            root,
            "processed",
            "teach",
            copy_document("the orientation", barrier(0)),
        );
        plant_copy(
            root,
            "failed",
            "teach",
            unsafe_filing("the orientation", barrier(0)),
        );
        let result = if label == "draining" {
            let (fake, target) = claude_order_fake("w1:p-dup-resend-proc");
            send_identified_with_runtime(
                &fake,
                &target,
                root,
                "the orientation",
                quick(),
                &FakeRuntime::default(),
                Some("teach"),
            )
            .unwrap()
        } else {
            queue_identified_managed(
                &target(),
                root,
                "the orientation",
                None,
                None,
                Some("teach"),
                &EnqueueStamps::default(),
                SendKind::Orientation,
            )
            .unwrap()
        };
        assert_eq!(result.delivered, ["teach"], "{label}");
        assert_eq!(lanes_holding(root, "teach"), ["processed"], "{label}");
    }

    // Transcript proof beside a pending copy settles the set, and a
    // proven non-arrival heals that copy into the one requeued prompt
    // this send then types once.
    for label in ["proof", "proven-not"] {
        let directory = TestDirectory::new(&format!("dup-resend-{label}"));
        let root = directory.path();
        prepare(root).unwrap();
        plant_copy(
            root,
            "inbox.v2",
            "teach",
            copy_document("the orientation", None),
        );
        let mut filing = unsafe_filing("the orientation", None);
        filing["inflight_at"] = json!(1.0);
        if label == "proven-not" {
            filing["reached_target"] = json!("proven_not");
            filing["reached_pane"] = json!("no");
            filing["reached_pane_evidence"] = json!("nothing was typed");
            filing.as_object_mut().unwrap().remove("paste_written_at");
        }
        plant_copy(root, "failed", "teach", filing);
        let (fake, target) = claude_order_fake(&format!("w1:p-dup-resend-{label}"));
        if label == "proof" {
            fake.state.lock().unwrap().transcript_proof =
                Some("the fake transcript records the prompt".to_owned());
        }
        let result = send_identified_with_runtime(
            &fake,
            &target,
            root,
            "the orientation",
            quick(),
            &FakeRuntime::default(),
            Some("teach"),
        )
        .unwrap();
        assert_eq!(result.delivered, ["teach"], "{label}: {result:?}");
        assert_eq!(lanes_holding(root, "teach"), ["processed"], "{label}");
        let submitted = fake.screen.as_ref().unwrap().state().submitted.clone();
        assert_eq!(
            submitted.len(),
            usize::from(label == "proven-not"),
            "{label}: {submitted:?}"
        );
        if label == "proven-not" {
            assert_eq!(
                load_message(&root.join("processed/teach.json")).unwrap()["requeues"],
                1
            );
        }
    }

    // A cancelled copy outranks pending, and a claim beside a filing
    // refuses a direct requeue with its remedy named.
    let directory = TestDirectory::new("dup-resend-cancelled");
    let root = directory.path();
    prepare(root).unwrap();
    plant_copy(
        root,
        "inbox",
        "teach",
        copy_document("the orientation", None),
    );
    let mut cancelled = copy_document("the orientation", None);
    cancelled["cancel_reason"] = json!("cancelled");
    cancelled["cancel_detail"] = json!("go without it");
    plant_copy(root, "cancelled", "teach", cancelled);
    let error = queue_identified_managed(
        &target(),
        root,
        "the orientation",
        None,
        None,
        Some("teach"),
        &EnqueueStamps::default(),
        SendKind::Orientation,
    )
    .unwrap_err();
    assert!(error.to_string().contains("set aside untyped"), "{error}");

    plant_copy(
        root,
        "failed",
        "teach",
        unsafe_filing("the orientation", None),
    );
    plant_copy(
        root,
        "inflight",
        "teach",
        copy_document("the orientation", None),
    );
    let error = requeue_failed_id(
        root,
        "teach",
        &root.join("failed/teach.json"),
        &SystemRuntime::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("also stands outside its failed filings")
            && error.contains("remove the stale one before resending under the same id"),
        "{error}"
    );
}

#[test]
fn a_processed_barrier_settles_without_a_target_and_receipts_read_the_set() {
    // No transcript look is owed, so an unresolved target can't keep
    // a typed barrier holding; the ordinary work still needs its pane.
    let directory = TestDirectory::new("dup-unresolved");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    plant_copy(
        root,
        "processed",
        "teach",
        copy_document("the orientation", barrier(0)),
    );
    plant_copy(
        root,
        "failed-archive-1",
        "teach",
        unsafe_filing("the orientation", barrier(0)),
    );
    let fake = FakeAgent::with_pane(&["idle"], "w1:p-someone-else");
    let result = drain(&fake, "w1:p-dup-gone", root, quick());
    assert_eq!(result.reclassified, ["teach"], "{result:?}");
    assert!(result.delivered.contains(&"teach".to_owned()));
    assert_eq!(lanes_holding(root, "teach"), ["processed"]);
    // The retry choice doesn't spend itself on a held duplicate.
    plant_copy(root, "inbox", "held", copy_document("held work", None));
    plant_copy(root, "failed", "held", unsafe_filing("held work", None));
    assert_ne!(
        pacing_retry_candidate(root, None, &quick()).0.as_deref(),
        Some("held")
    );

    // Receipts: unsafe beside pending is failed, two lanes answer
    // merged at the first pending copy, and a claim outranks proof.
    let directory = TestDirectory::new("dup-receipts");
    let root = directory.path();
    prepare(root).unwrap();
    plant_copy(
        root,
        "inbox",
        "teach",
        copy_document("the orientation", None),
    );
    plant_copy(
        root,
        "failed-archive-1",
        "teach",
        unsafe_filing("the orientation", None),
    );
    let (failed, code) = receipt(root, "teach").unwrap();
    assert_eq!(
        (failed["state"].as_str(), code),
        (Some("failed"), RECEIPT_FAILED)
    );
    assert_eq!(failed["acknowledged"], true);
    fs::remove_dir_all(root.join("failed-archive-1")).unwrap();
    let mut v2 = copy_document("the orientation", None);
    v2["queued_at"] = json!(1.0);
    plant_copy(root, "inbox.v2", "teach", v2);
    let (pending, _) = receipt(root, "teach").unwrap();
    assert_eq!(pending["state"], "pending", "{pending}");
    assert_eq!(pending["queued_at"], 1.0, "the lanes merged");
    assert_eq!(
        pending["record"],
        root.join("inbox/teach.json").display().to_string()
    );
    plant_copy(
        root,
        "processed",
        "teach",
        copy_document("the orientation", None),
    );
    plant_copy(
        root,
        "inflight",
        "teach",
        copy_document("the orientation", None),
    );
    assert_eq!(receipt(root, "teach").unwrap().0["state"], "inflight");
}
