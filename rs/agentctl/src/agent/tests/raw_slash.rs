//! #2838: one authorized bare slash line in the durable queue. It lands in
//! `inbox.v2/` with its provenance however it was queued, waits for an idle
//! pane, is never batched, and once typing may have reached it no pass,
//! recheck or requeue types it again. Fake panes and fake clocks only.

use super::*;
use crate::sender_header::RawSlashProvenance;

fn lead() -> RawSlashProvenance {
    RawSlashProvenance {
        sender: "lead".to_owned(),
        proof: "manager".to_owned(),
        sender_token: Some("lead-generation".to_owned()),
    }
}

fn lead_stamps() -> EnqueueStamps {
    EnqueueStamps {
        sender_agent: Some("lead".to_owned()),
        raw_slash: Some(lead()),
        ..EnqueueStamps::default()
    }
}

fn quick() -> DrainOptions {
    DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_millis(50),
        ..DrainOptions::default()
    }
}

fn queue_raw(directory: &TestDirectory, id: &str, text: &str, stamps: &EnqueueStamps) {
    queue_identified_managed(
        &target(),
        directory.path(),
        text,
        None,
        None,
        Some(id),
        stamps,
        SendKind::Raw,
    )
    .unwrap();
}

fn mutate(path: &Path, change: impl FnOnce(&mut Map<String, Value>)) {
    let mut document = load_message(path).unwrap();
    change(&mut document);
    atomic_json(path, &Value::Object(document)).unwrap();
}

#[test]
fn queue_only_lands_a_bare_slash_line_in_inbox_v2_with_its_provenance() {
    let directory = TestDirectory::new("raw-slash-queue");
    // The queue-only path passes `raw: false`; provenance forces the lane,
    // the mark and the trimmed line all the same.
    queue_raw(&directory, "slash-1", "  /compact\n", &lead_stamps());
    let stored = read_json(&directory.path().join("inbox.v2/slash-1.json")).unwrap();
    assert_eq!(stored["text"], "/compact", "{stored}");
    assert_eq!(stored["raw"], true, "{stored}");
    assert_eq!(stored["sender_agent"], "lead", "{stored}");
    assert_eq!(
        stored["raw_slash"],
        json!({"sender": "lead", "proof": "manager", "sender_token": "lead-generation"}),
        "{stored}"
    );
    assert!(!directory.path().join("inbox/slash-1.json").exists());

    // The owner console has no agent and no generation, whatever
    // `$AGENTCTL_AGENT` the queueing process carries.
    let owner = EnqueueStamps {
        raw_slash: Some(RawSlashProvenance {
            sender: "human@host-a".to_owned(),
            proof: "owner-console".to_owned(),
            sender_token: None,
        }),
        ..EnqueueStamps::default()
    };
    queue_raw(&directory, "slash-2", "/goal ship it", &owner);
    let stored = read_json(&directory.path().join("inbox.v2/slash-2.json")).unwrap();
    assert!(stored.get("sender_agent").is_none(), "{stored}");
    assert_eq!(
        stored["raw_slash"],
        json!({"sender": "human@host-a", "proof": "owner-console"}),
        "{stored}"
    );

    // The identical resend answers the held item; another command, or the
    // same command on another provenance, is refused rather than answered
    // as it.
    queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
    for (text, stamps) in [
        ("/clear", lead_stamps()),
        (
            "/compact",
            EnqueueStamps {
                raw_slash: Some(RawSlashProvenance {
                    proof: "coordinator-tier".to_owned(),
                    ..lead()
                }),
                ..lead_stamps()
            },
        ),
    ] {
        let error = queue_identified_managed(
            &target(),
            directory.path(),
            text,
            None,
            None,
            Some("slash-1"),
            &stamps,
            SendKind::Raw,
        )
        .unwrap_err();
        assert!(error.to_string().contains("different item"), "{error}");
    }
    // What could never be typed bare is refused at enqueue.
    assert!(queue_identified_managed(
        &target(),
        directory.path(),
        "/compact\nnow do this too",
        None,
        None,
        Some("slash-3"),
        &lead_stamps(),
        SendKind::Raw,
    )
    .is_err());
}

