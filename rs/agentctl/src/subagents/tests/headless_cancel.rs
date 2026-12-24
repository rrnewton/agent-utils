//! `#1312 headless-cancel-queue`: `cancel` withdraws a queued headless
//! turn by its queue message ID, through the same tombstone an
//! interactive queue uses. A written input is never claimed recalled.

use super::*;

/// A headless record with no wrapper launched (`launch: false`), so
/// every cancel here also proves no live wrapper is needed.
fn headless_agent(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    manager
}

/// Queue one turn through the real headless enqueue path. No wrapper
/// answers the wake, so the input stays queued.
fn queue_turn(manager: &ManagedAgents<'_, Fake>, id: &str, text: &str) {
    let result = manager
        .send_headless("lead", text, Some(id), false, None, None, Duration::ZERO)
        .unwrap();
    assert_eq!(result.message_id, id);
    assert_eq!(result.pending, [id.to_owned()], "{id}");
}

/// Plant one queue item in `directory`, as an earlier phase left it.
fn plant(queue: &Path, directory: &str, id: &str, queued_at: f64) -> PathBuf {
    let path = queue.join(directory).join(format!("{id}.json"));
    agent::atomic_json(
        &path,
        &json!({
            "id": id,
            "text": format!("the {id} turn"),
            "queued_at": queued_at,
            "delivery_attempts": 0,
        }),
    )
    .unwrap();
    path
}

fn read(path: &Path) -> Value {
    agent::read_private_json(path).unwrap()
}

#[test]
fn headless_cancel_sets_aside_the_middle_queued_turn_without_a_wrapper() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    queue_turn(&manager, "queued-1", "first queued turn");
    queue_turn(&manager, "queued-2", "the mistaken turn");
    queue_turn(&manager, "queued-3", "third queued turn");
    let queue = manager.queue("lead").unwrap();
    // The running turn, already written to the harness, beside them.
    let inflight = plant(&queue, "inflight", "running-1", 1.0);
    let untouched: Vec<(PathBuf, Vec<u8>)> = [
        queue.join("inbox.v2/queued-1.json"),
        queue.join("inbox.v2/queued-3.json"),
        inflight,
    ]
    .into_iter()
    .map(|path| {
        let bytes = fs::read(&path).unwrap();
        (path, bytes)
    })
    .collect();
    let status = manager.status("lead").unwrap();
    assert_eq!(status["agent_status"], "dead", "{status}");
    assert_eq!(status["wrapper"], Value::Null, "{status}");
    assert_eq!(status["queue_state"]["pending"], 3, "{status}");
    assert_eq!(status["queue_state"]["inflight"], 1, "{status}");

    let result = manager
        .cancel_message("lead", "queued-2", "typed by mistake")
        .unwrap();
    assert_eq!(result["name"], "lead", "{result}");
    assert_eq!(result["message_id"], "queued-2", "{result}");
    assert_eq!(result["reason"], "typed by mistake", "{result}");
    assert_eq!(result["outcome"], "set_aside", "{result}");

    assert!(!queue.join("inbox.v2/queued-2.json").exists());
    let cancelled = read(&queue.join("cancelled/queued-2.json"));
    assert_eq!(cancelled["delivery_state"], "cancelled", "{cancelled}");
    assert_eq!(cancelled["cancel_reason"], "cancelled", "{cancelled}");
    assert_eq!(
        cancelled["cancel_detail"], "typed by mistake",
        "{cancelled}"
    );
    assert_eq!(cancelled["text"], "the mistaken turn", "{cancelled}");
    for (path, bytes) in &untouched {
        assert_eq!(&fs::read(path).unwrap(), bytes, "{}", path.display());
    }
    // Status counts the files again, and the console position source
    // holds only the survivors, in their old order: no stored
    // position can be left pointing at the withdrawn turn.
    let status = manager.status("lead").unwrap();
    assert_eq!(status["queue_state"]["pending"], 2, "{status}");
    assert_eq!(status["queue_state"]["inflight"], 1, "{status}");
    let directories = agent_queue::queue::QueueDirectories::new(&queue);
    let order: Vec<String> = agent_queue::queue::pending_in_queue_order(&directories)
        .unwrap()
        .iter()
        .map(|path| agent_queue::queue::message_id_from_path(path).unwrap())
        .collect();
    assert_eq!(order, ["queued-1", "queued-3"]);
    let (receipt, _) = manager.receipt("lead", "queued-2").unwrap();
    assert_eq!(receipt["state"], "cancelled", "{receipt}");
    let again = manager
        .cancel_message("lead", "queued-2", "typed by mistake")
        .unwrap();
    assert_eq!(again["outcome"], "already_cancelled", "{again}");
}

