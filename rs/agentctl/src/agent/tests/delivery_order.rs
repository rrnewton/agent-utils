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
    assert_eq!(result.delivered, ["teach", "older"], "{result:?}");
    let filed = load_message(&root.join("failed/bad.json")).unwrap();
    assert!(
        filed["delivery_error"]
            .as_str()
            .is_some_and(|why| why.contains("invalid delivery_order")),
        "{filed:?}"
    );
    assert_eq!(receipt(root, "bad").unwrap().0["reached_pane"], "no");
}

#[test]
fn the_pending_bound_never_ends_the_teaching() {
    let directory = TestDirectory::new("order-expiry");
    let root = directory.path();
    prepare(root).unwrap();
    put(root, "older", 1.0, "older work", None);
    put(root, "teach", 2.0, "the orientation", barrier(0));
    let expired = expire_pending(root, Duration::from_secs(60), now_millis()).unwrap();
    assert_eq!(expired, ["older"]);
    assert!(root.join("inbox/teach.json").exists());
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
    // An existing identifier in any phase is done, never an error a
    // journal rerun would wedge on.
    assert_eq!(
        queue_internal_items(
            &target_for("w1:p-order-stamps"),
            root,
            &[InternalQueueItem {
                id: "teach",
                text: "again",
                stamps: &stamps,
                kind: SendKind::Orientation,
            }],
        )
        .unwrap(),
        [false]
    );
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
    requeue_failed_id(root, "teach", &SystemRuntime::default()).unwrap();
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