#[test]
fn a_raw_slash_document_is_exact_or_malformed() {
    let valid = json!({
        "id": "s", "text": "/compact", "raw": true,
        "raw_slash": {"sender": "lead", "proof": "manager",
                      "sender_token": "lead-generation", "a_newer_field": 1},
    });
    let document = valid.as_object().unwrap().clone();
    assert_eq!(valid_raw_slash(&document).unwrap(), Some(lead()));
    let mut ordinary = document.clone();
    ordinary.remove("raw_slash");
    assert_eq!(valid_raw_slash(&ordinary).unwrap(), None);
    for change in [
        json!({"raw_slash": Value::Null}),
        json!({"raw_slash": {"sender": "lead", "proof": "asked-nicely",
                             "sender_token": "x"}}),
        json!({"raw_slash": {"sender": " ", "proof": "manager", "sender_token": "x"}}),
        json!({"raw_slash": {"sender": "lead", "proof": "manager"}}),
        json!({"raw_slash": {"sender": "human@h", "proof": "owner-console",
                             "sender_token": "x"}}),
        json!({"raw": false}),
        json!({"text": " /compact"}),
        json!({"text": "/compact\nmore"}),
        json!({"text": "please compact"}),
    ] {
        let mut malformed = document.clone();
        malformed.extend(change.as_object().unwrap().clone());
        assert!(valid_raw_slash(&malformed).is_err(), "{malformed:?}");
    }
}

#[test]
fn a_malformed_or_stranded_slash_item_is_filed_untyped_by_the_drain() {
    let directory = TestDirectory::new("raw-slash-malformed");
    queue_raw(&directory, "bad-slash", "/compact", &lead_stamps());
    mutate(
        &directory.path().join("inbox.v2/bad-slash.json"),
        |document| {
            document.insert("raw_slash".to_owned(), Value::Null);
        },
    );
    enqueue(directory.path(), "an ordinary prompt", Some("ordinary")).unwrap();
    let fake = FakeAgent::new(&["idle"]);
    let result = drain_with_runtime(
        &fake,
        &target(),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["bad-slash"], "{result:?}");
    assert_eq!(result.delivered, ["ordinary"], "{result:?}");
    assert_eq!(fake.runs(), ["an ordinary prompt"]);
    let sidecar = read_private_json(&directory.path().join("failed/bad-slash.json.error")).unwrap();
    assert_eq!(sidecar["outcome"], "invalid_message", "{sidecar}");

    // Stranded is possibly submitted, never flushed with Enter.
    let directory = TestDirectory::new("raw-slash-stranded");
    queue_raw(&directory, "stuck-slash", "/compact", &lead_stamps());
    mutate(
        &directory.path().join("inbox.v2/stuck-slash.json"),
        |document| {
            document.insert("stranded_at".to_owned(), json!(150.0));
            document.insert("typed_as".to_owned(), json!("/compact"));
        },
    );
    let fake = FakeAgent::new(&["idle"]);
    let result = drain_with_runtime(
        &fake,
        &target(),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["stuck-slash"], "{result:?}");
    assert!(fake.runs().is_empty(), "{:?}", fake.runs());
    let sidecar =
        read_private_json(&directory.path().join("failed/stuck-slash.json.error")).unwrap();
    assert_eq!(sidecar["outcome"], "possibly_submitted", "{sidecar}");
    let record = read_private_json(&directory.path().join("failed/stuck-slash.json")).unwrap();
    assert_eq!(record["typing_began"], true, "{record}");
}