#[test]
fn headless_cancel_reports_inflight_processed_unknown_and_legacy_items() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    queue_turn(&manager, "kept-1", "a turn that stays queued");
    let queue = manager.queue("lead").unwrap();
    let kept = queue.join("inbox.v2/kept-1.json");
    let kept_bytes = fs::read(&kept).unwrap();
    // A classic `inbox/` item beside the `inbox.v2/` one is the same
    // queue, so the same handle withdraws it.
    plant(&queue, "inbox", "legacy-1", 1.0);
    let inflight = plant(&queue, "inflight", "written-1", 2.0);
    let inflight_bytes = fs::read(&inflight).unwrap();
    let processed = plant(&queue, "processed", "started-1", 3.0);
    let processed_bytes = fs::read(&processed).unwrap();

    let result = manager
        .cancel_message("lead", "legacy-1", "superseded by hand")
        .unwrap();
    assert_eq!(result["outcome"], "set_aside", "{result}");
    assert!(!queue.join("inbox/legacy-1.json").exists());
    let cancelled = read(&queue.join("cancelled/legacy-1.json"));
    assert_eq!(
        cancelled["cancel_detail"], "superseded by hand",
        "{cancelled}"
    );
    assert_eq!(fs::read(&kept).unwrap(), kept_bytes);

    // Written to the harness is not withdrawn: the file stays byte
    // for byte, and only the tombstone is added. It helps if the
    // input comes back to a lane, where the next scan sets it aside;
    // if it starts instead, a later cancel is too late.
    let result = manager
        .cancel_message("lead", "written-1", "no longer wanted")
        .unwrap();
    assert_eq!(result["outcome"], "inflight", "{result}");
    assert_eq!(fs::read(&inflight).unwrap(), inflight_bytes);
    assert!(!queue.join("cancelled/written-1.json").exists());
    let tombstone = read(&queue.join("cancel/written-1.json"));
    assert_eq!(tombstone["id"], "written-1", "{tombstone}");
    assert_eq!(tombstone["reason"], "no longer wanted", "{tombstone}");

    // Already started: too late, and no tombstone is written.
    let result = manager
        .cancel_message("lead", "started-1", "no longer wanted")
        .unwrap();
    assert_eq!(result["outcome"], "too_late", "{result}");
    assert_eq!(fs::read(&processed).unwrap(), processed_bytes);
    assert!(!queue.join("cancel/started-1.json").exists());

    // No such turn yet: only the future tombstone, so a turn that
    // arrives later under this ID is set aside too.
    let result = manager
        .cancel_message("lead", "never-queued", "do not run it")
        .unwrap();
    assert_eq!(result["outcome"], "unknown", "{result}");
    let tombstone = read(&queue.join("cancel/never-queued.json"));
    assert_eq!(tombstone["reason"], "do not run it", "{tombstone}");
    for directory in [
        "inbox",
        "inbox.v2",
        "inflight",
        "processed",
        "failed",
        "cancelled",
    ] {
        assert!(
            !queue.join(directory).join("never-queued.json").exists(),
            "{directory}"
        );
    }
    assert_eq!(fs::read(&kept).unwrap(), kept_bytes);
}

