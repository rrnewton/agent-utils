//! `#3091 headless-muse-honesty`: doctor diagnoses a wrapper record
//! from its wrapper, queue and event log, never from a pane it does
//! not have.

use super::*;

fn headless_lead(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "muse".to_owned(),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    manager
}

fn doctor_row(manager: &ManagedAgents<'_, Fake>) -> Value {
    manager.doctor(false).unwrap()["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "lead")
        .unwrap()
        .clone()
}

/// A fake wrapper answering status for `session`, bound before doctor
/// asks so a probe can never see an absent socket.
fn serve_wrapper(directory: &Path, answer: Value) {
    let (sender, receiver) = crate::headless::control::channel();
    crate::headless::control::serve(
        &crate::headless::control::socket_path(directory),
        sender,
        |request| request,
    )
    .unwrap();
    std::thread::spawn(move || {
        while let Ok(request) = receiver.recv() {
            let _ = request.reply.send(answer.clone());
        }
    });
}

#[test]
fn doctor_names_a_dead_wrapper_not_a_missing_pane() {
    let fixture = Fixture::new();
    let manager = headless_lead(&fixture);
    let row = doctor_row(&manager);
    assert_eq!(row["findings"], json!(["wrapper-not-running"]), "{row}");
    assert!(row["headless"]["session"].is_string(), "{row}");
    assert_eq!(row["headless"]["queue_state"]["pending"], 0);
    // Herdr being down changes nothing: a headless-only registry
    // needs no pane census.
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    let row = doctor_row(&manager);
    assert_eq!(row["findings"], json!(["wrapper-not-running"]), "{row}");
}

#[test]
fn doctor_is_clean_for_a_live_wrapper_without_a_viewer() {
    let fixture = Fixture::new();
    let manager = headless_lead(&fixture);
    let record = manager.load("lead").unwrap();
    let session = record.headless_session().unwrap();
    serve_wrapper(
        &manager.directory("lead").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "session": session,
               "wrapper_pid": 111, "harness_pid": 222, "running_turn": null}),
    );
    let report = manager.doctor(false).unwrap();
    let row = &report["records"][0];
    assert_eq!(row["findings"], json!([]), "{row}");
    assert_eq!(row["headless"]["wrapper"]["harness_pid"], 222);
}

#[test]
fn doctor_names_a_gone_viewer_a_wrong_session_and_a_failed_turn() {
    let fixture = Fixture::new();
    let manager = headless_lead(&fixture);
    let mut record = manager.load("lead").unwrap();
    // The record production creates (#3091 review): no pane at all,
    // and the console viewer in its own tab field.
    assert!(record.pane_id.is_none());
    record.set_viewer_tab(Some("w1:t9"));
    manager.save(&record).unwrap();
    let directory = manager.directory("lead").unwrap();
    let mut writer =
        crate::headless::events::EventWriter::open(&directory.join("events"), "lead").unwrap();
    writer.begin_turn();
    writer.append("turn.started", None, json!({})).unwrap();
    writer
        .append(
            "turn.completed",
            None,
            json!({"outcome": "error", "error": {"class": "quota",
                   "kind": "modelError", "message": "usage exhausted",
                   "retryable": false}}),
        )
        .unwrap();
    drop(writer);
    serve_wrapper(
        &directory,
        json!({"ok": true, "status": "idle", "busy": false,
               "session": "00000000-0000-4000-8000-000000000000",
               "wrapper_pid": 111, "harness_pid": null}),
    );
    let row = doctor_row(&manager);
    let findings: Vec<&str> = row["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in [
        "viewer-missing",
        "headless-turn-failed",
        "wrapper-session-mismatch",
        "headless-harness-not-running",
    ] {
        assert!(findings.contains(&expected), "{findings:?}");
    }
    assert!(!findings.contains(&"pane-missing"), "{findings:?}");
    assert!(!findings.contains(&"harness-exited"), "{findings:?}");
    assert_eq!(row["headless"]["last_error"]["class"], "quota", "{row}");
}