#[test]
fn a_working_pane_holds_a_slash_command_and_a_batch_never_absorbs_one() {
    let directory = TestDirectory::new("raw-slash-working");
    queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
    let fake = FakeAgent::new(&["working"]);
    let result = drain_with_runtime(
        &fake,
        &target(),
        directory.path(),
        DrainOptions {
            deliver_while_working: true,
            ..quick()
        },
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.pending, ["slash-1"], "{result:?}");
    assert!(fake.runs().is_empty(), "{:?}", fake.runs());

    // By key, not by shape or the `raw` mark: an item carrying `raw_slash`
    // without `raw`, its text ordinary words, still ends the batch in front
    // of it and is filed on its own turn.
    let directory = TestDirectory::new("raw-slash-batch");
    let root = directory.path();
    enqueue(root, "[from a via agentctl] first note", Some("batch-a")).unwrap();
    enqueue(root, "bare words", Some("batch-slash")).unwrap();
    mutate(&root.join("inbox/batch-slash.json"), |document| {
        document.insert("raw_slash".to_owned(), Value::Null);
    });
    enqueue(root, "[from b via agentctl] second note", Some("batch-b")).unwrap();
    let fake = FakeAgent::new(&["working"]);
    {
        let mut state = fake.state.lock().expect("fake state");
        let info = state.infos.get_mut("w1:p1").expect("pane info");
        info.agent = Some("claude".to_owned());
        info.session_agent = Some("claude".to_owned());
    }
    let pane = Target {
        session_agent: Some("claude".to_owned()),
        expected_agent: Some("claude".to_owned()),
        ..target()
    };
    let result = drain_with_runtime(
        &fake,
        &pane,
        root,
        while_working_batched(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["batch-slash"], "{result:?}");
    assert_eq!(
        fake.runs(),
        [
            "[from a via agentctl] first note",
            "[from b via agentctl] second note"
        ]
    );
}

#[test]
fn the_harness_answer_is_recorded_and_a_misroute_is_never_retried() {
    let directory = TestDirectory::new("raw-slash-answer");
    queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
    queue_raw(&directory, "slash-2", "/goal ship it", &lead_stamps());
    let fake = FakeAgent::new(&["idle"]);
    fake.state.lock().expect("fake state").receipt = Some(crate::submission::SubmissionReceipt {
        key: "Enter",
        key_presses: 1,
        elapsed: Duration::ZERO,
        evidence: "Compacted".to_owned(),
        printed: true,
        settled: true,
        queued: false,
    });
    let result = drain_with_runtime(
        &fake,
        &target(),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.delivered, ["slash-1", "slash-2"], "{result:?}");
    let compact = read_private_json(&directory.path().join("processed/slash-1.json")).unwrap();
    assert_eq!(compact["slash_answer"], "Compacted", "{compact}");
    assert!(compact.get("goal_answer").is_none(), "{compact}");
    let goal = read_private_json(&directory.path().join("processed/slash-2.json")).unwrap();
    assert_eq!(goal["goal_answer"], "Compacted", "{goal}");
    assert!(goal.get("slash_answer").is_none(), "{goal}");

    let directory = TestDirectory::new("raw-slash-misroute");
    queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
    let fake = FakeAgent::new(&["idle"]);
    fake.state.lock().expect("fake state").misroute_submit = true;
    let result = drain_with_runtime(
        &fake,
        &target(),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    // One misroute files it; no pending copy is retried from readiness.
    assert_eq!(result.quarantined, ["slash-1"], "{result:?}");
    assert!(result.pending.is_empty(), "{result:?}");
    let record = read_private_json(&directory.path().join("failed/slash-1.json")).unwrap();
    assert_eq!(record["misroutes"].as_array().unwrap().len(), 1, "{record}");
    assert_eq!(record["typing_began"], true, "{record}");
}

#[test]
fn only_an_untyped_slash_filing_requeues_and_no_transcript_proves_one() {
    let directory = TestDirectory::new("raw-slash-requeue");
    let root = directory.path();
    queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
    fs::rename(
        root.join("inbox.v2/slash-1.json"),
        root.join("failed/slash-1.json"),
    )
    .unwrap();
    mutate(&root.join("failed/slash-1.json"), |document| {
        document.insert(
            "delivery_error".to_owned(),
            json!("blocked_dialog: never typed"),
        );
    });
    requeue_failed_id(
        root,
        "slash-1",
        &root.join("failed/slash-1.json"),
        &FakeRuntime::default(),
    )
    .unwrap();
    let stored = read_json(&root.join("inbox.v2/slash-1.json")).unwrap();
    assert_eq!(stored["raw_slash"]["sender"], "lead", "{stored}");
    assert!(!root.join("inbox/slash-1.json").exists());

    // Any typing stamp refuses the requeue, and a transcript that claims
    // the text proves nothing either way.
    fs::rename(
        root.join("inbox.v2/slash-1.json"),
        root.join("failed/slash-1.json"),
    )
    .unwrap();
    mutate(&root.join("failed/slash-1.json"), |document| {
        document.insert("typing_began".to_owned(), Value::Bool(true));
        document.insert("possibly_submitted".to_owned(), Value::Bool(true));
        document.insert("inflight_at".to_owned(), json!(200.0));
    });
    let error = requeue_failed_id(
        root,
        "slash-1",
        &root.join("failed/slash-1.json"),
        &FakeRuntime::default(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("will not be requeued"),
        "{error}"
    );
    assert!(root.join("failed/slash-1.json").exists());
    let fake = FakeAgent::new(&["idle"]);
    fake.state.lock().expect("fake state").transcript_proof =
        Some("the transcript records /compact".to_owned());
    let document = load_message(&root.join("failed/slash-1.json")).unwrap();
    let info = default_info("w1:p1", "session-1");
    assert_eq!(
        delivery_proof(
            &fake,
            &info,
            "/compact",
            &document,
            &FakeRuntime::default(),
            false
        ),
        None
    );
    let (proof, reach) = arrival_recheck(&fake, &info, &document, &FakeRuntime::default());
    assert_eq!(proof, None);
    assert_eq!(reach.verdict, agent_queue::queue::ReachedTarget::Unproven);
    assert!(!reclassify_failed_delivered(
        root,
        "slash-1",
        &root.join("failed/slash-1.json"),
        "a transcript",
        "w1:p1",
        &FakeRuntime::default()
    )
    .unwrap());
    assert!(root.join("failed/slash-1.json").exists());
}

/// A drain client whose slash submission ends one named way.
struct EndingAgent {
    inner: FakeAgent,
    ending: &'static str,
}

impl AgentApi for EndingAgent {
    fn panes(&self) -> crate::error::Result<Vec<Pane>> {
        self.inner.panes()
    }
    fn pane_info(&self, pane_id: &str) -> crate::error::Result<AgentPaneInfo> {
        self.inner.pane_info(pane_id)
    }
    fn workspace_label(&self, workspace_id: &str) -> crate::error::Result<String> {
        self.inner.workspace_label(workspace_id)
    }
    fn run(&self, pane_id: &str, text: &str) -> crate::error::Result<()> {
        self.inner.run(pane_id, text)
    }
    fn wait_agent_status(
        &self,
        pane_id: &str,
        status: &str,
        timeout_ms: u64,
    ) -> crate::error::Result<()> {
        self.inner.wait_agent_status(pane_id, status, timeout_ms)
    }
    fn read(
        &self,
        pane_id: &str,
        source: &str,
        lines: Option<usize>,
    ) -> crate::error::Result<String> {
        self.inner.read(pane_id, source, lines)
    }
    fn submit_with_runtime(
        &self,
        _pane_id: &str,
        _text: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Submission> {
        match self.ending {
            // The durable pre-input stamp, then the guarded first effect
            // refused: nothing was typed.
            "refused" => {
                runtime.record_input_started().unwrap();
                Err(AdapterError::not_staged(
                    "pane w1:p1 failed its recipient check; nothing was typed",
                ))
            }
            "unread" => Err(AdapterError::unavailable("cannot read the goal record")),
            _ => {
                runtime.record_input_started().unwrap();
                Ok(Submission::Unconfirmed)
            }
        }
    }
}

#[test]
fn an_untyped_slash_refusal_stays_pending_and_an_unconfirmed_one_is_unproven() {
    for ending in ["refused", "unread"] {
        let directory = TestDirectory::new("raw-slash-untyped");
        queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
        let agent = EndingAgent {
            inner: FakeAgent::new(&["idle"]),
            ending,
        };
        let result = drain_with_runtime(
            &agent,
            &target(),
            directory.path(),
            quick(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.pending, ["slash-1"], "{ending}: {result:?}");
        assert!(result.quarantined.is_empty(), "{ending}: {result:?}");
    }
    // No harness answer is possibly submitted, never a working-wait
    // confirmation, and no look after the fact decides its reach.
    let directory = TestDirectory::new("raw-slash-unconfirmed");
    queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
    let agent = EndingAgent {
        inner: FakeAgent::new(&["idle"]),
        ending: "unconfirmed",
    };
    let result = drain_with_runtime(
        &agent,
        &target(),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["slash-1"], "{result:?}");
    let record = read_private_json(&directory.path().join("failed/slash-1.json")).unwrap();
    assert_eq!(record["typing_began"], true, "{record}");
    assert_eq!(record["reached_target"], "unproven", "{record}");
    assert!(record.get("slash_answer").is_none(), "{record}");
}

#[test]
fn a_chat_shaped_id_buys_no_owner_place_and_expiry_never_hides_typing() {
    let chat = format!("chat-{}", "a".repeat(64));
    let mut document = json!({"id": chat, "text": "/compact", "raw": true,
        "raw_slash": {"sender": "lead", "proof": "manager", "sender_token": "tok"}})
    .as_object()
    .unwrap()
    .clone();
    assert!(!owner_prompt(&chat, &document));
    document.remove("raw_slash");
    assert!(owner_prompt(&chat, &document), "not vacuous");

    let directory = TestDirectory::new("raw-slash-expired-typed");
    queue_raw(&directory, "slash-1", "/compact", &lead_stamps());
    mutate(
        &directory.path().join("inbox.v2/slash-1.json"),
        |document| {
            document.insert("stranded_at".to_owned(), json!(150.0));
            document.insert(agent_queue::queue::NOT_AFTER.to_owned(), json!(1));
        },
    );
    let fake = FakeAgent::new(&["idle"]);
    let result = drain_with_runtime(
        &fake,
        &target(),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["slash-1"], "{result:?}");
    assert!(result.cancelled.is_empty(), "{result:?}");
    assert!(fake.runs().is_empty());
}

#[test]
fn a_pending_slash_flagged_possibly_submitted_with_no_stamps_is_never_typed() {
    // #2838: the flag alone, with no typing stamp beside it. Reading
    // only the stamps typed this command a second time, and the pending
    // bound could set it aside as never typed.
    let directory = TestDirectory::new("raw-slash-flag-only");
    queue_raw(&directory, "flagged-slash", "/compact", &lead_stamps());
    mutate(
        &directory.path().join("inbox.v2/flagged-slash.json"),
        |document| {
            document.insert("possibly_submitted".to_owned(), Value::Bool(true));
            document.insert("queued_at".to_owned(), json!(1.0));
            assert!(
                !agent_queue::queue::typing_evidence(document),
                "no stamp beside the flag: {document:?}"
            );
        },
    );
    assert!(
        expire_pending(directory.path(), Duration::from_secs(1), 10_000_000)
            .unwrap()
            .is_empty(),
        "the pending bound must not call it never typed"
    );
    let fake = FakeAgent::new(&["idle"]);
    let result = drain_with_runtime(
        &fake,
        &target(),
        directory.path(),
        quick(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.quarantined, ["flagged-slash"], "{result:?}");
    assert!(fake.runs().is_empty(), "{:?}", fake.runs());
    let sidecar =
        read_private_json(&directory.path().join("failed/flagged-slash.json.error")).unwrap();
    assert_eq!(sidecar["outcome"], "possibly_submitted", "{sidecar}");
    let record = read_private_json(&directory.path().join("failed/flagged-slash.json")).unwrap();
    assert_eq!(record["possibly_submitted"], true, "{record}");
    assert_eq!(record["typing_began"], true, "{record}");
}

#[test]
fn a_rebind_cancel_holding_the_lock_never_sets_a_typed_slash_aside_untyped() {
    // #2838: the rebind's --cancel-pending holds the delivery lock, so
    // `queue::cancel` writes only the tombstone and reports Pending.
    // Setting that item aside here deleted the flag and the stamps and
    // relabelled a possibly-submitted command cancelled/untyped.
    let directory = TestDirectory::new("raw-slash-rebind-cancel");
    let root = directory.path();
    for (id, change) in [
        ("flag-only", json!({"possibly_submitted": true})),
        (
            "stamped",
            json!({"possibly_submitted": true, "paste_started_at": 123.0}),
        ),
        ("untyped", json!({})),
    ] {
        queue_raw(&directory, id, "/compact", &lead_stamps());
        mutate(&root.join(format!("inbox.v2/{id}.json")), |document| {
            document.extend(change.as_object().unwrap().clone());
        });
    }
    let _held = agent_queue::queue::lock_delivery(
        root,
        queue_directory_identity(root).unwrap(),
        &agent_queue::fsio::Blocking,
    )
    .unwrap();
    for id in ["flag-only", "stamped"] {
        assert_eq!(
            cancel_holding_delivery(root, id, "rebound to a new conversation").unwrap(),
            CancelOutcome::Pending,
            "{id}"
        );
        assert_eq!(
            message_state(root, id).unwrap(),
            Some(QueueMessageState::Pending),
            "{id}"
        );
        assert!(root.join(format!("cancel/{id}.json")).exists(), "{id}");
        assert!(!root.join(format!("cancelled/{id}.json")).exists(), "{id}");
        let kept = read_private_json(&root.join(format!("inbox.v2/{id}.json"))).unwrap();
        assert_eq!(kept["possibly_submitted"], true, "{kept}");
        assert!(kept.get("cancel_reason").is_none(), "{kept}");
        if id == "stamped" {
            assert_eq!(kept["paste_started_at"], 123.0, "{kept}");
        }
    }
    // An untyped command still sets aside at once under the held
    // lock, every pending copy of it: one lane alone would report
    // SetAside for an id the other lane still holds.
    fs::copy(
        root.join("inbox.v2/untyped.json"),
        root.join("inbox/untyped.json"),
    )
    .unwrap();
    assert_eq!(
        cancel_holding_delivery(root, "untyped", "rebound to a new conversation").unwrap(),
        CancelOutcome::SetAside
    );
    assert!(!root.join("inbox/untyped.json").exists());
    assert!(!root.join("inbox.v2/untyped.json").exists());
    assert_eq!(
        message_state(root, "untyped").unwrap(),
        Some(QueueMessageState::Cancelled)
    );
}