#[test]
fn headless_cancel_is_pending_under_the_delivery_lock_and_works_paused() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    queue_turn(&manager, "held-1", "queued behind a claim");
    queue_turn(&manager, "paused-1", "queued before a pause");
    let queue = manager.queue("lead").unwrap();
    let held_item = queue.join("inbox.v2/held-1.json");
    let held_bytes = fs::read(&held_item).unwrap();
    // A running turn does not hold this lock. Another short claim,
    // scan or recovery can, and cancel must not wait behind it: the
    // lock is still held when the call returns, which is the proof.
    // The wrapper's next scheduling scan files the tombstoned item
    // (`pending_files_every_dead_item_before_scheduling`).
    let lock = agent_queue::queue::lock_delivery(
        &queue,
        agent_queue::queue::directory_identity(&queue).unwrap(),
        &agent_queue::fsio::Blocking,
    )
    .unwrap();
    let result = manager
        .cancel_message("lead", "held-1", "withdrawn during a claim")
        .unwrap();
    assert_eq!(result["outcome"], "pending", "{result}");
    assert_eq!(fs::read(&held_item).unwrap(), held_bytes);
    assert!(!queue.join("cancelled/held-1.json").exists());
    let tombstone = read(&queue.join("cancel/held-1.json"));
    assert_eq!(
        tombstone["reason"], "withdrawn during a claim",
        "{tombstone}"
    );
    drop(lock);

    // Pause holds new automation input. It is no reason to leave a
    // mistaken turn queued for the resume.
    let mut record = manager.load("lead").unwrap();
    record.paused = true;
    manager.save(&record).unwrap();
    let result = manager
        .cancel_message("lead", "paused-1", "typed by mistake")
        .unwrap();
    assert_eq!(result["outcome"], "set_aside", "{result}");
    assert!(queue.join("cancelled/paused-1.json").exists());
}

/// Remove a started fixture's queue, so a refusal that created one
/// (or a tombstone in one) shows.
fn without_queue(manager: &ManagedAgents<'_, Fake>, name: &str) -> PathBuf {
    let queue = manager.queue(name).unwrap();
    if queue.exists() {
        fs::remove_dir_all(&queue).unwrap();
    }
    queue
}

#[test]
fn headless_cancel_refuses_cloud_turn_runner_and_unknown_names() {
    // Cloud journals at once. Its specific refusal was unreachable
    // while the interactive gate ran first.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    record.adapter = "agentcloud".to_owned();
    record.harness = "agentcloud".to_owned();
    record.foreign_shell_identity = None;
    record.harness_identity = None;
    record.anchor_rule = None;
    record.session_agent = Some("agentcloud".to_owned());
    record.session_value = None;
    record.native_session = None;
    record.launch_spec = None;
    record.agentcloud = Some(cloud::CloudRecord {
        unknown: Default::default(),
        launch: cloud::CloudLaunch::default(),
        agentterm: "/bin/true".to_owned(),
        endpoint: Some("wss://example.invalid/ws".to_owned()),
        create_exit: Some(0),
        verified: Some(true),
        create_note: None,
        terminal_identity: None,
        halted: false,
        attached_self: false,
    });
    manager.save(&record).unwrap();
    let queue = without_queue(&manager, "worker");
    let error = manager
        .cancel_message("worker", "queued-1", "typed by mistake")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("agentcloud agents journal prompts at once; there is no queue to cancel in"),
        "{error}"
    );
    assert!(!queue.exists(), "a cloud refusal creates no queue");
    // Beside a stray revive journal the refusal keeps its shape:
    // reading past the journal mustn't invent a queue for a record
    // that doesn't own one.
    super::revive::pane_journal(&fixture, "worker");
    let error = manager
        .cancel_message("worker", "queued-1", "typed by mistake")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("agentcloud agents journal prompts at once"),
        "{error}"
    );
    assert!(
        !queue.exists(),
        "a cloud refusal beside a journal creates no queue"
    );
    // The record loads first, so an unknown name creates nothing.
    let error = manager
        .cancel_message("missing", "queued-1", "typed by mistake")
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown agent"), "{error}");
    assert!(!fixture.root.join("registry/agents/missing").exists());

    // A turn runner drains no queue this agentctl owns. Admitting
    // headless records must not drop the interactive gate for it.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let mut document = read(&path);
    document["adapter"] = json!("turn-runner");
    document["mode"] = json!("headless");
    document["backend"] = json!("tmux");
    document["runtime_home"] = json!(fixture.root.join("runtime"));
    agent::atomic_json(&path, &document).unwrap();
    let queue = without_queue(&manager, "worker");
    let error = manager
        .cancel_message("worker", "queued-1", "typed by mistake")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "is a headless turn-runner worker (mode \"headless\", backend \"tmux\"); \
             this agentctl does not drive turn runners"
        ),
        "{error}"
    );
    assert!(!queue.exists(), "a turn-runner refusal creates no queue");
    super::revive::pane_journal(&fixture, "worker");
    let error = manager
        .cancel_message("worker", "queued-1", "typed by mistake")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("this agentctl does not drive turn runners"),
        "{error}"
    );
    assert!(
        !queue.exists(),
        "a turn-runner refusal beside a journal creates no queue"
    );

    // An invalid journal refuses outright rather than being read
    // past: cancel can't tell which generation the queue belongs
    // to, and guessing is how a tombstone lands in a stray queue.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let queue = without_queue(&manager, "worker");
    let directory = fixture.root.join("registry/.revives");
    agent::create_private_directory(&directory, "test journals", false, false).unwrap();
    agent::atomic_json(
        &directory.join("oldtoken.json"),
        &json!({"schema": "agentctl-revive/v1", "name": "worker"}),
    )
    .unwrap();
    let error = manager
        .cancel_message("worker", "queued-1", "typed by mistake")
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid revive journal"), "{error}");
    assert!(!queue.exists(), "an invalid journal creates no queue");
}

