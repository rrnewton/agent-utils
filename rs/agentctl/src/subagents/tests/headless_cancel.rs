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
}