#[test]
fn doctor_names_unreadable_evidence_and_a_quarantined_input() {
    // #3091 review: a wrapper answering status beside a sealed
    // event log and unsafe queue phases read clean, and a running
    // lane with quarantined input said nothing.
    let fixture = Fixture::new();
    let manager = headless_lead(&fixture);
    let record = manager.load("lead").unwrap();
    let session = record.headless_session().unwrap();
    let directory = manager.directory("lead").unwrap();
    serve_wrapper(
        &directory,
        json!({"ok": true, "status": "idle", "busy": false, "session": session,
               "wrapper_pid": 111, "harness_pid": 222, "running_turn": null}),
    );
    assert_eq!(doctor_row(&manager)["findings"], json!([]));
    // A pipe at a canonical segment name, and a file where a queue
    // phase directory belongs.
    let events = directory.join("events");
    std::fs::create_dir_all(&events).unwrap();
    let fifo = std::ffi::CString::new(events.join("9.jsonl").to_string_lossy().as_bytes()).unwrap();
    // SAFETY: mkfifo on a fresh path in the fixture.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let queue = manager.queue("lead").unwrap();
    let failed = queue.join("failed");
    let _ = std::fs::remove_dir_all(&failed);
    std::fs::write(&failed, "not a directory").unwrap();
    let row = doctor_row(&manager);
    let findings: Vec<&str> = row["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(findings.contains(&"headless-evidence-unreadable"), "{row}");
    assert!(
        row["headless"]["evidence_errors"]
            .as_array()
            .is_some_and(|e| e.len() >= 2),
        "{row}"
    );
    assert!(row["headless"]["queue_state"]["failed"].is_null(), "{row}");
    // Readable again, with one quarantined input: that alone is the
    // finding.
    std::fs::remove_file(events.join("9.jsonl")).unwrap();
    std::fs::remove_file(&failed).unwrap();
    std::fs::create_dir_all(&failed).unwrap();
    // Queue phases are private by contract; a 0755 recreation would
    // rightly stay unreadable evidence.
    std::fs::set_permissions(&failed, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(failed.join("lost-1.json"), "{}").unwrap();
    let row = doctor_row(&manager);
    assert_eq!(
        row["findings"],
        json!(["headless-input-quarantined"]),
        "{row}"
    );
    assert_eq!(row["headless"]["paused"], false);
}

#[test]
fn a_chat_wake_settles_inflight_and_duplicate_inputs() {
    // #3091 review: the chat drain snapshotted the inbox alone,
    // while the bridge reads an in-flight input as pending, so one
    // the harness may already have taken could vanish unnoted.
    let fixture = Fixture::new();
    let manager = headless_lead(&fixture);
    let queue = manager.queue("lead").unwrap();
    for lane in ["inbox", "inflight"] {
        std::fs::create_dir_all(queue.join(lane)).unwrap();
        std::fs::set_permissions(queue.join(lane), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let item = r#"{"id":"held-1","text":"hi","queued_at":1.0}"#;
    std::fs::write(queue.join("inflight/held-1.json"), item).unwrap();
    let result = manager.drain("lead", DrainOptions::default()).unwrap();
    assert_eq!(result.pending, ["held-1"], "{result:?}");
    // The same input in two phases cannot be read: unknown, noted
    // by the bridge, never a vacuous delivered.
    std::fs::write(queue.join("inbox/held-1.json"), item).unwrap();
    let result = manager.drain("lead", DrainOptions::default()).unwrap();
    assert_eq!(result.unknown, ["held-1"], "{result:?}");
    assert_eq!(result.outcome, agent::QueueOutcome::Unknown);
}

#[test]
fn a_headless_receipt_carries_the_harness_refusal() {
    // #3154: the receipt answered `failed` and sent the sender to a
    // transcript that holds nothing about an input command intake
    // never saw.
    let fixture = Fixture::new();
    let manager = headless_lead(&fixture);
    let queue = manager.queue("lead").unwrap();
    let failed = queue.join("failed");
    std::fs::create_dir_all(&failed).unwrap();
    std::fs::set_permissions(&failed, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        failed.join("m1.json"),
        json!({"id": "m1", "text": "hi", "queued_at": 1.0,
               "delivery_attempts": 1, "harness_refusal_attempts": 1,
               "harness_refusal": {"code": -32030, "kind": "commandRejected",
                   "reason": "workspace_missing", "retryable": false,
                   "retryable_basis": "error_table",
                   "message": "the session has no workspace"},
               "delivery_error": "the harness refused the input · code -32030"})
        .to_string(),
    )
    .unwrap();
    agent_queue::queue::failed_metadata(
        &failed.join("m1.json"),
        "harness_refused",
        "the harness refused the input · code -32030",
    )
    .unwrap();
    let (receipt, code) = manager.receipt("lead", "m1").unwrap();
    assert_eq!(code, agent::RECEIPT_FAILED, "{receipt}");
    assert_eq!(receipt["state"], "failed");
    assert_eq!(receipt["harness_refusal"]["code"], -32030, "{receipt}");
    assert_eq!(receipt["harness_refusal_attempts"], 1);
    assert!(
        receipt["reason"].as_str().unwrap().contains("-32030"),
        "{receipt}"
    );
    assert!(
        receipt["resend"]
            .as_str()
            .unwrap()
            .contains("won't duplicate it"),
        "{receipt}"
    );
    // #3154 review: the same stamp on an item a later attempt filed
    // ambiguously decides nothing. Backpressure returned this one,
    // and the acknowledgement deadline filed its next attempt, so
    // the harness may well have queued it and the receipt must keep
    // sending its sender to the transcript.
    std::fs::write(
        failed.join("m2.json"),
        json!({"id": "m2", "text": "hi again", "queued_at": 1.0,
               "delivery_attempts": 2, "harness_refusal_attempts": 1,
               "possibly_submitted": true,
               "harness_refusal": {"code": -32031, "kind": "backpressured",
                   "retryable": true, "retryable_basis": "error_table",
                   "message": "command admission is full"},
               "delivery_error":
                   "the harness did not acknowledge the input within 30 s"})
        .to_string(),
    )
    .unwrap();
    agent_queue::queue::failed_metadata(
        &failed.join("m2.json"),
        "possibly_submitted",
        "the harness did not acknowledge the input within 30 s",
    )
    .unwrap();
    let (receipt, code) = manager.receipt("lead", "m2").unwrap();
    assert_eq!(code, agent::RECEIPT_FAILED, "{receipt}");
    assert_eq!(receipt["harness_refusal"]["code"], -32031, "{receipt}");
    let resend = receipt["resend"].as_str().unwrap();
    assert!(!resend.contains("won't duplicate it"), "{receipt}");
    assert!(
        resend.contains("reading the agent's transcript"),
        "{receipt}"
    );
}