#[test]
fn a_headless_receipt_names_the_order_holding_it() {
    // Owner 358 review: phase alone could never say `held`, so a
    // teaching waiting on its slash and everything behind an
    // ambiguous in-flight barrier read as ordinary backlog.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let queue = manager.queue("lead").unwrap();
    let item = |directory: &str, id: &str, text: &str, order: Value| {
        let mut document = json!({
            "id": id, "text": text, "queued_at": 1_700_000_000.0,
            "delivery_attempts": 0,
        });
        if !order.is_null() {
            document["delivery_order"] = order;
        }
        agent::atomic_json(&queue.join(directory).join(format!("{id}.json")), &document).unwrap();
    };
    item("inbox", "brief-1", "/compact", Value::Null);
    item(
        "inbox",
        "teach-1",
        "the teaching",
        json!({"kind": "after", "id": "brief-1"}),
    );
    let (receipt, code) = manager.receipt("lead", "teach-1").unwrap();
    assert_eq!(code, agent::RECEIPT_IN_TRANSIT, "{receipt}");
    assert_eq!(receipt["state"], "held", "{receipt}");
    assert!(
        receipt["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("brief-1"),
        "{receipt}"
    );
    assert!(receipt["deadline"].is_null(), "{receipt}");
    assert!(receipt["queued_at"].is_number(), "{receipt}");
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("wrapper delivers it"),
        "{receipt}"
    );
    // Ordinary pending work beside it carries no deadline either:
    // the wrapper doesn't enforce the six-hour pane bound the shared
    // reader used to lend it, though a writer's own not_after is a
    // bound the wrapper does honour.
    let (receipt, _) = manager.receipt("lead", "brief-1").unwrap();
    assert_eq!(receipt["state"], "pending", "{receipt}");
    assert!(receipt["deadline"].is_null(), "{receipt}");
    fs::create_dir_all(queue.join("inbox.v2")).unwrap();
    fs::set_permissions(queue.join("inbox.v2"), fs::Permissions::from_mode(0o700)).unwrap();
    agent::atomic_json(
        &queue.join("inbox.v2/bounded-1.json"),
        &json!({"id": "bounded-1", "text": "bounded work",
                "queued_at": 1_700_000_000.0, "delivery_attempts": 0,
                "not_after": 1_800_000_000_000u64}),
    )
    .unwrap();
    let (receipt, _) = manager.receipt("lead", "bounded-1").unwrap();
    assert_eq!(receipt["deadline"], 1_800_000_000.0, "{receipt}");
    fs::remove_file(queue.join("inbox.v2/bounded-1.json")).unwrap();

    // An in-flight barrier holds everything pending, and its own
    // receipt names the recovery that quarantines an unproven one.
    item(
        "inflight",
        "barrier-1",
        "fresh teaching",
        json!({"kind": "barrier", "sequence": 0}),
    );
    let (receipt, _) = manager.receipt("lead", "brief-1").unwrap();
    assert_eq!(receipt["state"], "held", "{receipt}");
    assert!(
        receipt["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("barrier-1"),
        "{receipt}"
    );
    let (receipt, code) = manager.receipt("lead", "barrier-1").unwrap();
    assert_eq!(code, agent::RECEIPT_IN_TRANSIT, "{receipt}");
    assert_eq!(receipt["state"], "inflight", "{receipt}");
    assert!(receipt["deadline"].is_null(), "{receipt}");
    assert!(
        receipt["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("wrapper-start recovery quarantines it"),
        "{receipt}"
    );
    // A settled item keeps the journal wording, with no pane proof
    // the wrapper never recorded.
    item("processed", "done-1", "finished work", Value::Null);
    let (receipt, code) = manager.receipt("lead", "done-1").unwrap();
    assert_eq!(code, 0, "{receipt}");
    assert_eq!(receipt["resend"], "no: it was delivered", "{receipt}");
    assert!(receipt.get("proof").is_none(), "{receipt}");
}

#[test]
fn a_journal_hold_over_a_headless_queue_promises_no_pane_bound() {
    // The journal sentence used to lend ordinary wrapper work the
    // pane pending bound even after its deadline stopped claiming it.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let queue = manager.queue("lead").unwrap();
    plant(&queue, "inbox", "plain-1", 1_700_000_000.0);
    // A headless rename refuses before it journals, so the journal a
    // conversion could leave standing is written the way the Python
    // test writes its own: through the manager's journal writer.
    let record = manager.load("lead").unwrap();
    manager
        .write_rename_journal(&RenameJournal {
            token: record.token.clone(),
            old: "lead".to_owned(),
            new: "chief".to_owned(),
            // A pane journal a conversion left standing, valid as the
            // journal scan reads it: the wrapper's own adapter and an
            // empty pane would read as an invalid journal instead.
            adapter: "herdr".to_owned(),
            pane_id: "w1:p1".to_owned(),
            tab_id: "w1:t1".to_owned(),
            terminal_id: None,
            workspace_id: None,
            journal_id: "0".repeat(32),
            started_at: 1_700_000_000.0,
            keep_alias_until: None,
            bindings_action: None,
            binding_bridges: Vec::new(),
            bindings_unchecked: Vec::new(),
            binding_scope: false,
            binding_targets: None,
        })
        .unwrap();
    let (receipt, code) = manager.receipt("lead", "plain-1").unwrap();
    assert_eq!(code, agent::RECEIPT_IN_TRANSIT, "{receipt}");
    assert_eq!(receipt["state"], "held", "{receipt}");
    assert!(receipt["deadline"].is_null(), "{receipt}");
    assert_eq!(
        receipt["resend"],
        "no: it is held untyped until that completes, then the wrapper \
         delivers it; the wrapper doesn't enforce the pane pending bound",
        "{receipt}"
    );
    // An in-flight barrier keeps its own wedge sentence, with the
    // journal in front of it, and ordered work hears about the
    // wrapper rather than a drain that never reads this queue.
    agent::atomic_json(
        &queue.join("inflight/barrier-1.json"),
        &json!({"id": "barrier-1", "text": "fresh teaching",
                "queued_at": 1_700_000_000.0, "delivery_attempts": 0,
                "delivery_order": {"kind": "barrier", "sequence": 0}}),
    )
    .unwrap();
    let journal = "rename of 'lead' to 'chief' is incomplete; rerun \
                   `agentctl rename lead chief`";
    let (inflight, _) = manager.receipt("lead", "barrier-1").unwrap();
    assert_eq!(inflight["state"], "inflight", "{inflight}");
    assert_eq!(
        inflight["reason"],
        format!(
            "{journal}; in flight: barrier prompt barrier-1 (sequence 0) holds \
             everything pending until it settles; if the wrapper couldn't prove \
             it, wrapper-start recovery quarantines it, and the filing keeps \
             holding the queue until an operator cancels it"
        ),
        "{inflight}"
    );
    assert_eq!(
        inflight["resend"],
        "no: it is in flight with the wrapper, and the journal the reason names \
         still has to complete; read the receipt again after it does",
        "{inflight}"
    );
    let (held, _) = manager.receipt("lead", "plain-1").unwrap();
    assert_eq!(
        held["reason"],
        format!(
            "{journal}; held by delivery order: plain-1 waits for barrier prompt \
             barrier-1 (sequence 0)"
        ),
        "{held}"
    );
    assert_eq!(
        held["resend"],
        "no: it is held untyped until that completes, and the pending bound won't \
         set it aside; the wrapper then delivers it when its delivery order \
         allows; the reason names what has to change first",
        "{held}"
    );
}

#[test]
fn a_blank_headless_brief_refuses_before_the_record() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let error = manager
        .start_headless(
            "blank",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                brief: Some("  \n\t\u{2028} ".to_owned()),
                ..HeadlessStart::default()
            },
        )
        .expect_err("a blank brief is no brief");
    assert!(error.to_string().contains("blank"), "{error}");
    assert!(!fixture.root.join("registry/agents/blank").exists());
}

#[test]
fn a_headless_failed_barrier_receipt_names_the_hold_and_the_cancel() {
    // The wrapper's queue stays held behind a filed barrier, and
    // there's no headless same-id recheck to offer, so the receipt
    // has to name the Rust cancel verb. An ack doesn't change any
    // of that: its dated archive isn't a phase, and the barrier
    // there used to read as unknown.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let queue = manager.queue("lead").unwrap();
    agent::atomic_json(
        &queue.join("inbox/old-1.json"),
        &json!({"id": "old-1", "text": "carried work",
                "queued_at": agent_queue::queue::unix_seconds() - 10.0,
                "delivery_attempts": 0}),
    )
    .unwrap();
    agent::create_private_directory(&queue.join("failed"), "test queue", true, false).unwrap();
    agent::atomic_json(
        &queue.join("failed/teach-1.json"),
        &json!({"id": "teach-1", "text": "the teaching",
                "queued_at": agent_queue::queue::unix_seconds() - 3600.0,
                "delivery_attempts": 3,
                "delivery_error": "the wrapper couldn't prove it",
                "delivery_order": {"kind": "barrier", "sequence": 0}}),
    )
    .unwrap();
    let check = |label: &str| {
        let (receipt, code) = manager.receipt("lead", "teach-1").unwrap();
        assert_eq!(code, agent::RECEIPT_FAILED, "{label}: {receipt}");
        assert_eq!(receipt["state"], "failed", "{label}: {receipt}");
        let resend = receipt["resend"].as_str().unwrap_or_default();
        assert!(
            resend.contains("this barrier keeps holding its queue"),
            "{label}: {receipt}"
        );
        assert!(
            resend.contains("cancels it with the Rust edition's cancel verb"),
            "{label}: {receipt}"
        );
        let (held, _) = manager.receipt("lead", "old-1").unwrap();
        assert_eq!(held["state"], "held", "{label}: {held}");
        // The whole reason, because the shared gate string used to
        // carry a pane queue's same-id recheck into a wrapper queue
        // that hasn't got one.
        assert_eq!(
            held["reason"],
            "held by delivery order: old-1 waits for barrier prompt teach-1 \
             (sequence 0), which is filed failed and keeps holding the queue \
             until an operator answers it; the Rust cancel verb always \
             releases it, and there's no headless same-id recheck",
            "{label}: {held}"
        );
    };
    check("failed");
    // Acknowledging the digest moves the filing and releases nothing.
    let archive = queue.join("failed-archive-2026-12-16");
    agent::create_private_directory(&archive, "test queue", true, false).unwrap();
    fs::rename(
        queue.join("failed/teach-1.json"),
        archive.join("teach-1.json"),
    )
    .unwrap();
    check("acknowledged");
    // The cancel the receipt promised is the one that ends the hold,
    // and the receipt stops claiming it afterwards.
    manager
        .cancel_message("lead", "teach-1", "the operator set it aside")
        .unwrap();
    let (receipt, code) = manager.receipt("lead", "teach-1").unwrap();
    assert_eq!(code, agent::RECEIPT_FAILED, "{receipt}");
    assert_eq!(receipt["state"], "failed", "{receipt}");
    assert!(
        !receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("keeps holding"),
        "{receipt}"
    );
    let (free, _) = manager.receipt("lead", "old-1").unwrap();
    assert_eq!(free["state"], "pending", "{free}");
    // A malformed head names the actor that actually files it: the
    // wrapper's scan, since no pane drain ever reads this queue.
    agent::atomic_json(
        &queue.join("inbox/bad-1.json"),
        &json!({"id": "bad-1", "text": "damaged teaching",
                "queued_at": agent_queue::queue::unix_seconds() - 10.0,
                "delivery_attempts": 0,
                "delivery_order": {"kind": "barrier"}}),
    )
    .unwrap();
    let (bad, _) = manager.receipt("lead", "bad-1").unwrap();
    assert_eq!(bad["state"], "held", "{bad}");
    assert_eq!(
        bad["reason"],
        "held by delivery order: bad-1 carries a malformed delivery_order \
         (delivery_order barrier must carry exactly kind and sequence), so the \
         wrapper's next scan files it invalid, and it keeps holding the queue \
         until an operator cancels it with the Rust edition's cancel verb",
        "{bad}"
    );
}

#[test]
fn a_stray_pane_journal_doesnt_block_a_headless_cancel() {
    // No launch writes a pane journal beside a wrapper, and a
    // headless revive relaunches in place, but the receipt promises
    // this cancel either way — there's no same-id recheck for a
    // wrapper queue, so cancel is the only escape there is. The
    // wrapper doesn't hold the lifecycle lock, so the try succeeds.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let queue = manager.queue("lead").unwrap();
    agent::atomic_json(
        &queue.join("inbox/old-1.json"),
        &json!({"id": "old-1", "text": "carried work",
                "queued_at": agent_queue::queue::unix_seconds() - 10.0,
                "delivery_attempts": 0}),
    )
    .unwrap();
    agent::create_private_directory(&queue.join("failed"), "test queue", true, false).unwrap();
    agent::atomic_json(
        &queue.join("failed/teach-1.json"),
        &json!({"id": "teach-1", "text": "the teaching",
                "queued_at": agent_queue::queue::unix_seconds() - 3600.0,
                "delivery_attempts": 3,
                "delivery_error": "the wrapper couldn't prove it",
                "delivery_order": {"kind": "barrier", "sequence": 0}}),
    )
    .unwrap();
    super::revive::pane_journal(&fixture, "lead");
    let (receipt, _) = manager.receipt("lead", "teach-1").unwrap();
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("cancels it with the Rust edition's cancel verb"),
        "{receipt}"
    );
    let cancelled = manager
        .cancel_message("lead", "teach-1", "the operator set it aside")
        .unwrap_or_else(|error| panic!("the named escape refused: {error}"));
    assert_eq!(cancelled["outcome"], "set_aside", "{cancelled}");
    let (receipt, _) = manager.receipt("lead", "teach-1").unwrap();
    assert!(
        !receipt["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("keeps holding"),
        "{receipt}"
    );
}
