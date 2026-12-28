use super::*;

const TIMEOUT: Duration = Duration::from_secs(30);

fn kill_owned(fixture: &Fixture, record: &AgentRecord) {
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
}

fn recoverable(harness: &str, reports_session: bool) -> (Fixture, AgentRecord) {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .client
        .report_session
        .store(reports_session, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: harness.to_owned(),
                harness_args: match harness {
                    "claude" => vec!["--dangerously-skip-permissions".to_owned()],
                    "codex" => vec!["--yolo".to_owned()],
                    _ => vec!["--approval-mode=never".to_owned()],
                },
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    kill_owned(&fixture, &record);
    if harness == "muse" {
        // A live Muse pane shows its composer frame; restart's verified
        // idle proof reads it (#2838), so present an idle frame by default.
        let rule = "─".repeat(40);
        *fixture.client.screen.lock().unwrap() = Some(format!(
            "old transcript\n{rule}\n❯\n{rule}\nmodel-a-preview · xhigh · /work · YOLO\n"
        ));
    }
    (fixture, record)
}

/// A live, idle Muse worker with a recorded session, ready to restart.
fn live_muse_worker() -> (Fixture, AgentRecord) {
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    (fixture, old)
}

#[test]
fn restart_launches_the_recorded_override_and_clears_the_stale_resolved_model() {
    // #2838 agentctl-model-failure-idle: the override is visible in
    // effective_args before the restart, the relaunched vector names it,
    // and the withdrawn resolved model does not survive capture (no
    // journal is readable here, so the declared model stands).
    let (fixture, mut old) = live_muse_worker();
    old.resolved_model = Some("model-a".to_owned());
    fixture.manager().save(&old).unwrap();
    TEST_HARNESS_HOME.with(|slot| *slot.borrow_mut() = Some(fixture.root.join("empty-home")));
    let manager = fixture.manager();
    manager.set_model("worker", "model-second").unwrap();
    let row = manager.status_showing("worker", true).unwrap();
    let args: Vec<String> = serde_json::from_value(row["effective_args"].clone()).unwrap();
    let at = args
        .iter()
        .position(|arg| arg == "--model")
        .expect("override in effective_args");
    assert_eq!(args[at + 1], "model-second", "{args:?}");
    let result = manager
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    let record = manager.load("worker").unwrap();
    let at = record
        .arguments
        .iter()
        .position(|arg| arg == "--model")
        .unwrap();
    assert_eq!(
        record.arguments[at + 1],
        "model-second",
        "{:?}",
        record.arguments
    );
    assert_eq!(record.resolved_model, None);
    assert_eq!(
        manager.status("worker").unwrap()["effective_model"],
        "model-second"
    );
    TEST_HARNESS_HOME.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn restart_refuses_before_exit_when_the_recorded_cwd_is_gone() {
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    old.cwd = "/nonexistent-restart-cwd".to_owned();
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("starting directory"), "{error}");
    // Nothing was exited: no /exit was typed into the pane.
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not touch the harness"
    );
}

#[test]
fn restart_refuses_to_drop_queued_ui_input_and_discard_records_it() {
    // #2045: Muse's `◆ Queued input` block lives in the TUI, not in
    // agentctl's queue; exiting drops it with no replay. Refuse, naming
    // the entry, until the caller explicitly discards it.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    let rule = "─".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "◆ Queued input\n└ stale recovery request, do not act on it\n\n{rule}\n❯\n{rule}\nmodel-a-preview · xhigh · /work · YOLO\n"
    ));
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("stale recovery request, do not act on it"),
        "{error}"
    );
    assert!(
        error.to_string().contains("--discard-queued-input"),
        "{error}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not exit the harness"
    );
    // With the explicit discard, the restart proceeds and records what
    // was dropped in its report (and in the restart journal it wrote).
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(30),
            TIMEOUT,
            false,
            false,
            true,
        )
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(
        result["discarded_queued_input"],
        json!(["stale recovery request, do not act on it"]),
        "{result}"
    );
}

#[test]
fn restart_when_idle_exits_a_model_failure_pane_herdr_still_calls_working() {
    // #2838 agentctl-model-failure-idle: the turn ended on the model
    // failure row, the editor is idle, a monitor watches in the panel, and
    // Herdr's raw report stays working. Restart's idle test is the
    // verified status, so --when-idle fires at once instead of timing
    // out; the watching monitor is a live panel item, so the operator
    // confirms it stale with --stop-background-tasks (P1c) and the
    // report names it.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let rule = "─".repeat(80);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "  End every turn with one verdict line.\n\n  context compaction cancelled\n\n\
         ◆ model failed: model `model-a` does not exist or you lack access [request_id=req-1]\n\n\
         {rule}\n❯\n{rule}\nmain · ↓ to select\n\
         └ ◆ Watch build END  watching   39h 14m 00s\n  \
         model-a-preview · max · ctx 84% · /home/user/work · YOLO\n"
    ));
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            true,
            Duration::from_secs(5),
            TIMEOUT,
            true,
            false,
            false,
        )
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(
        result["stopped_background_items"],
        json!(["Watch build END (watching monitor)"]),
        "{result}"
    );
    assert!(
        fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "the harness was exited"
    );
    // A running turn on the same screen shape still refuses, naming it.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "◇ Calling tools (9m 39s · esc to interrupt)\n{rule}\n❯\n{rule}\nmodel-a-preview · max · /home/user/work · YOLO\n"
    ));
    let error = fixture
        .manager()
        .restart("worker", true, Duration::from_secs(1), TIMEOUT)
        .unwrap_err();
    assert!(
        error.to_string().contains("did not become idle") && error.to_string().contains("working"),
        "{error}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not exit the harness"
    );
}

#[test]
fn restart_refuses_live_panel_items_and_the_flag_records_them() {
    // #2838 agentctl-model-failure-idle (P1c): a running shell, a
    // watching monitor, a live sub-agent under the idle parent, an
    // unrecognised non-finished row (failed closed on), and a
    // collapsed row are captured by name before /exit. Without the
    // flag nothing is exited; with it the report and the re-arm notice
    // name every item, and the journal already held them at `exiting`
    // when /exit was typed.
    let (fixture, old) = live_muse_worker();
    let rule = "─".repeat(80);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "◆ Waiting on the gate.\n{rule}\n❯\n{rule}\nmain · ↓ to select\n├ ◈ Run the gate  running   19s\n├ ◆ Watch build END  watching   39h 14m 00s\n├ ◇ counter ·3  shared · count the files  12s\n├ ◆ Mystery item  paused  5s\n└ +2\n  model-a-preview · max · /home/user/work · YOLO\n"
    ));
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(5), TIMEOUT)
        .unwrap_err()
        .to_string();
    for named in [
        "Run the gate (running shell)",
        "Watch build END (watching monitor)",
        "counter ·3  shared · count the files (live sub-agent)",
        "Mystery item  paused (unrecognised panel item, state not shown)",
        "+2 more panel item(s) the panel does not name",
        "--stop-background-tasks",
        "nothing was exited",
    ] {
        assert!(error.contains(named), "{named}: {error}");
    }
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not exit the harness"
    );
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", old.token));
    let at_exit: Arc<Mutex<Option<Value>>> = Arc::default();
    let seen = Arc::clone(&at_exit);
    *fixture.client.on_run.lock().unwrap() = Some(Box::new(move |text| {
        if text == "/exit" {
            *seen.lock().unwrap() =
                Some(serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap());
        }
    }));
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(5),
            TIMEOUT,
            true,
            false,
            false,
        )
        .unwrap();
    let items = json!([
        "Run the gate (running shell)",
        "Watch build END (watching monitor)",
        "counter ·3  shared · count the files (live sub-agent)",
        "Mystery item  paused (unrecognised panel item, state not shown)",
        "+2 more panel item(s) the panel does not name (state not shown)"
    ]);
    // Captured before /exit, not after it: the journal the /exit run
    // itself saw was already at `exiting`, items and all.
    let at_exit = at_exit.lock().unwrap().clone().unwrap();
    assert_eq!(at_exit["phase"], "exiting", "{at_exit}");
    assert_eq!(at_exit["stopped_background_items"], items, "{at_exit}");
    assert_eq!(result["stopped_background_items"], items, "{result}");
    // The re-arm notice, wherever its queue document settled, names
    // the same items.
    let mut texts = String::new();
    let mut stack = vec![fixture.manager().queue("worker").unwrap()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if entry.path().is_dir() {
                stack.push(entry.path());
            } else if let Ok(text) = std::fs::read_to_string(entry.path()) {
                texts.push_str(&text);
            }
        }
    }
    assert!(texts.contains("re-arm what is still wanted"), "{texts}");
    for item in items.as_array().unwrap() {
        let item = item.as_str().unwrap();
        assert!(texts.contains(item), "{item}: {texts}");
    }
}

#[test]
fn restart_refuses_when_the_pre_exit_capture_cannot_be_read() {
    // #2838: the screen right before /exit decides both the queued
    // UI input and the panel capture, so a failed read refuses naming
    // the failure instead of reading as an empty, clean screen. The
    // two idle proofs read first; the capture is the read that fails.
    let (fixture, _old) = live_muse_worker();
    *fixture.client.reads_before_read_failure.lock().unwrap() = Some(2);
    let error = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(5),
            TIMEOUT,
            true,
            false,
            true,
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("pane screen could not be read before exit")
            && error.contains("capture failed")
            && error.contains("nothing was exited"),
        "{error}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not exit the harness"
    );
}

#[test]
fn restart_resumes_an_exiting_journal_whose_harness_is_gone() {
    // #2838: the interruption landed during or just after /exit, with
    // the notes journalled at `exiting` and the harness gone. The
    // rerun skips the exit and reports and re-arms from the journal,
    // under no stale-confirmation flag of its own.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", old.token));
    agent::create_private_directory(
        journal.parent().unwrap(),
        "test restart journals",
        false,
        false,
    )
    .unwrap();
    fs::write(
        &journal,
        json!({
            "schema": "agentctl-restart/v1", "name": "worker",
            "old_token": old.token, "session": "sess-1",
            "phase": "exiting", "started_at": 0.0,
            "discarded_queued_input": ["stale recovery request"],
            "stopped_background_items": ["counter ·3  shared · count the files (live sub-agent)"],
        })
        .to_string(),
    )
    .unwrap();
    // The relaunch fails readiness and leaves a revive journal: the
    // promoted `exited` journal still lets a restart rerun finish it.
    fixture
        .client
        .fail_ready_once
        .store(true, Ordering::Relaxed);
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("rerun `agentctl restart worker`"), "{error}");
    let promoted = serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap();
    assert_eq!(promoted["phase"], "exited", "{promoted}");
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(
        result["stopped_background_items"],
        json!(["counter ·3  shared · count the files (live sub-agent)"]),
        "{result}"
    );
    assert_eq!(
        result["discarded_queued_input"],
        json!(["stale recovery request"]),
        "{result}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "the harness was gone; nothing was exited again"
    );
    assert!(
        !journal.exists(),
        "a completed restart consumes its journal"
    );
}

#[test]
fn restart_recaptures_an_exiting_journal_whose_harness_still_lives() {
    // #2838: `exiting` with the harness alive means the exit never
    // took. The rerun exits afresh under its own flags: without the
    // flag it refuses on the panel in front of it, not the journalled
    // one, and with it the new capture replaces the old list whole.
    let (fixture, old) = live_muse_worker();
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", old.token));
    agent::create_private_directory(
        journal.parent().unwrap(),
        "test restart journals",
        false,
        false,
    )
    .unwrap();
    fs::write(
        &journal,
        json!({
            "schema": "agentctl-restart/v1", "name": "worker",
            "old_token": old.token, "session": "sess-1",
            "phase": "exiting", "started_at": 0.0,
            "discarded_queued_input": ["an input the first exit never dropped"],
            "stopped_background_items": ["Gone already (watching monitor)"],
        })
        .to_string(),
    )
    .unwrap();
    let rule = "─".repeat(80);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "◆ Waiting on the gate.\n{rule}\n❯\n{rule}\nmain · ↓ to select\n└ ◆ Watch build END  watching   39h 14m 00s\n  model-a-preview · max · /home/user/work · YOLO\n"
    ));
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(5), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("Watch build END"), "{error}");
    assert!(!error.contains("Gone already"), "{error}");
    // The refusal left the journal as it was.
    let kept: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    assert_eq!(kept["phase"], "exiting", "{kept}");
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(5),
            TIMEOUT,
            true,
            false,
            false,
        )
        .unwrap();
    assert_eq!(
        result["restart_journal"], "exiting-recaptured-completed",
        "{result}"
    );
    assert_eq!(
        result["stopped_background_items"],
        json!(["Watch build END (watching monitor)"]),
        "{result}"
    );
    assert_eq!(result["discarded_queued_input"], json!([]), "{result}");
    assert!(
        !journal.exists(),
        "a completed restart consumes its journal"
    );
}

#[test]
fn restart_refuses_a_live_pane_with_a_queued_prompt() {
    // #2838 agentctl-model-failure-idle: idle also means an empty
    // agentctl queue, and the refusal names how much is queued.
    let (fixture, _old) = live_muse_worker();
    let queue = fixture.manager().queue("worker").unwrap();
    agent::enqueue(&queue, "still waiting", Some("m-queued")).unwrap();
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(5), TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("1 prompt(s) queued"), "{error}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not exit the harness"
    );
}

#[test]
fn restart_refuses_when_the_record_or_pane_changes_during_the_idle_proof() {
    // #2838 agentctl-model-failure-idle: the proof is bound to the
    // captured pane, generation, and harness, so a move, a reused
    // registration, or another harness in the pane refuses instead of
    // exiting whatever the capture pointed at.
    for change in ["pane_id", "token", "harness"] {
        let (fixture, _old) = live_muse_worker();
        let path = fixture.root.join("registry/agents/worker/agent.json");
        let done = Arc::new(AtomicBool::new(false));
        let changed = Arc::clone(&done);
        *fixture.client.on_read.lock().unwrap() = Some(Box::new(move || {
            if changed.swap(true, Ordering::SeqCst) {
                return;
            }
            let mut document = agent::read_private_json(&path).unwrap();
            document[change] = json!(match change {
                "pane_id" => "w9:p9",
                "token" => "replacement-generation",
                _ => "claude",
            });
            agent::atomic_json(&path, &document).unwrap();
        }));
        let error = fixture
            .manager()
            .restart("worker", true, Duration::from_secs(5), TIMEOUT)
            .unwrap_err();
        assert!(
            error.to_string().contains("changed while waiting to exit")
                && error.to_string().contains("nothing was exited"),
            "{change}: {error}"
        );
        assert!(
            !fixture
                .client
                .runs
                .lock()
                .unwrap()
                .iter()
                .any(|run| run.contains("/exit")),
            "{change}: a refused restart must not exit the harness"
        );
    }
    // The captured pane itself reporting another harness is a reuse too.
    let (fixture, old) = live_muse_worker();
    let pane = old.pane_id.clone().unwrap();
    fixture
        .client
        .launches
        .lock()
        .unwrap()
        .get_mut(&pane)
        .unwrap()
        .0 = "claude".to_owned();
    let error = fixture
        .manager()
        .restart("worker", true, Duration::from_secs(5), TIMEOUT)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("reports claude, not the captured muse"),
        "{error}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not exit the harness"
    );
}

#[test]
fn restart_resumes_from_an_exited_journal_without_exiting_again() {
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    // A previous restart wrote its journal and exited the harness, then
    // was interrupted: the rerun must skip the exit and revive.
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", old.token));
    agent::create_private_directory(
        journal.parent().unwrap(),
        "test restart journals",
        false,
        false,
    )
    .unwrap();
    fs::write(
        &journal,
        json!({
            "schema": "agentctl-restart/v1", "name": "worker",
            "old_token": old.token, "session": "sess-1",
            "phase": "exited", "started_at": 0.0,
            "stopped_background_items": ["Watch build END (watching monitor)"],
        })
        .to_string(),
    )
    .unwrap();
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["restart_journal"], "resumed-after-exit");
    // #2838: the panel is gone with the harness, so the journal's list
    // is what the resumed restart reports.
    assert_eq!(
        result["stopped_background_items"],
        json!(["Watch build END (watching monitor)"]),
        "{result}"
    );
    assert!(
        !journal.exists(),
        "a completed restart consumes its journal"
    );
}

#[test]
fn a_restart_waits_out_a_harness_that_outlives_its_exit_and_drops_stale_journals() {
    // #1023: Muse prints its resume hint and the pane shows a shell while its runtime lives on;
    // the restart ends that leftover instead of letting revive refuse a live harness.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    fixture
        .client
        .linger_after_exit
        .store(true, Ordering::Relaxed);
    // A journal an earlier generation's restart left at "exited".
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test restart journals", false, false).unwrap();
    let stale = restarts.join("1794000000000000000-1.json");
    fs::write(
        &stale,
        json!({
            "schema": "agentctl-restart/v1", "name": "worker",
            "old_token": "1794000000000000000-1", "session": "sess-0",
            "phase": "exited", "started_at": 0.0,
        })
        .to_string(),
    )
    .unwrap();
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    let pinned = old.custom_process_identity.as_ref().unwrap().pid;
    assert!(fixture.client.ended.lock().unwrap().contains(&pinned));
    assert!(!stale.exists(), "a stale restart journal is dropped");
}

#[test]
fn a_restart_whose_relaunch_fails_says_the_harness_exited_and_how_to_finish() {
    // #1023: the harness exits, then the relaunch fails; the error says so and names the
    // command that finishes it, and the restart journal is left at "exited". #2838: that
    // command is the restart itself, never a bare revive, so the rerun consumes the
    // journal (and any revive journal its own relaunch left) and its report still names
    // what the exit stopped.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    fixture
        .client
        .fail_ready_once
        .store(true, Ordering::Relaxed);
    let rule = "─".repeat(80);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "◆ Waiting on the gate.\n{rule}\n❯\n{rule}\nmain · ↓ to select\n└ ◆ Watch build END  watching   39h 14m 00s\n  model-a-preview · max · /home/user/work · YOLO\n"
    ));
    let error = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(30),
            TIMEOUT,
            true,
            false,
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("exited its harness but could not relaunch it"),
        "{error}"
    );
    assert!(
        error.contains("rerun `agentctl restart worker` with the same flags"),
        "{error}"
    );
    assert!(error.contains("rather than a bare revive"), "{error}");
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", old.token));
    let phase = serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap();
    assert_eq!(phase["phase"], "exited");
    assert_eq!(
        phase["stopped_background_items"],
        json!(["Watch build END (watching monitor)"]),
        "{phase}"
    );
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(30),
            TIMEOUT,
            true,
            false,
            false,
        )
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["restart_journal"], "resumed-after-exit", "{result}");
    assert_eq!(
        result["stopped_background_items"],
        json!(["Watch build END (watching monitor)"]),
        "{result}"
    );
    assert!(
        !journal.exists(),
        "a completed restart consumes its journal"
    );
    // A harness already out is journalled before its relaunch too, so
    // the same rerun owns a revive journal that relaunch leaves.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    fixture
        .client
        .fail_ready_once
        .store(true, Ordering::Relaxed);
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("rerun `agentctl restart worker`"), "{error}");
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["restart_journal"], "resumed-after-exit", "{result}");
}

#[test]
fn restart_drains_prompts_queued_during_the_restart_window() {
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    // A prompt that reached the old generation while it was down: revive
    // carries it into the new session with its own id and drains it (#1413).
    // The restarted Muse sits at an idle composer, ready to be drained into.
    *fixture.client.muse_editor.lock().unwrap() = Some(
        super::herdr_compatibility::MuseEditor::new("Launch overrides", false, None),
    );
    let queue = fixture.root.join("registry/agents/worker/queue/inbox");
    agent::create_private_directory(&queue, "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join("m-1.json"),
        &json!({"id": "m-1", "text": "[from lane-a via agentctl · reply: agentctl send lane-a]\nplease run the gate"}),
    )
    .unwrap();
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(
        result["replayed_prompts"],
        json!([{"old_id": "m-1", "new_id": "m-1", "lane": "inbox"}]),
        "{result}"
    );
    assert_eq!(result["queued_delivered"], json!(["m-1"]), "{result}");
    assert!(
        fixture
            .client
            .literal_pastes
            .lock()
            .unwrap()
            .iter()
            .any(|(_, text)| text.contains("please run the gate")),
        "the replayed prompt was typed into the restarted session"
    );
}

#[test]
fn revive_delivers_three_queued_prompts_in_order_and_archives_none() {
    // #1413 acceptance: queue three messages to a dead agent, revive it, and all three
    // are delivered in order, with none archived.
    let (fixture, _old) = recoverable("claude", false);
    let queue = fixture.root.join("registry/agents/worker/queue/inbox");
    agent::create_private_directory(&queue, "test queue lane", true, false).unwrap();
    for (index, id) in ["m-1", "m-2", "m-3"].iter().enumerate() {
        agent::atomic_json(
            &queue.join(format!("{id}.json")),
            // Queued moments ago: inside the registry's pending bound (#2874), which sets aside a
            // prompt that waited six hours untyped.
            &json!({"id": id, "text": format!("queued prompt {id}"),
                    "queued_at": agent_queue::queue::unix_seconds() - 10.0 + index as f64}),
        )
        .unwrap();
    }
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(
        result["queued_delivered"],
        json!(["m-1", "m-2", "m-3"]),
        "{result}"
    );
    assert_eq!(result["queued_archived"], json!([]), "{result}");
    assert_eq!(result["queued_pending"], json!([]), "{result}");
    for id in ["m-1", "m-2", "m-3"] {
        assert_eq!(
            fixture.manager().message_state("worker", id).unwrap(),
            Some(crate::agent::QueueMessageState::Processed),
            "{result}"
        );
    }
}

#[test]
fn revive_archives_an_expired_item_with_its_reason_and_status_counts_it() {
    // #1413: an expired item is archived with its reason, and status shows the count.
    let (fixture, _old) = recoverable("claude", false);
    let queue = fixture.root.join("registry/agents/worker/queue/inbox.v2");
    agent::create_private_directory(&queue, "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join("m-expired.json"),
        &json!({"id": "m-expired", "text": "too late", "queued_at": 100.0, "not_after": 1}),
    )
    .unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    let archived = result["queued_archived"].as_array().unwrap();
    assert_eq!(archived.len(), 1, "{result}");
    assert_eq!(archived[0]["id"], "m-expired", "{result}");
    assert_eq!(archived[0]["reason"], "expired", "{result}");
    assert_eq!(result["queued_delivered"], json!([]), "{result}");
    assert_eq!(
        fixture
            .manager()
            .message_state("worker", "m-expired")
            .unwrap(),
        Some(crate::agent::QueueMessageState::Cancelled),
        "{result}"
    );
    let status = fixture.manager().status("worker").unwrap();
    assert_eq!(status["queued_archived_undelivered"], json!(1), "{status}");
}

#[test]
fn revive_reports_an_inflight_item_as_uncertain_and_never_retypes_it() {
    // #1413: a prompt typed into the old pane whose outcome is unknown stays uncertain.
    let (fixture, _old) = recoverable("claude", false);
    let queue = fixture.root.join("registry/agents/worker/queue/inflight");
    agent::create_private_directory(&queue, "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join("m-uncertain.json"),
        &json!({"id": "m-uncertain", "text": "maybe typed", "queued_at": 100.0}),
    )
    .unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(
        result["queued_uncertain"].as_array().unwrap().len(),
        1,
        "{result}"
    );
    assert_eq!(result["queued_delivered"], json!([]), "{result}");
    assert_eq!(
        fixture
            .manager()
            .message_state("worker", "m-uncertain")
            .unwrap(),
        Some(crate::agent::QueueMessageState::Failed),
        "{result}"
    );
}

/// Simulate a hand restart in the recorded pane: a new harness process
/// whose argv resumes `session`, while the record still pins the old pid.
fn hand_restarted(fixture: &Fixture, old: &AgentRecord, session: &str) {
    let pane = old.pane_id.clone().unwrap();
    let new_pid = 987_654_u64;
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert(pane.clone(), new_pid);
    fixture.client.custom_processes.lock().unwrap().insert(
        pane,
        CustomProcessIdentity {
            version: 1,
            boot_id: "22222222-3333-4444-5555-666666666666".to_owned(),
            pid: new_pid,
            starttime_ticks: new_pid,
            executable_device: 5,
            executable_inode: 6,
        },
    );
    // The hand-restarted process runs the recorded launch argv resumed.
    let mut command_line = vec!["/usr/local/bin/muse".to_owned()];
    if let Some(spec) = old.launch_spec.as_ref() {
        if let Some(argv) = spec["argv"].as_array() {
            command_line.extend(
                argv.iter()
                    .filter_map(|value| value.as_str().map(str::to_owned)),
            );
        }
    }
    command_line.extend(["resume".to_owned(), session.to_owned()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(new_pid, command_line);
}

#[test]
fn auto_repin_repins_a_hand_restarted_harness_and_refuses_mismatches() {
    // Positive: same pane, same terminal, argv resumes the recorded session.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    old.arguments = vec!["--model".to_owned(), "m".to_owned()];
    fixture.manager().save(&old).unwrap();
    let old_pid = old.custom_process_identity.clone().unwrap().pid;
    hand_restarted(&fixture, &old, "sess-1");
    assert!(fixture.manager().auto_repin_resumed("worker"));
    let repinned = fixture.manager().load("worker").unwrap();
    assert_ne!(
        repinned
            .custom_process_identity
            .as_ref()
            .map(|identity| identity.pid),
        Some(old_pid),
        "the record now pins the new harness"
    );

    // Refusal: the running argv resumes a different session.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    old.arguments = vec!["--model".to_owned(), "m".to_owned()];
    fixture.manager().save(&old).unwrap();
    let before = fixture.manager().load("worker").unwrap();
    hand_restarted(&fixture, &old, "someone-elses-session");
    assert!(!fixture.manager().auto_repin_resumed("worker"));
    assert_eq!(fixture.manager().load("worker").unwrap(), before);

    // Refusal: the pane's terminal is not the recorded terminal.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    old.terminal_id = Some("term-not-the-panes".to_owned());
    old.arguments = vec!["--model".to_owned(), "m".to_owned()];
    fixture.manager().save(&old).unwrap();
    let before = fixture.manager().load("worker").unwrap();
    hand_restarted(&fixture, &old, "sess-1");
    assert!(!fixture.manager().auto_repin_resumed("worker"));
    assert_eq!(fixture.manager().load("worker").unwrap(), before);

    // Refusal: a foreign program holds the pane (no resume argv at all).
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    old.arguments = vec!["--model".to_owned(), "m".to_owned()];
    fixture.manager().save(&old).unwrap();
    let before = fixture.manager().load("worker").unwrap();
    hand_restarted(&fixture, &old, "sess-1");
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(987_654, vec!["bash".to_owned()]);
    assert!(!fixture.manager().auto_repin_resumed("worker"));
    assert_eq!(fixture.manager().load("worker").unwrap(), before);
}

/// The prompts an unrestored-custody carry file holds now.
fn carry_ids(carry: &Path) -> Value {
    let doc: Value = serde_json::from_slice(&fs::read(carry).unwrap()).unwrap();
    doc["orphan_custody_unrestored"].clone()
}

fn journal_path(fixture: &Fixture, record: &AgentRecord) -> PathBuf {
    fixture
        .root
        .join("registry/.revives")
        .join(format!("{}.json", record.token))
}

fn stage_path(fixture: &Fixture, record: &AgentRecord) -> PathBuf {
    fixture
        .root
        .join("registry/.revives")
        .join(&record.token)
        .join("new")
}

pub(super) type FileSnapshot = BTreeMap<PathBuf, (u64, u64, u32, Option<Vec<u8>>)>;

pub(super) fn files(path: &Path) -> FileSnapshot {
    fn visit(root: &Path, path: &Path, result: &mut FileSnapshot) {
        // The lock-waiter visibility directory is not registry content:
        // `lock_wait::register` creates `.waiting/<agent>` whenever a
        // lifecycle lock is contended, and only the record inside it is
        // removed afterwards. Whether a given call contended depends on
        // scheduling, so counting the directory makes this snapshot a
        // timing test; its records are asserted through the lock tests.
        if path.file_name().is_some_and(|name| name == ".waiting") && path != root {
            return;
        }
        let metadata = fs::symlink_metadata(path).unwrap();
        result.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            (
                metadata.dev(),
                metadata.ino(),
                metadata.mode(),
                metadata.is_file().then(|| fs::read(path).unwrap()),
            ),
        );
        if metadata.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(path, path, &mut result);
    result
}

#[test]
fn restart_exits_and_revives_in_the_same_pane() {
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    // Undo the kill: the harness is live and idle in its recorded pane.
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    // The harness exits on /exit, returning the pane to its shell.
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted");
    assert_eq!(result["pane_id"], pane);
    assert_eq!(result["previous_pane_id"], pane);
    let new = fixture.manager().load("worker").unwrap();
    assert_ne!(new.token, old.token);
    assert_eq!(new.pane_id.as_deref(), Some(pane.as_str()));
}

#[test]
fn restart_resumes_the_launch_spec_session_when_the_top_level_field_is_empty() {
    // #948 on the real restart path (#986): a lane whose session lives
    // only in its launch spec (anchored before the top-level write)
    // restarts into that session, not into a refusal.
    let (fixture, mut old) = recoverable("muse", false);
    let mut spec = old.launch_spec.clone().expect("start recorded a spec");
    spec["native_session"] = json!({
        "agent": "muse", "value": "sess-9", "source": "caller"
    });
    old.launch_spec = Some(spec);
    old.native_session = None;
    old.session_value = None;
    old.resume = None;
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    let new = fixture.manager().load("worker").unwrap();
    assert!(
        new.arguments
            .windows(2)
            .any(|pair| pair == ["resume", "sess-9"]),
        "{:?}",
        new.arguments
    );
}

#[test]
fn restart_refuses_an_unknown_session_without_touching_the_pane() {
    let (fixture, mut old) = recoverable("muse", false);
    old.native_session = None;
    old.session_value = None;
    old.resume = None;
    fixture.manager().save(&old).unwrap();
    let before = files(&fixture.root.join("registry"));
    let runs = fixture.client.runs.lock().unwrap().len();
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(5), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no recorded or running session"), "{error}");
    // A plain restart takes the one-operation lock a switch and a
    // replace take, before it judges anything, so its empty lock
    // file is the one thing a first restart may leave behind. The
    // layout tripwires already stood in `before`, and everything
    // else — record bytes, journals, the pane — is untouched.
    let mut after = files(&fixture.root.join("registry"));
    let lock = after
        .remove(&PathBuf::from("locks/worker.operation.lock"))
        .expect("the restart never took its operation lock");
    assert_eq!(lock.3, Some(Vec::new()), "{lock:?}");
    assert_eq!(after, before);
    assert_eq!(fixture.client.runs.lock().unwrap().len(), runs);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
}

#[test]
fn revive_resumes_without_reports_using_independent_process_and_terminal_anchors() {
    let (fixture, old) = recoverable("claude", false);
    let native = old.native_session.clone().unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
    assert_eq!(result["previous_token"], old.token);
    assert_eq!(result["resume"], native.value);
    assert_eq!(result["session_value"], Value::Null);
    assert_ne!(result["token"], old.token);
    assert_eq!(result["pane_closed"], true);
    assert_eq!(result["tab_closed"], true);
    let new = fixture.manager().load("worker").unwrap();
    assert!(new.harness_anchor().is_some());
    assert!(new.terminal_id.is_some());
    assert_eq!(
        new.arguments,
        ["--resume", &native.value, "--dangerously-skip-permissions"]
    );
    assert_eq!(new.extra["revived_from"], old.token);
    assert!(
        !new.extra.contains_key("former_tokens"),
        "a registry with no edges or designation gets no new field"
    );
    assert!(new.storage_directory.is_none());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    assert_eq!(
        *fixture.client.closed.lock().unwrap(),
        [old.pane_id.clone().unwrap()]
    );
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn invalid_revive_journal_error_masks_the_token_in_its_path() {
    // #2743: a journal named after its old token must not print the token
    // when it fails validation.
    let fixture = Fixture::new();
    fixture.start(None);
    let token = "0123456789abcdef0123456789abcdef";
    let directory = fixture.root.join("registry/.revives");
    DirBuilder::new().mode(0o700).create(&directory).unwrap();
    agent::atomic_json(&directory.join(format!("{token}.json")), &json!({})).unwrap();
    // The loser prelude meets the journal list first now, and a dry
    // plan answers every judgement it can't make as a blocked row
    // naming the custody beside it, a list that won't list
    // included. The row has more places to leak the token than the
    // error did — reason, damage and warnings all quote the path —
    // so the whole document is what's checked.
    let before = files(&fixture.root.join("registry"));
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid revive journal"),
        "{plan}"
    );
    assert!(
        plan["orphan_custody_damage"]
            .to_string()
            .contains("the revive journal list couldn't be read"),
        "{plan}"
    );
    assert!(!plan.to_string().contains(token), "{plan}");
    assert!(
        plan.to_string()
            .contains(&crate::subagents::token_marker(token)),
        "{plan}"
    );
    assert_eq!(files(&fixture.root.join("registry")), before);
    // The real revive still refuses outright, on the same masked
    // terms.
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid revive journal"), "{error}");
    assert!(!error.contains(token), "{error}");
    assert!(
        error.contains(&crate::subagents::token_marker(token)),
        "{error}"
    );
}

#[test]
fn revive_accepts_the_printed_marker_and_refuses_it_after_replacement() {
    // #2743: a named revive and its dry run accept the marker of the
    // generation they inspected; the old marker refuses after replacement.
    let (fixture, old) = recoverable("claude", false);
    let marker = crate::subagents::token_marker(&old.token);
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&marker), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert!(fixture
        .manager()
        .revive("worker", true, Some("sha256:000000000000"), TIMEOUT)
        .is_err());
    let result = fixture
        .manager()
        .revive("worker", false, Some(&marker), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
    let error = fixture
        .manager()
        .revive("worker", false, Some(&marker), TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("was replaced"), "{error}");
    assert!(!error.to_string().contains(&old.token), "{error}");
}

#[test]
fn revive_with_a_pending_journal_accepts_the_printed_marker() {
    // #2743: the pending-journal checks (dry run and completion) accept the
    // marker of the interrupted generation and refuse a foreign marker.
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    let marker = crate::subagents::token_marker(&old.token);
    assert!(fixture
        .manager()
        .revive("worker", true, Some("sha256:000000000000"), TIMEOUT)
        .is_err());
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&marker), TIMEOUT)
        .unwrap();
    assert!(plan["action"].is_string(), "{plan}");
    let pane = candidate.pane_id.clone().unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(pane.clone());
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|row| row.pane_id != pane);
    let revived = fixture
        .manager()
        .revive("worker", false, Some(&marker), TIMEOUT)
        .unwrap();
    assert_eq!(revived["revived"], true, "{revived}");
}

#[test]
fn a_standing_agent_stays_standing_through_revive_until_set_otherwise() {
    // #901 watch-standing-agents: the flag is in the record, so the revived generation keeps
    // it; list and status show it, and `--no-standing` removes it.
    let (fixture, old) = recoverable("claude", false);
    let set = fixture.manager().set_standing("worker", true).unwrap();
    assert_eq!(
        set,
        json!({"name": "worker", "standing": true, "previous": false})
    );
    fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    let new = fixture.manager().load("worker").unwrap();
    assert_ne!(new.token, old.token);
    assert!(new.standing());
    assert_eq!(
        fixture.manager().status("worker").unwrap()["standing"],
        true
    );
    let cleared = fixture.manager().set_standing("worker", false).unwrap();
    assert_eq!(cleared["previous"], true);
    assert!(!fixture.manager().load("worker").unwrap().standing());
    assert!(fixture.manager().status("worker").unwrap()["standing"].is_null());
}

#[test]
fn a_viewer_tab_is_named_and_cleared_without_touching_the_pane() {
    // #1225 workspace-goal-reconciler, Phase 1: a headless agent's viewer
    // tab lives on its record, shows in status, and clears cleanly; the
    // record's pane id never moves.
    let (fixture, old) = recoverable("claude", false);
    let pane_before = fixture.manager().load("worker").unwrap().pane_id.clone();
    let set = fixture
        .manager()
        .set_viewer_tab("worker", Some("w1:t7".to_owned()))
        .unwrap();
    assert_eq!(
        set,
        json!({"name": "worker", "viewer_tab_id": "w1:t7", "viewer_kind": null, "previous": null})
    );
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some("w1:t7"));
    assert_eq!(record.pane_id, pane_before);
    assert_eq!(
        fixture.manager().status("worker").unwrap()["viewer_tab_id"],
        "w1:t7"
    );
    let cleared = fixture.manager().set_viewer_tab("worker", None).unwrap();
    assert_eq!(cleared["previous"], "w1:t7");
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.viewer_tab(), None);
    assert_eq!(record.pane_id, pane_before, "no pane ids changed");
    assert!(fixture.manager().status("worker").unwrap()["viewer_tab_id"].is_null());
    let _ = old;
}

#[test]
fn a_viewer_kind_from_a_newer_agentctl_survives_a_rewrite() {
    // #1879 + #809/#813 forward-compat: `viewer_kind` rides in the record's
    // extension map beside `viewer_tab_id`, so an older build (which stores
    // unknown extension keys untouched) loads the record, ignores the kind,
    // and keeps it through a rewrite. No launch-spec field changes.
    let (fixture, old) = recoverable("claude", false);
    let _ = old;
    fixture
        .manager()
        .set_viewer_tab_kind("worker", Some("w1:t7".to_owned()), Some("console"))
        .unwrap();
    assert_eq!(
        fixture
            .manager()
            .load("worker")
            .unwrap()
            .viewer_kind()
            .as_deref(),
        Some("console")
    );
    // Simulate the older build: rewrite through an unrelated field change
    // and confirm the kind is still on disk.
    fixture.manager().pause("worker", true).unwrap();
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let document = agent::read_private_json(&path).unwrap();
    assert_eq!(document["viewer_kind"], json!("console"), "{document}");
    assert_eq!(document["viewer_tab_id"], json!("w1:t7"), "{document}");
}

#[test]
fn revive_keeps_the_control_edges_and_answers_to_its_former_token() {
    let (fixture, old) = recoverable("claude", false);
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let mut document = agent::read_private_json(&path).unwrap();
    let edge = json!({"agent": "lieutenant", "registry": "/r", "token": "t", "proof": "assigned"});
    document["managed_by"] = edge.clone();
    document["created_by"] = edge.clone();
    agent::atomic_json(&path, &document).unwrap();
    // Only a token something names is kept: here the designation names the old generation.
    fixture.manager().coordinator_set("worker").unwrap();
    fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    let new = fixture.manager().load("worker").unwrap();
    assert_ne!(new.token, old.token);
    assert_eq!(
        fixture.manager().coordinator_show().unwrap()["state"],
        "running",
        "the designation follows the revived agent"
    );
    assert_eq!(new.former_tokens(), std::slice::from_ref(&old.token));
    assert!(new.answers_to(&old.token));
    assert_eq!(json!(new.edge(crate::subagents::control::MANAGED_BY)), edge);
    assert_eq!(json!(new.edge(crate::subagents::control::CREATED_BY)), edge);
}

#[test]
fn a_crash_between_the_debt_and_the_unlink_finishes_through_the_journal() {
    // The debt write is the last step before `finish_revive` unlinks
    // its journal, and this drives that checkpoint through the real
    // launch rather than a debt on its own. The rerun has to yield
    // to the journal, write the same debt again under a new
    // timestamp without refusing itself, unlink, and only then
    // amend — here the designation, which still names the old
    // generation and which nothing but the amendment rewrites.
    let (fixture, old) = recoverable("claude", false);
    let manager = fixture.manager();
    manager.coordinator_set("worker").unwrap();
    let registry = fixture.root.join("registry");
    let designation = || {
        agent::read_private_json(&registry.join("coordinator.json")).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(designation(), old.token);

    super::super::revive::fail_once("revive-debt");
    let error = manager
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("revive-debt"), "{error}");

    // Published, journal standing, debt standing beside it, and the
    // designation still on the generation the journal archived. The
    // record reads raw rather than through `load`, which refuses a
    // name a published journal still pins — that refusal is part of
    // the state this checkpoint exists to leave standing, so it's
    // asserted rather than walked around.
    assert!(
        manager
            .load("worker")
            .is_err_and(|error| error.to_string().contains("incomplete")),
        "the standing journal still pins the name"
    );
    let published = manager.read_record("worker").unwrap();
    assert_ne!(published.token, old.token);
    assert!(journal_path(&fixture, &old).exists(), "the journal stands");
    let journal = agent::read_private_json(&journal_path(&fixture, &old)).unwrap();
    assert_eq!(journal["phase"], "published", "{journal}");
    let debt_path = registry
        .join(".revive-debts")
        .join(format!("{}.json", published.token));
    let debt = agent::read_private_json(&debt_path).unwrap();
    assert_eq!(debt["published_token"], published.token, "{debt}");
    assert_eq!(debt["archive_identity"], old.token, "{debt}");
    assert!(
        debt["old_tokens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|token| token == &json!(old.token)),
        "{debt}"
    );
    assert_eq!(designation(), old.token);
    let launches = fixture.client.environments.lock().unwrap().len();

    // The rerun the journal's error asks for, old token and all.
    let result = manager
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(
        result["revive_debt"]["outcome"], "amended",
        "the amendment ran once the journal was gone: {result}"
    );
    assert_eq!(
        result["revive_debt"]["amendment"]["designation"], "rewritten",
        "{result}"
    );
    assert!(!journal_path(&fixture, &old).exists());
    assert!(!debt_path.exists(), "the debt settled");
    assert_eq!(designation(), published.token);
    assert_eq!(manager.load("worker").unwrap().token, published.token);
    assert_eq!(
        fixture.client.environments.lock().unwrap().len(),
        launches,
        "the rerun launched nothing again"
    );
    assert!(registry
        .join("archive")
        .join(format!("worker-{}", old.token))
        .exists());
}

#[test]
fn revive_preserves_entire_old_queue_and_requested_task_without_replaying_either() {
    let (fixture, mut old) = recoverable("codex", true);
    old.paused = true;
    old.goal = Some("Finish the original task".to_owned());
    old.goal_delivery = Some("delivered".to_owned());
    old.goal_session_id = old.session_value.clone();
    old.goal_message_id = Some("goal-1".to_owned());
    old.goal_messages
        .insert("goal-1".to_owned(), old.goal.clone().unwrap());
    old.extra
        .insert("owner_extension".to_owned(), json!({"retained":true}));
    fixture.manager().save(&old).unwrap();
    let old_directory = fixture.root.join("registry/agents/worker");
    let queue = old_directory.join("queue");
    agent::create_private_directory(&queue, "test old queue", false, false).unwrap();
    // Real queue documents, each naming the message its file name
    // does: the carry judges that identity before it copies
    // anything, and `pending/` isn't a lane it reads at all.
    for (directory, id) in [
        ("pending", "pending-1"),
        ("failed", "failed-1"),
        ("processed", "processed-1"),
    ] {
        let path = queue.join(directory);
        agent::create_private_directory(&path, "test queue lane", false, false).unwrap();
        agent::atomic_json(
            &path.join(format!("{id}.json")),
            &json!({"id":id, "text":"Do not replay", "lane":directory,
                    "queued_at": agent_queue::queue::unix_seconds() - 10.0}),
        )
        .unwrap();
    }
    for name in [".delivery.lock", ".binding.lock"] {
        agent::open_private_lock(&queue.join(name), "test queue lock").unwrap();
    }
    let before = files(&queue);
    let old_bytes = fs::read(old_directory.join("agent.json")).unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    let archive = PathBuf::from(result["archive"].as_str().unwrap());
    assert_eq!(files(&archive.join("queue")), before);
    let mut expected: Value = serde_json::from_slice(&old_bytes).unwrap();
    expected["lifecycle"] = json!("stopped");
    assert_eq!(
        agent::read_private_json(&archive.join("agent.json")).unwrap(),
        expected
    );
    let new = fixture.manager().load("worker").unwrap();
    assert!(new.paused);
    assert_eq!(new.goal, old.goal);
    assert_eq!(new.extra["owner_extension"], old.extra["owner_extension"]);
    assert!(
        new.goal_delivery.is_none()
            && new.goal_session_id.is_none()
            && new.goal_message_id.is_none()
    );
    assert!(new.goal_messages.is_empty());
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    let new_queue = fixture.root.join("registry/agents/worker/queue");
    assert!(
        !new_queue.join("pending/pending-1.json").exists(),
        "a directory no lane reads crossed into the live queue"
    );
    assert_eq!(
        fs::read(new_queue.join("failed/failed-1.json")).unwrap(),
        fs::read(archive.join("queue/failed/failed-1.json")).unwrap(),
        "the failed filing didn't carry whole"
    );
    assert!(
        !new_queue.join("processed/processed-1.json").exists(),
        "an ordinary processed prompt carried, where a rerun could replay it"
    );
}

#[test]
fn revive_completes_while_this_process_already_holds_the_queue_locks() {
    // #1723 agentctl-revive-binding-lock-self-deadlock: revive takes the old
    // queue's delivery and binding locks, and paths it calls back into take
    // queue locks again. flock belongs to the open file description, so the
    // second take blocked the process on itself for 25 minutes in the tmux
    // lifecycle test. Drive that exact state — both locks already held by
    // this process — and require revive to complete; on the old code this
    // test hangs, and only the harness timeout (a backstop, not the oracle)
    // ends it.
    let (fixture, old) = recoverable("codex", true);
    let queue = fixture.root.join("registry/agents/worker/queue");
    agent::create_private_directory(&queue, "test queue", false, false).unwrap();
    for name in [".delivery.lock", ".binding.lock"] {
        agent::open_private_lock(&queue.join(name), "test queue lock").unwrap();
    }
    let held = fixture.manager().queue_locks("worker").unwrap();
    assert_eq!(held.len(), 2);
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], json!(true));
    drop(held);
}

#[test]
fn revive_archived_completes_while_this_process_already_holds_the_queue_locks() {
    // #1723, the `--archived` path: revive_archived restores the archived
    // directory (same queue inode) and then revive takes its delivery and
    // binding locks. Holding both already — as an outer lifecycle path
    // would — must not make the restore wait on itself.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let queue = fixture.root.join("registry/agents/worker/queue");
    agent::create_private_directory(&queue, "test queue", false, false).unwrap();
    for name in [".delivery.lock", ".binding.lock"] {
        agent::open_private_lock(&queue.join(name), "test queue lock").unwrap();
    }
    let record = fixture.manager().load("worker").unwrap();
    let stopped = fixture.manager().stop("worker").unwrap();
    assert!(stopped["archive"].is_string(), "{stopped}");
    kill_owned(&fixture, &record);
    let archive_queue = PathBuf::from(stopped["archive"].as_str().unwrap()).join("queue");
    let mut held = Vec::new();
    for name in [".delivery.lock", ".binding.lock"] {
        let path = archive_queue.join(name);
        let file = agent::open_private_lock(&path, "test queue lock").unwrap();
        held.push(agent_queue::fsio::lock_exclusive_blocking(file, &path, name).unwrap());
    }
    let revived = fixture
        .manager()
        .revive_archived("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(revived["revived"], json!(true), "{revived}");
    drop(held);
}

/// A codex `worker` stopped into the archive, its pane dead, holding
/// `old-1` in its unrestored-custody carry.
fn archived_worker_with_carry() -> (Fixture, AgentRecord, PathBuf, PathBuf) {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let stopped = fixture.manager().stop("worker").unwrap();
    let archive = PathBuf::from(stopped["archive"].as_str().unwrap());
    kill_owned(&fixture, &record);
    let carry = super::unrestored_carry(
        &fixture.root.join("registry"),
        "worker",
        &record.token,
        &["old-1"],
    );
    (fixture, record, archive, carry)
}

#[test]
fn a_bare_revive_of_a_stopped_lane_names_the_archived_flag() {
    // #3402. Stop archived the record, so the bare revive can name
    // the flag that restores it instead of answering "unknown agent"
    // about a lane agentctl can see in its own archive. A name with
    // no archive keeps the plain unknown-agent answer, and the hint
    // restores nothing by itself.
    let (fixture, record, archive, _carry) = archived_worker_with_carry();
    let _ = record;
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "has no live record, but stop archived one: run `agentctl revive worker --archived`"
        ),
        "{error}"
    );
    assert!(archive.is_dir(), "the hint restored the archive");
    assert!(
        !fixture.root.join("registry/agents/worker").exists(),
        "the hint left a live record behind"
    );
    let error = fixture
        .manager()
        .revive("nobody", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown agent"), "{error}");
    assert!(!error.contains("--archived"), "{error}");
}

#[test]
fn a_real_archived_revive_judges_the_generation_before_the_rename() {
    // #3437 review. The dry run had the token binding and the real
    // pane path didn't: it renamed the archive back and saved it
    // running with no lock at all, so a wrong or malformed token
    // answered replaced or invalid with the lane restored anyway.
    // The pure arguments go first now, the archive is re-read under
    // the lifecycle lock, a pending journal is the authoritative
    // generation, and a journal list that won't list refuses before
    // the rename rather than leaving the set no remedy.
    let (fixture, record, archive, carry) = archived_worker_with_carry();
    let manager = fixture.manager();
    let still_archived = |fixture: &Fixture, archive: &Path| {
        assert!(archive.is_dir(), "the archive was renamed back");
        assert!(
            !fixture.root.join("registry/agents/worker").exists(),
            "a live record stands where the archive was"
        );
    };
    let error = manager
        .revive_archived("worker", false, Some("other-generation"), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "agent was replaced before revive");
    still_archived(&fixture, &archive);
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    for (expected, timeout, wanted) in [
        (Some("Not A Token!"), TIMEOUT, "expected-token is invalid"),
        (Some(""), TIMEOUT, "expected-token is invalid"),
        (
            None,
            Duration::ZERO,
            "startup timeout must be between 0 and 300 seconds",
        ),
    ] {
        let error = manager
            .revive_archived("worker", false, expected, timeout)
            .unwrap_err()
            .to_string();
        assert_eq!(error, wanted);
        still_archived(&fixture, &archive);
        assert_eq!(carry_ids(&carry), json!(["old-1"]));
    }
    // The generation the archive actually names still revives, and
    // the finished result is what spends the carry it named.
    let result = manager
        .revive_archived("worker", false, Some(&record.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(
        result["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{result}"
    );
    assert!(
        !carry.exists(),
        "the finished revive left the carry: {result}"
    );
    let published = manager.load("worker").unwrap();
    assert_ne!(published.token, record.token);
    assert!(
        !fixture
            .root
            .join(format!(
                "registry/.restarts/custody/{}.unrestored.json",
                published.token
            ))
            .exists(),
        "the published carry stands unspent: {result}"
    );

    // A journal list that won't list refuses before the rename too,
    // since the entries that settle custody error on that same list
    // before they settle anything. Nobody ruled a journal out, so
    // the stored half answers only when the expectation fits it: a
    // stranger gets the list's damage and no generation's prompts.
    let (fixture, record, archive, carry) = archived_worker_with_carry();
    let revives = fixture.root.join("registry/.revives");
    agent::create_private_directory(&revives, "revive journal directory", false, false).unwrap();
    fs::write(revives.join("stray"), "not a journal\n").unwrap();
    let manager = fixture.manager();
    let error = manager
        .revive_archived("worker", false, Some("other-generation"), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unexpected entry in revive journal directory")
            && error.contains("the revive journal list couldn't be read"),
        "{error}"
    );
    assert!(
        !error.contains("old-1"),
        "a stranger was quoted the stored half: {error}"
    );
    still_archived(&fixture, &archive);
    let error = manager
        .revive_archived("worker", false, Some(&record.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unexpected entry in revive journal directory")
            && error.contains("except old-1")
            && error.contains("may stand unnamed")
            && error.contains("the revive journal list couldn't be read"),
        "the unlistable refusal dropped the stored half: {error}"
    );
    still_archived(&fixture, &archive);
    assert_eq!(carry_ids(&carry), json!(["old-1"]));

    // An archive another operation rewrote while this one waited
    // for the lock is judged as it stands. Without the re-read the
    // token the first reading saw would pass, the rename would land,
    // and only the live revive would answer replaced — so the
    // archive still standing is what shows the re-read ran.
    let (fixture, record, archive, carry) = archived_worker_with_carry();
    let path = archive.join("agent.json");
    let replaced = record.token.clone();
    super::super::revive::act_once("archived-before-lock", move || {
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace(&replaced, "replacement-generation")).unwrap();
    });
    let error = fixture
        .manager()
        .revive_archived("worker", false, Some(&record.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "agent was replaced before revive");
    still_archived(&fixture, &archive);
    assert_eq!(carry_ids(&carry), json!(["old-1"]));

    // A pending journal is the authoritative generation, as in the
    // live plan: the newest archive isn't guaranteed to be that
    // journal's old generation, and this one names a third token
    // the journal knows neither of. Expecting the stored record is
    // therefore a replacement, answered before anything renames and
    // without quoting any of the three copies.
    let (fixture, token, revive_journal, carry, candidate) =
        super::launch_spec::dead_candidate_custody();
    let mut record = fixture.manager().read_record("mu-worker").unwrap();
    record.token = "third-generation".to_owned();
    // Raw, past the pin: a third generation beside a pending revive
    // is a crash state no guarded writer could reach, and the
    // guarded save refusing it is main's fence working.
    rewrite_record_raw(&fixture, &record);
    let third = super::unrestored_carry(
        &fixture.root.join("registry"),
        "mu-worker",
        "third-generation",
        &["old-7"],
    );
    let archive = fixture
        .root
        .join("registry/archive/mu-worker-third-generation");
    agent::create_private_directory(
        archive.parent().unwrap(),
        "test agent archive",
        false,
        false,
    )
    .unwrap();
    fs::rename(fixture.root.join("registry/agents/mu-worker"), &archive).unwrap();
    let error = fixture
        .manager()
        .revive_archived("mu-worker", false, Some("third-generation"), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "agent was replaced before revive");
    assert!(archive.is_dir(), "the archive was renamed back");
    assert!(
        !fixture.root.join("registry/agents/mu-worker").exists(),
        "a live record stands where the archive was"
    );
    assert!(revive_journal.is_file());
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(carry_ids(&candidate), json!(["old-9"]));
    assert_eq!(carry_ids(&third), json!(["old-7"]));

    // Expecting the journal's own generation, or nothing at all,
    // used to pass that binding and rename the third lane back
    // (#3437 review): the finish refused it only after it stood
    // live and running, with adoptable custody moved along the way.
    // The archive's generation is judged where it sits now, and
    // the refusal names the set it couldn't finish.
    let journal_bytes = fs::read(&revive_journal).unwrap();
    let archive_bytes = fs::read(archive.join("agent.json")).unwrap();
    for expected in [Some(token.as_str()), None] {
        let error = fixture
            .manager()
            .revive_archived("mu-worker", false, expected, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("isn't the generation the pending revive names"),
            "{expected:?}: {error}"
        );
        assert!(error.contains("old-1"), "{expected:?}: {error}");
        assert!(
            archive.is_dir(),
            "{expected:?}: the archive was renamed back"
        );
        assert!(
            !fixture.root.join("registry/agents/mu-worker").exists(),
            "{expected:?}: a live record stands where the archive was"
        );
        assert_eq!(fs::read(archive.join("agent.json")).unwrap(), archive_bytes);
        assert_eq!(fs::read(&revive_journal).unwrap(), journal_bytes);
        assert_eq!(carry_ids(&carry), json!(["old-1"]));
        assert_eq!(carry_ids(&candidate), json!(["old-9"]));
        assert_eq!(carry_ids(&third), json!(["old-7"]));
    }
    // The plan blocks on the same shape rather than planning a
    // revive through an archive that can't finish it.
    let plan = fixture
        .manager()
        .revive_archived("mu-worker", true, Some(&token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .to_string()
            .contains("isn't the generation the pending revive names"),
        "{plan}"
    );
    assert!(archive.is_dir());
}

#[test]
fn an_archived_revive_chooses_its_archive_under_the_lock() {
    // #3437 review. Each branch re-read the directory entry had
    // chosen, so an archive another operation superseded while this
    // one waited for the lock was still the one judged, and a
    // directory that had moved answered as a read failure rather
    // than as the archive that now stands.
    let (fixture, record, archive, _carry) = archived_worker_with_carry();
    let moved = fixture
        .root
        .join("registry/archive/worker-replacement-generation");
    let standing = moved.clone();
    let replaced = record.token.clone();
    super::super::revive::act_once("archived-before-lock", move || {
        fs::rename(&archive, &moved).unwrap();
        let path = moved.join("agent.json");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace(&replaced, "replacement-generation")).unwrap();
    });
    let result = fixture
        .manager()
        .revive_archived("worker", false, Some("replacement-generation"), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    // The revive archives the generation it chose at that same
    // path, which is how the choice shows.
    let archived: Value =
        serde_json::from_slice(&fs::read(standing.join("agent.json")).unwrap()).unwrap();
    assert_eq!(archived["token"], "replacement-generation", "{archived}");
    assert_ne!(
        fixture.manager().load("worker").unwrap().token,
        "replacement-generation"
    );
}

#[test]
fn revive_then_kept_stop_writes_a_fresh_stop_record() {
    // #3000: revive_archived renames the archive back without clearing
    // stop.json, so the next kept stop must not merge the old
    // stopped_at/source/detail/pane beside its new slot_kept.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let stopped = fixture.manager().stop("worker").unwrap();
    let archive = PathBuf::from(stopped["archive"].as_str().unwrap());
    fs::write(
        archive.join("stop.json"),
        br#"{"source":"pane-missing","detail":"old","stopped_at":1,"pane_id":"old-pane"}"#,
    )
    .unwrap();
    kill_owned(&fixture, &record);
    let revived = fixture
        .manager()
        .revive_archived("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(revived["revived"], json!(true), "{revived}");
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    record.slot = Some("slot-a".to_owned());
    record.slot_project = Some(fixture.root.to_string_lossy().into_owned());
    manager.save(&record).unwrap();
    let stopped = manager.stop_with_options("worker", keep_options()).unwrap();
    let archive = PathBuf::from(stopped["archive"].as_str().unwrap());
    let record = agent::read_private_json(&archive.join("stop.json")).unwrap();
    assert_eq!(record["slot_kept"], stopped["slot_kept"]);
    assert!(
        record["stopped_at"].as_f64().is_some_and(|at| at > 1.0),
        "{record}"
    );
    assert!(
        record.get("source").is_none()
            && record.get("detail").is_none()
            && record.get("pane_id").is_none(),
        "{record}"
    );
}

#[test]
fn revive_preserves_producer_decimals_in_stopped_and_resumed_generations() {
    let timestamp = 1_791_594_983.664_875_7;
    let numbers = json!({
        "timestamp": timestamp,
        "nested": [0.123_456_789_012_345_68, {"signed": -timestamp}],
    });
    for point in ["ready", "published"] {
        let (fixture, mut old) = recoverable("codex", true);
        old.created_at = timestamp;
        old.extra
            .insert("preserved_numbers".to_owned(), numbers.clone());
        fixture.manager().save(&old).unwrap();
        let original: Value = serde_json::from_slice(
            &fs::read(fixture.root.join("registry/agents/worker/agent.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(original["created_at"].as_f64(), Some(timestamp));
        assert_eq!(original["preserved_numbers"], numbers);

        super::super::revive::fail_once(point);
        fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_err();
        let operation = fixture.root.join("registry/.revives").join(&old.token);
        let stopped = agent::read_private_json(&operation.join("stopped.json")).unwrap();
        let mut expected_stopped = original;
        expected_stopped["lifecycle"] = json!("stopped");
        assert_eq!(stopped, expected_stopped);
        let candidate_path = if point == "published" {
            fixture.root.join("registry/agents/worker/agent.json")
        } else {
            operation.join("new/agent.json")
        };
        let candidate = agent::read_private_json(&candidate_path).unwrap();
        assert_eq!(candidate["preserved_numbers"], numbers);
        assert_eq!(
            fixture
                .manager()
                .revive("worker", true, Some(&old.token), TIMEOUT)
                .unwrap()["action"],
            "recover"
        );
        let result = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap();
        let archive = PathBuf::from(result["archive"].as_str().unwrap());
        assert_eq!(
            agent::read_private_json(&archive.join("agent.json")).unwrap(),
            expected_stopped
        );
        assert_eq!(
            fixture.manager().load("worker").unwrap().extra["preserved_numbers"],
            numbers
        );
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    }
}

#[test]
fn revive_dry_run_is_an_immutable_safe_plan() {
    let (fixture, old) = recoverable("claude", false);
    let registry = fixture.root.join("registry");
    let before = files(&registry);
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive");
    assert_eq!(plan["native_session"], json!(old.native_session));
    assert!(plan.get("arguments").is_none() && plan.get("environment").is_none());
    assert_eq!(files(&registry), before);
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
}

#[test]
fn revive_live_unknown_and_unanchored_processes_never_allocate_a_tab() {
    for (state, action) in [
        ("live", "skip"),
        ("unknown", "blocked"),
        ("unanchored", "blocked"),
    ] {
        let (fixture, mut old) = recoverable("claude", false);
        match state {
            "live" => {
                fixture.client.dead_panes.lock().unwrap().clear();
                fixture.client.started.store(true, Ordering::Relaxed);
            }
            "unknown" => fixture
                .client
                .liveness_unknown
                .store(true, Ordering::Relaxed),
            _ => {
                old.harness_identity = None;
                old.anchor_rule = None;
                fixture.manager().save(&old).unwrap();
            }
        }
        let before = files(&fixture.root.join("registry"));
        assert_eq!(
            fixture
                .manager()
                .revive("worker", true, None, TIMEOUT)
                .unwrap()["action"],
            action
        );
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        // Actual attempts may create lifecycle locks; all record bytes are retained.
        assert_eq!(
            fs::read(fixture.root.join("registry/agents/worker/agent.json")).unwrap(),
            before[Path::new("agents/worker/agent.json")]
                .3
                .clone()
                .unwrap()
        );
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
        assert!(fixture.client.closed.lock().unwrap().is_empty());
    }
}

#[test]
fn revive_all_skips_live_or_nonrunning_records_while_named_actual_refuses_them() {
    for state in ["live", "stopped"] {
        let (fixture, mut old) = recoverable("claude", false);
        if state == "live" {
            fixture.client.dead_panes.lock().unwrap().clear();
            fixture.client.started.store(true, Ordering::Relaxed);
        } else {
            old.lifecycle = "stopped".to_owned();
            fixture.manager().save(&old).unwrap();
        }
        assert!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err(),
            "{state}"
        );
        let result = fixture.manager().revive_all(false, TIMEOUT).unwrap();
        assert_eq!(result["revived"], 0);
        assert_eq!(result["blocked"], 0);
        assert_eq!(result["agents"][0]["action"], "skip", "{state}");
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
        assert!(fixture.client.closed.lock().unwrap().is_empty());
    }
}

#[test]
fn revive_refuses_unsupported_aliases_and_unsafe_environment_replay() {
    for kind in [
        "adopted",
        "headless",
        "environment",
        "missing-conversation",
        "move",
        "sibling",
    ] {
        let (fixture, mut old) = recoverable("codex", true);
        match kind {
            "adopted" => {
                // An adopted record without a launch spec has nothing to replay.
                old.adapter = "herdr-foreign".to_owned();
                old.foreign_shell_identity = Some(Fake::foreign_shell_identity());
                old.launch_spec = None;
            }
            "headless" => {
                old.mode = "headless".to_owned();
                old.backend = "worker".to_owned();
            }
            "environment" => {
                old.environment_names = vec!["PRIVATE_MODE".to_owned()];
            }
            "missing-conversation" => {
                old.native_session = None;
                old.session_agent = None;
                old.session_value = None;
                old.resume = None;
                // Start capture fills a null spec too (#2731), so a
                // missing conversation names one in no form.
                if let Some(spec) = old.launch_spec.as_mut() {
                    spec["native_session"] = json!(null);
                }
            }
            "move" => {
                fixture
                    .manager()
                    .write_move_intent(&old, "project-workspace")
                    .unwrap();
            }
            "sibling" => fixture
                .client
                .panes
                .lock()
                .unwrap()
                .push(Fake::pane("human")),
            _ => unreachable!(),
        }
        fixture.manager().save(&old).unwrap();
        assert_eq!(
            fixture
                .manager()
                .revive("worker", true, None, TIMEOUT)
                .unwrap()["action"],
            "blocked",
            "{kind}"
        );
        assert!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err(),
            "{kind}"
        );
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            1,
            "{kind}"
        );
        assert!(fixture.client.closed.lock().unwrap().is_empty());
    }
}

#[test]
fn revive_requires_positive_missing_target_and_absent_unambiguous_census() {
    let (fixture, old) = recoverable("claude", false);
    let pane = old.pane_id.as_ref().unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| &item.pane_id != pane);
    assert_eq!(
        fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap()["action"],
        "blocked"
    );
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .insert(pane.clone());
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
}

#[test]
#[should_panic(expected = "pretend_real_processes()")]
fn holder_scan_without_a_process_table_panics_loudly() {
    // #2162: dropping the fixture restores the no-table state; a scan
    // reached then must name the opt-in, never pass against an empty
    // world the test did not ask for.
    let (fixture, mut old) = recoverable("claude", false);
    old.session_value = Some("sess-loud".to_owned());
    drop(fixture);
    let _ = ManagedAgents::<Fake>::live_session_holder_refusal(&old);
}

#[test]
fn revive_previous_boot_missing_pane_with_stale_agent_revives() {
    // #1944: previous boot + pane_not_found + stale Herdr agent object revives.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    fixture.manager().save(&old).unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
}

#[test]
fn revive_previous_boot_restored_entry_revives() {
    // #2662: previous boot + an entry Herdr restored with no process behind it (the pane
    // stays in the census and pane get still answers) revives like a missing pane does.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    fixture.manager().save(&old).unwrap();
    fixture.client.gone_entries.lock().unwrap().insert(pane);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
}

#[test]
fn revive_restored_entry_with_a_sibling_in_the_tab_refuses() {
    // #2662: the census excuse covers exactly the proven-gone pane item; any
    // other pane in the recorded tab is a changed presentation, not a restore.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    fixture.manager().save(&old).unwrap();
    fixture.client.gone_entries.lock().unwrap().insert(pane);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(crate::client::Pane {
            pane_id: "sibling".to_owned(),
            tab_id: old.tab_id.clone().unwrap(),
            workspace_id: old.workspace_id.clone().unwrap(),
        });
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("still appears in the pane census"),
        "{error}"
    );
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn revive_same_boot_restored_entry_refuses_with_remedy() {
    // #2662: a gone entry alone is never proof in the current boot (#1944's rule).
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
            .to_owned();
    fixture.manager().save(&old).unwrap();
    fixture.client.gone_entries.lock().unwrap().insert(pane);
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("remedy"), "{error}");
    assert!(error.to_string().contains("current boot"), "{error}");
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn revive_same_boot_missing_pane_refuses_with_remedy() {
    // #1944: same boot + missing pane is not proof; the refusal names the remedy.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
            .to_owned();
    fixture.manager().save(&old).unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("remedy"), "{error}");
    assert!(error.to_string().contains("current boot"), "{error}");
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn revive_name_at_other_live_pane_refuses() {
    // F1: the Herdr name pointing at a different live pane is not stale.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    fixture.manager().save(&old).unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("human"));
    *fixture.client.named_pane.lock().unwrap() = "human".to_owned();
    fixture
        .client
        .herdr_names
        .lock()
        .unwrap()
        .insert("worker".to_owned(), "human".to_owned());
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("human"), "{error}");
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn revive_same_boot_live_process_refuses() {
    // Same boot, harness process alive: revive refuses and names the remedy.
    let (fixture, old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("alive"), "{error}");
    assert!(error.to_string().contains("remedy"), "{error}");
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn revive_live_session_holder_refuses() {
    // F2: a live process carrying the recorded session in its environment.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    let token = "panedead-revive-holder-1944";
    old.session_value = Some(token.to_owned());
    if let Some(native) = old.native_session.as_mut() {
        native.value = token.to_owned();
    }
    fixture.manager().save(&old).unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    // Script the holder process in the fake process table (#2037): the scan
    // reads these rows instead of the host's same-uid population.
    let _procs = super::pretend_processes(vec![(
        424_242,
        unsafe { libc::getuid() },
        "sleep 30".into(),
        format!("HOLDER_SESSION={token}\0").into_bytes(),
        Vec::new(),
    )]);
    let result = fixture.manager().revive("worker", false, None, TIMEOUT);
    let error = result.unwrap_err();
    assert!(error.to_string().contains("live process"), "{error}");
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn revive_candidate_holding_session_after_launch_is_not_refused() {
    // Re-review item 1: after launch the revive's own harness holds the
    // session; a holder process must not make the journalled revive refuse.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    fixture.manager().save(&old).unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    // A real process now holds the recorded session, as the new harness does.
    let token = old
        .native_session
        .as_ref()
        .map(|native| native.value.clone())
        .unwrap_or_else(|| "claude-session".to_owned());
    let mut holder = std::process::Command::new("python3")
        .args(["-c", "import time; time.sleep(30)", "--resume", &token])
        .spawn()
        .unwrap();
    let result = fixture.manager().revive("worker", false, None, TIMEOUT);
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(result.unwrap()["revived"], true);
}

#[test]
fn revive_session_reporting_pane_in_other_tab_refuses_without_journal() {
    // Final re-review: with no journal open, a live pane in another tab
    // reporting the recorded session is a live harness, not a candidate.
    let (fixture, mut old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    fixture.manager().save(&old).unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    let mut human = Fake::pane("human");
    human.tab_id = "othertab".to_owned();
    fixture.client.panes.lock().unwrap().push(human);
    *fixture.client.named_pane.lock().unwrap() = "human".to_owned();
    fixture
        .client
        .herdr_names
        .lock()
        .unwrap()
        .insert("worker".to_owned(), "human".to_owned());
    fixture
        .client
        .stale_reported_panes
        .lock()
        .unwrap()
        .insert("human".to_owned());
    let session = old
        .native_session
        .as_ref()
        .map(|native| native.value.clone())
        .unwrap_or_else(|| "claude-session".to_owned());
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("claude".to_owned()), Some(session)));
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("human"), "{error}");
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn revive_leaves_a_reused_recorded_tab_standing_and_launches_fresh() {
    // #2882: the recorded tab survives holding an unrelated pane
    // that proves neither reusable nor dead (unproven). The widened
    // missing-pane proof no longer refuses on the tab's census
    // appearance: revive launches in a fresh tab and never touches
    // the reused tab's pane.
    let (fixture, old) = recoverable("claude", false);
    let pane = old.pane_id.as_ref().unwrap();
    let tab = old.tab_id.as_ref().unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| &item.pane_id != pane);
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .insert(pane.clone());
    let mut unrelated = Fake::pane("human");
    unrelated.tab_id = tab.clone();
    fixture.client.panes.lock().unwrap().push(unrelated);
    assert_eq!(
        fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap()["action"],
        "revive"
    );
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_ne!(result["pane_id"], "human", "{result}");
    assert!(
        fixture
            .client
            .panes
            .lock()
            .unwrap()
            .iter()
            .any(|item| item.pane_id == "human" && &item.tab_id == tab),
        "{result}"
    );
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"human".to_owned()),
        "{result}"
    );
}

#[test]
fn revive_refuses_changed_pause_policy_before_candidate_ready() {
    let (fixture, mut old) = recoverable("claude", false);
    old.paused = true;
    fixture.manager().save(&old).unwrap();
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let path = stage_path(&fixture, &old).join("agent.json");
    let mut candidate = agent::read_private_json(&path).unwrap();
    candidate["paused"] = json!(false);
    agent::atomic_json(&path, &candidate).unwrap();
    let before = files(&fixture.root.join("registry"));
    assert_eq!(
        fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap()["action"],
        "blocked"
    );
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    assert_eq!(files(&fixture.root.join("registry")), before);
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
}

#[test]
fn revive_refuses_partial_or_different_provider_legacy_routing_identity() {
    for provider in [None, Some("claude")] {
        let (fixture, mut old) = recoverable("codex", true);
        old.native_session = None;
        // The legacy shape (#2731): no spec session either, as a
        // record written before start capture filled the spec.
        // Selection stays #1603 agentctl-orphaned-harness's, where a
        // spec session decides.
        old.clear_launch_spec_session();
        old.session_agent = provider.map(str::to_owned);
        fixture.manager().save(&old).unwrap();
        let before = files(&fixture.root.join("registry"));
        let plan = fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "blocked");
        assert!(plan["reason"].as_str().unwrap().contains("provider"));
        // A dry run takes no locks, so it leaves the tree exact.
        assert_eq!(files(&fixture.root.join("registry")), before);
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        // A real minting revive judges its evicted tokens under the
        // narrow lock set before its preflight can refuse, because
        // the pins it hands the mint have to come from that
        // transaction. The two empty coordination locks that set
        // adds to a registry this young are its whole trace, as the
        // identity and lifecycle locks already standing were the
        // start's; no record, journal or queue byte moved.
        let mut after = files(&fixture.root.join("registry"));
        for lock in [".chat_binding.lock", ".coordinator.lock"] {
            let (_, _, _, bytes) = after
                .remove(&PathBuf::from(lock))
                .unwrap_or_else(|| panic!("the transaction took {lock}"));
            assert_eq!(bytes, Some(Vec::new()), "{lock} holds no content");
        }
        assert_eq!(after, before);
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
    }
}

#[test]
fn revive_pending_dry_run_detects_replaced_old_directory_and_unstopped_archive() {
    for modification in ["directory", "archive"] {
        let (fixture, old) = recoverable("claude", false);
        let original = fs::read(fixture.root.join("registry/agents/worker/agent.json")).unwrap();
        super::super::revive::fail_once(if modification == "directory" {
            "ready"
        } else {
            "archived"
        });
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        if modification == "directory" {
            let active = fixture.root.join("registry/agents/worker");
            fs::rename(&active, fixture.root.join("retained-original")).unwrap();
            DirBuilder::new().mode(0o700).create(&active).unwrap();
            fs::write(active.join("agent.json"), &original).unwrap();
            fs::set_permissions(active.join("agent.json"), fs::Permissions::from_mode(0o600))
                .unwrap();
        } else {
            let path = fixture
                .root
                .join("registry/archive")
                .join(format!("worker-{}", old.token))
                .join("agent.json");
            fs::write(path, &original).unwrap();
        }
        let before = files(&fixture.root.join("registry"));
        assert_eq!(
            fixture
                .manager()
                .revive("worker", true, None, TIMEOUT)
                .unwrap()["action"],
            "blocked",
            "{modification}"
        );
        assert!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err(),
            "{modification}"
        );
        assert_eq!(
            files(&fixture.root.join("registry")),
            before,
            "{modification}"
        );
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            2,
            "{modification}"
        );
        assert!(
            fixture.client.closed.lock().unwrap().is_empty(),
            "{modification}"
        );
    }
}

#[test]
fn revive_journal_survives_device_change_but_still_pins_inode_and_sha() {
    // #305 revive-device-pin: a journal written before a reboot names the
    // pre-reboot anonymous device (btrfs renumbers per mount). Rewriting only
    // the journal devices simulates that remount: the revive must proceed,
    // while a changed inode or record SHA must still refuse.
    for drift in ["device", "inode", "sha"] {
        let (fixture, old) = recoverable("claude", false);
        super::super::revive::fail_once("ready");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        let path = journal_path(&fixture, &old);
        let mut journal = agent::read_private_json(&path).unwrap();
        match drift {
            "device" => {
                for key in ["old_directory_device", "new_directory_device"] {
                    journal[key] = json!(journal[key].as_u64().unwrap() + 100_000);
                }
            }
            "inode" => {
                journal["new_directory_inode"] =
                    json!(journal["new_directory_inode"].as_u64().unwrap() + 1);
            }
            _ => {
                journal["old_record_sha256"] = json!("0".repeat(64));
            }
        }
        agent::atomic_json(&path, &journal).unwrap();
        if drift == "device" {
            assert_eq!(
                fixture
                    .manager()
                    .revive("worker", false, None, TIMEOUT)
                    .unwrap()["revived"],
                true,
                "{drift}"
            );
            assert!(!path.exists(), "{drift}");
        } else {
            assert!(
                fixture
                    .manager()
                    .revive("worker", false, None, TIMEOUT)
                    .is_err(),
                "{drift}"
            );
            assert!(path.exists(), "{drift}");
        }
    }
}

#[test]
fn revive_pending_journal_refuses_symlink_or_hardlink_authority() {
    for link in ["symlink", "hardlink"] {
        let (fixture, old) = recoverable("claude", false);
        super::super::revive::fail_once("ready");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        let path = journal_path(&fixture, &old);
        let saved = path.with_extension("retained");
        fs::rename(&path, &saved).unwrap();
        if link == "symlink" {
            std::os::unix::fs::symlink(&saved, &path).unwrap();
        } else {
            fs::hard_link(&saved, &path).unwrap();
        }
        let before = files(&fixture.root.join("registry"));
        // Authority is what's refused, and it still is: the pinned
        // open won't follow the link at all, and a hard link reads
        // as an unsafe artifact because its link count isn't one.
        // A dry plan answers that as a blocked row rather than an
        // error now that the loser prelude meets the journal list
        // first, so the reason is asserted by name here — a plan
        // that merely blocked on the retained file beside the link
        // would say nothing about the journal's authority. The
        // journal sorts before that file, which is why the list
        // refuses on the journal itself.
        let needle = if link == "symlink" {
            "cannot open pinned agent file"
        } else {
            "unsafe revive recovery artifact"
        };
        let plan = fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "blocked", "{link}: {plan}");
        assert!(
            plan["reason"].as_str().unwrap_or_default().contains(needle),
            "{link}: {plan}"
        );
        assert!(
            plan["orphan_custody_damage"]
                .to_string()
                .contains("the revive journal list couldn't be read"),
            "{link}: {plan}"
        );
        let error = fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(error.contains(needle), "{link}: {error}");
        assert_eq!(files(&fixture.root.join("registry")), before, "{link}");
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            2,
            "{link}"
        );
        assert!(fixture.client.closed.lock().unwrap().is_empty(), "{link}");
    }
}

#[test]
fn revive_muse_preserves_globals_before_the_resume_subcommand() {
    let (fixture, old) = recoverable("muse", true);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(
        new.arguments,
        [
            "--approval-mode=never",
            "resume",
            &old.native_session.unwrap().value
        ]
    );
    assert!(new.custom_process_identity.is_some());
    assert_eq!(
        harness_arguments(
            "muse",
            Some("model"),
            Some("native"),
            &[
                "--reasoning-effort".to_owned(),
                "high".to_owned(),
                "--permission-mode".to_owned(),
                "owner-policy".to_owned()
            ]
        )
        .unwrap(),
        [
            "--model",
            "model",
            "--reasoning-effort",
            "high",
            "--permission-mode",
            "owner-policy",
            "resume",
            "native"
        ]
    );
}

#[test]
fn revive_reuses_a_proved_idle_shell_pane_and_records_the_reanchor() {
    // Pane reuse (#744): the dead harness left a plain shell in its own pane,
    // reporting no session, so revive relaunches there instead of a new tab.
    let (fixture, old) = recoverable("muse", true);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
    assert_eq!(result["pane_closed"], false);
    assert_eq!(result["tab_closed"], false);
    let resumed = fixture.manager().load("worker").unwrap();
    assert_eq!(resumed.pane_id, old.pane_id);
    assert_eq!(resumed.tab_id, old.tab_id);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
    let reanchors = resumed.extra["reanchors"].as_array().unwrap();
    let entry = reanchors.last().unwrap();
    assert_eq!(entry["reason"], "reuse");
    assert_eq!(entry["previous"]["pane_id"], old.pane_id.clone().unwrap());
    assert_eq!(entry["current"]["pane_id"], old.pane_id.unwrap());
    assert_eq!(entry["slot_generation"], serde_json::Value::Null);
}

/// `worker`'s recorded pane is gone and Herdr auto-restored `pane`
/// in `tab` under the worker's name (#2882).
fn orphan_candidate(fixture: &Fixture, old: &AgentRecord, pane: &str, tab: &str) {
    let recorded = old.pane_id.clone().unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != recorded);
    fixture.client.herdr_closed.lock().unwrap().insert(recorded);
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: pane.to_owned(),
        tab_id: tab.to_owned(),
        workspace_id: "workspace".to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert(tab.to_owned(), "worker".to_owned());
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(pane.to_owned());
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
}

#[test]
fn revive_previous_boot_reuses_replacement_in_recorded_tab() {
    // #2882: previous boot, recorded pane gone, and the recorded tab
    // survives holding Herdr's replacement shell. The widened
    // missing-pane proof reuses that candidate instead of refusing
    // on the tab's census appearance.
    let (fixture, mut old) = recoverable("claude", false);
    old.harness_identity.as_mut().unwrap().boot_id =
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
    fixture.manager().save(&old).unwrap();
    let tab = old.tab_id.clone().unwrap();
    orphan_candidate(&fixture, &old, "repl", &tab);
    let _procs = super::pretend_processes(Vec::new());
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert!(
        fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"repl".to_owned()),
        "the reused candidate pane closes in revive cleanup: {result}"
    );
}

#[test]
fn revive_orphan_candidate_failing_proof_falls_back_to_a_fresh_tab() {
    // #2882: a candidate whose composer holds text fails the reuse
    // proof, so revive launches in a fresh tab and leaves the
    // candidate standing; the same candidate with an empty composer
    // proves reusable and closes in revive cleanup.
    for composer_text in [false, true] {
        let (fixture, old) = recoverable("claude", false);
        orphan_candidate(&fixture, &old, "orphan", "orphan-tab");
        if composer_text {
            super::COMPOSER_TEXT_PANES.with(|panes| {
                panes.borrow_mut().insert("orphan".to_owned());
            });
        }
        let _procs = super::pretend_processes(Vec::new());
        let result = fixture.manager().revive("worker", false, None, TIMEOUT);
        super::COMPOSER_TEXT_PANES.with(|panes| panes.borrow_mut().clear());
        let result = result.unwrap();
        assert_eq!(
            result["revived"], true,
            "composer_text={composer_text}: {result}"
        );
        let closed = fixture.client.closed.lock().unwrap().clone();
        assert_eq!(
            closed.contains(&"orphan".to_owned()),
            !composer_text,
            "composer_text={composer_text}: {closed:?} {result}"
        );
        assert_ne!(result["pane_id"], "orphan", "{result}");
    }
}

#[test]
fn revive_orphan_search_never_reuses_a_foreign_workspace_candidate() {
    // #2882: the recorded pane is lost and the only idle candidate
    // sits in another workspace. The orphan search restricts itself
    // to the record's workspace before any probe, so the foreign
    // pane is neither reused nor touched, and revive launches
    // fresh in its own workspace.
    let (fixture, old) = recoverable("claude", false);
    orphan_candidate(&fixture, &old, "foreign", "foreign-tab");
    for pane in fixture.client.panes.lock().unwrap().iter_mut() {
        if pane.pane_id == "foreign" {
            pane.workspace_id = "other-workspace".to_owned();
        }
    }
    let _procs = super::pretend_processes(Vec::new());
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_ne!(result["pane_id"], "foreign", "{result}");
    assert_eq!(result["workspace_id"], "workspace", "{result}");
    let resumed = fixture.manager().load("worker").unwrap();
    assert_eq!(resumed.workspace_id.as_deref(), Some("workspace"));
    assert!(
        fixture
            .client
            .panes
            .lock()
            .unwrap()
            .iter()
            .any(|pane| pane.pane_id == "foreign" && pane.workspace_id == "other-workspace"),
        "the foreign pane still stands: {result}"
    );
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"foreign".to_owned()),
        "{result}"
    );
    assert!(
        !fixture
            .client
            .idle_shell_proof_panes
            .lock()
            .unwrap()
            .contains(&"foreign".to_owned()),
        "the foreign pane paid an idle-shell proof"
    );
    assert!(
        !fixture
            .client
            .literal_pastes
            .lock()
            .unwrap()
            .iter()
            .any(|(pane, _)| pane == "foreign"),
        "nothing was typed into the foreign pane"
    );
}

#[test]
fn revive_orphan_candidate_claimed_by_terminal_is_not_reused() {
    // #2882: no record names the candidate pane or tab, but another
    // record names its terminal. The chosen candidate must pass
    // the terminal claim too, so revive launches fresh and leaves
    // the candidate standing.
    let (fixture, old) = recoverable("claude", false);
    fixture
        .manager()
        .start(
            "other",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut other = fixture.manager().load("other").unwrap();
    other.terminal_id = Some("term-orphan".to_owned());
    fixture.manager().save(&other).unwrap();
    orphan_candidate(&fixture, &old, "orphan", "orphan-tab");
    let _procs = super::pretend_processes(Vec::new());
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_ne!(result["pane_id"], "orphan", "{result}");
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"orphan".to_owned()),
        "{result}"
    );
    assert!(
        fixture
            .client
            .panes
            .lock()
            .unwrap()
            .iter()
            .any(|pane| pane.pane_id == "orphan"),
        "{result}"
    );
}

#[test]
fn revive_dry_run_with_a_gone_pane_never_proves_unrelated_shells() {
    // #1737 agentctl-revive-dryrun-identity-poll-hang: with the recorded pane
    // gone, the missing-pane proof scans the census for an orphan idle shell.
    // The shell proof re-observes a process's /proc identity, so it must run
    // only after the cheap cwd/label/ownership filters — on the old order
    // every unrelated pane in the census paid a full identity poll and the
    // dry run looked hung. Stub census: one unrelated pane whose tab is not
    // labelled for this record; the plan must answer without proving it.
    let (fixture, old) = recoverable("claude", false);
    let pane = old.pane_id.clone().unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|row| row.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "other".to_owned(),
        tab_id: "other-tab".to_owned(),
        workspace_id: "workspace".to_owned(),
    });
    let _procs = super::pretend_processes(Vec::new());
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert!(
        !fixture
            .client
            .idle_shell_proof_panes
            .lock()
            .unwrap()
            .contains(&"other".to_owned()),
        "unrelated pane paid an idle-shell identity proof"
    );
}

#[test]
fn revive_with_profile_environment_never_reuses_the_pane_and_delivers_the_values() {
    // #1139: the reused shell inherits its own environment, so an
    // env-carrying launch relaunched there silently loses the profile
    // values. It must take a fresh tab that receives --env instead.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test profile config", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({"schema":"agentctl-profiles/v1","profiles":{
            "muse-env": {"harness":"muse","mode":"interactive","argv":["--approval-mode=never"], "env":{"RECOVERY_MODE":"on"}}
        }}),
    )
    .unwrap();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                profile: Some("muse-env".to_owned()),
                environment: vec!["RECOVERY_MODE=on".to_owned()],
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let old = fixture.manager().load("worker").unwrap();
    assert_eq!(old.environment_names, ["RECOVERY_MODE"]);
    kill_owned(&fixture, &old);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let resumed = fixture.manager().load("worker").unwrap();
    assert_ne!(
        resumed.pane_id, old.pane_id,
        "an env-carrying revive must not reuse the old pane"
    );
    let environments = fixture.client.environments.lock().unwrap();
    assert_eq!(environments.len(), 2);
    assert_eq!(environments[1], ["RECOVERY_MODE=on"]);
}

#[test]
fn revive_reuse_recovers_after_an_interruption_without_a_new_tab() {
    let (fixture, old) = recoverable("muse", true);
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
    assert_eq!(result["pane_closed"], false);
    let resumed = fixture.manager().load("worker").unwrap();
    assert_eq!(resumed.pane_id, old.pane_id);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
}

#[test]
fn revive_resumes_muse_with_a_proved_stale_native_report_and_reconciles_each_boundary() {
    for interruption in [None, Some("launched"), Some("ready"), Some("archived")] {
        let (fixture, old) = recoverable("muse", true);
        fixture
            .client
            .stale_reported_panes
            .lock()
            .unwrap()
            .insert(old.pane_id.clone().unwrap());
        let info = fixture
            .client
            .pane_info(old.pane_id.as_ref().unwrap())
            .unwrap();
        assert_eq!(info.agent.as_deref(), Some("muse"));
        assert_eq!(info.session_agent, old.session_agent);
        assert_eq!(info.session_value, old.session_value);
        assert!(old.pane_reported_by_agentctl);
        if let Some(point) = interruption {
            super::super::revive::fail_once(point);
            assert!(fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err());
            let stage: AgentRecord = serde_json::from_value(
                agent::read_private_json(&stage_path(&fixture, &old).join("agent.json")).unwrap(),
            )
            .unwrap();
            let ordinary =
                agent::resolve_target(&fixture.client, &fixture.manager().target(&stage).unwrap())
                    .unwrap_err()
                    .to_string();
            assert!(ordinary.contains("found 2"), "ordinary census: {ordinary}");
            let before = files(&fixture.root.join("registry"));
            assert_eq!(
                fixture
                    .manager()
                    .revive("worker", true, None, TIMEOUT)
                    .unwrap()["action"],
                "recover",
                "{point}"
            );
            assert_eq!(files(&fixture.root.join("registry")), before);
        }
        assert_eq!(
            fixture
                .manager()
                .revive("worker", false, Some(&old.token), TIMEOUT)
                .unwrap()["revived"],
            true,
            "{interruption:?}"
        );
        let resumed = fixture.manager().load("worker").unwrap();
        assert_eq!(resumed.session_value, old.session_value);
        assert!(resumed.custom_process_identity.is_some());
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
        assert_eq!(
            *fixture.client.closed.lock().unwrap(),
            [old.pane_id.clone().unwrap()]
        );
    }
}

#[test]
fn revive_stale_session_exclusion_preserves_refusal_for_a_third_live_duplicate() {
    for workspace in ["workspace", "unrelated-workspace"] {
        let (fixture, old) = recoverable("muse", true);
        fixture
            .client
            .stale_reported_panes
            .lock()
            .unwrap()
            .insert(old.pane_id.clone().unwrap());
        super::super::revive::fail_once("launched");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        let mut third = Fake::pane("third-live");
        third.tab_id = "third-tab".to_owned();
        third.workspace_id = workspace.to_owned();
        fixture.client.panes.lock().unwrap().push(third);
        fixture
            .client
            .duplicate_session
            .store(true, Ordering::Relaxed);
        let before = files(&fixture.root.join("registry"));
        let plan = fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "blocked");
        assert!(
            plan["reason"].as_str().unwrap().contains("found 2"),
            "{plan}"
        );
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        assert_eq!(files(&fixture.root.join("registry")), before);
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
        assert!(fixture.client.closed.lock().unwrap().is_empty());
        fixture
            .client
            .panes
            .lock()
            .unwrap()
            .retain(|pane| pane.pane_id != "third-live");
        fixture
            .client
            .duplicate_session
            .store(false, Ordering::Relaxed);
        assert_eq!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .unwrap()["revived"],
            true
        );
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    }
}

#[test]
fn revive_stale_session_exclusion_requires_the_saved_death_and_shell_proofs() {
    for changed in ["alive", "unknown", "shell"] {
        let (fixture, old) = recoverable("muse", true);
        fixture
            .client
            .stale_reported_panes
            .lock()
            .unwrap()
            .insert(old.pane_id.clone().unwrap());
        super::super::revive::fail_once("launched");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        match changed {
            "alive" => {
                fixture
                    .client
                    .dead_panes
                    .lock()
                    .unwrap()
                    .remove(old.pane_id.as_ref().unwrap());
            }
            "unknown" => fixture
                .client
                .liveness_unknown
                .store(true, Ordering::Relaxed),
            _ => {
                fixture
                    .client
                    .foreign_shell_identity
                    .lock()
                    .unwrap()
                    .starttime_ticks += 1
            }
        }
        let before = files(&fixture.root.join("registry"));
        assert_eq!(
            fixture
                .manager()
                .revive("worker", true, None, TIMEOUT)
                .unwrap()["action"],
            "blocked",
            "{changed}"
        );
        assert!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err(),
            "{changed}"
        );
        assert_eq!(files(&fixture.root.join("registry")), before, "{changed}");
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            2,
            "{changed}"
        );
        assert!(
            fixture.client.closed.lock().unwrap().is_empty(),
            "{changed}"
        );
    }
}

#[test]
fn revive_rejects_a_different_reported_conversation_before_retirement() {
    let (fixture, old) = recoverable("claude", true);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("claude".to_owned()), Some("different".to_owned())));
    let old_bytes = fs::read(fixture.root.join("registry/agents/worker/agent.json")).unwrap();
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    assert_eq!(
        fs::read(fixture.root.join("registry/agents/worker/agent.json")).unwrap(),
        old_bytes
    );
    assert!(journal_path(&fixture, &old).exists());
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    // #1138: the rerun abandons the unanchored candidate — closing the
    // pane this revive opened, whose harness reports a different
    // conversation — and launches once more (bounded at one relaunch). The
    // pane still reports a different conversation, so the rerun still
    // refuses before anything is retired.
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 3);
    assert_eq!(
        fs::read(fixture.root.join("registry/agents/worker/agent.json")).unwrap(),
        old_bytes
    );
    assert!(journal_path(&fixture, &old).exists());
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert!(
        kept["evidence"]
            .as_str()
            .unwrap_or_default()
            .contains("different native conversation"),
        "{kept}"
    );
}

#[test]
fn a_starting_candidate_whose_harness_never_came_up_is_abandoned_and_relaunched() {
    // #1138: a revive killed mid-launch (a boot is exactly that) leaves the
    // candidate `starting`, never stamped `launch_failed`. The #920 own-pane
    // close-and-relaunch must still apply without --abandon-candidate.
    let (fixture, old) = recoverable("codex", true);
    fixture
        .client
        .fail_start_once
        .store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let path = stage_path(&fixture, &old).join("agent.json");
    let mut candidate = agent::read_private_json(&path).unwrap();
    assert_eq!(candidate["lifecycle"], "launch_failed");
    candidate["lifecycle"] = json!("starting");
    agent::atomic_json(&path, &candidate).unwrap();
    let (_, staged, _) =
        super::super::revive::read_record_at(&stage_path(&fixture, &old), "worker").unwrap();
    let pane = staged.pane_id.clone().expect("the candidate's pane");
    fixture
        .client
        .custom_at_idle_shell
        .store(false, Ordering::Relaxed);
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert!(
        result["abandoned_candidate"]["evidence"]
            .as_str()
            .unwrap_or_default()
            .contains("never came up"),
        "{result}"
    );
    assert!(fixture.client.closed.lock().unwrap().contains(&pane));
}

#[test]
fn an_unanchored_candidate_in_a_foreign_pane_is_abandoned_without_closing_it() {
    // #1138: the candidate pinned no runtime and its pane reports a
    // different conversation, but the pane is not one this revive opened
    // (the recorded tab is not the pane's), so the attempt is abandoned
    // and relaunched while the foreign pane keeps running.
    let (fixture, old) = recoverable("claude", true);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("claude".to_owned()), Some("different".to_owned())));
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let path = stage_path(&fixture, &old).join("agent.json");
    let mut candidate = agent::read_private_json(&path).unwrap();
    let pane = candidate["pane_id"].as_str().unwrap().to_owned();
    candidate["tab_id"] = json!("foreign-tab");
    agent::atomic_json(&path, &candidate).unwrap();
    // The pane keeps reporting the different conversation, so the bounded
    // relaunch after the abandon fails the same way; what matters is that
    // the first attempt was abandoned on that evidence, one new launch was
    // made, and the foreign pane was never closed.
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 3);
    assert!(
        !fixture.client.closed.lock().unwrap().contains(&pane),
        "the foreign pane must never be closed"
    );
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert_eq!(kept["explicit"], false);
    assert!(
        kept["evidence"]
            .as_str()
            .unwrap_or_default()
            .contains("different native conversation"),
        "{kept}"
    );
}

#[test]
fn revive_resumes_each_crash_boundary_without_allocating_again() {
    for point in [
        "launched",
        "ready",
        "stopped",
        "archived",
        "published",
        "closed",
    ] {
        let (fixture, old) = recoverable("claude", false);
        super::super::revive::fail_once(point);
        assert!(
            fixture
                .manager()
                .revive("worker", false, Some(&old.token), TIMEOUT)
                .is_err(),
            "{point}"
        );
        assert!(journal_path(&fixture, &old).exists(), "{point}");
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            2,
            "{point}"
        );
        let result = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_or_else(|error| panic!("{point}: {error}"));
        assert_eq!(result["revived"], true, "{point}");
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            2,
            "{point}"
        );
        assert!(!journal_path(&fixture, &old).exists(), "{point}");
    }
}

/// A revive interrupted after its candidate launched, and the candidate's staged record.
fn interrupted_after_launch(harness: &str) -> (Fixture, AgentRecord, AgentRecord) {
    let (fixture, old) = recoverable(harness, false);
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let path = stage_path(&fixture, &old);
    let (_, candidate, _) = super::super::revive::read_record_at(&path, "worker").unwrap();
    assert!(candidate.pane_id.is_some());
    (fixture, old, candidate)
}

/// The one abandoned attempt kept for `old`, and its `abandoned.json`.
fn abandoned_attempt(fixture: &Fixture, old: &AgentRecord) -> (PathBuf, Value) {
    let parent = fixture.root.join("registry/.revives/.abandoned");
    let entries: Vec<PathBuf> = fs::read_dir(&parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let kept = entries[0].clone();
    assert!(kept
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with(&old.token));
    assert!(kept.join("journal.json").is_file());
    assert!(kept.join("operation/new/agent.json").is_file());
    let evidence = agent::read_private_json(&kept.join("abandoned.json")).unwrap();
    (kept, evidence)
}

#[test]
fn a_dead_candidate_is_abandoned_with_its_evidence_and_the_agent_launches_again() {
    // #899 revive-abandon-dead-candidate: a candidate pane that was closed, and one left holding
    // only an idle shell, are both proof that no harness runs; the next revive marks the attempt
    // failed by itself and launches.
    for closed in [true, false] {
        let (fixture, old, candidate) = interrupted_after_launch("claude");
        let pane = candidate.pane_id.clone().unwrap();
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(pane.clone());
        if closed {
            fixture
                .client
                .panes
                .lock()
                .unwrap()
                .retain(|row| row.pane_id != pane);
        }
        let plan = fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "revive", "{plan}");
        let result = fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap();
        let wanted = if closed { "is gone" } else { "idle shell" };
        let evidence = result["abandoned_candidate"]["evidence"]
            .as_str()
            .unwrap_or_default();
        assert!(evidence.contains(wanted), "{result}");
        let (_, kept) = abandoned_attempt(&fixture, &old);
        assert_eq!(kept["evidence"], evidence);
        assert_eq!(kept["explicit"], false);
        assert_eq!(kept["new_token"], json!(candidate.token));
        assert!(!journal_path(&fixture, &old).exists());
        let new = fixture.manager().load("worker").unwrap();
        assert_ne!(new.token, old.token);
        assert_ne!(new.token, candidate.token);
        assert_eq!(new.lifecycle, "running");
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 3);
    }
}

/// A revive killed at `point`, past the ready digest, with a prompt
/// in the old queue and the staged candidate's record.
fn interrupted_ready(point: &str) -> (Fixture, AgentRecord, AgentRecord) {
    let (fixture, old) = recoverable("claude", false);
    let queue = fixture.root.join("registry/agents/worker/queue/inbox");
    agent::create_private_directory(&queue, "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join("m-1.json"),
        &json!({"id": "m-1", "text": "[from lane-a via agentctl · reply: agentctl send lane-a]\nplease run the gate"}),
    )
    .unwrap();
    super::super::revive::kill_once(match point {
        "ready" => "ready",
        "stopped" => "stopped",
        _ => "archived",
    });
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
    }));
    assert!(crashed.is_err(), "{point}: the kill didn't land");
    let journal: Value =
        serde_json::from_slice(&fs::read(journal_path(&fixture, &old)).unwrap()).unwrap();
    assert_eq!(journal["phase"], "ready", "{point}: {journal}");
    assert!(journal["ready_record_sha256"].is_string(), "{point}");
    let (_, candidate, _) =
        super::super::revive::read_record_at(&stage_path(&fixture, &old), "worker").unwrap();
    assert_eq!(candidate.lifecycle, "running", "{point}");
    (fixture, old, candidate)
}

#[test]
fn a_ready_candidate_that_dies_abandons_on_the_launching_terms() {
    // #3437 review. `launching` and `ready` differ by one journal
    // write, and the candidate had published nothing in either
    // case, yet only the first could be abandoned: a candidate
    // that died beside a ready journal could be neither verified
    // nor marked failed, and the verification error named the
    // exact flag the entry judge then refused. The old generation
    // stands in three places across those kills — under its name
    // running, under its name stopped, and only in the archive,
    // with no lane answering to the name at all — so the
    // abandonment puts it back running before the journal moves.
    for point in ["ready", "stopped", "archived"] {
        let (fixture, old, candidate) = interrupted_ready(point);
        let pane = candidate.pane_id.clone().unwrap();
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(pane.clone());
        fixture
            .client
            .panes
            .lock()
            .unwrap()
            .retain(|row| row.pane_id != pane);
        let plan = fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "revive", "{point}: {plan}");
        let result = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_or_else(|error| panic!("{point}: {error}"));
        assert_eq!(result["revived"], true, "{point}: {result}");
        assert!(
            result["abandoned_candidate"]["evidence"]
                .as_str()
                .unwrap_or_default()
                .contains("is gone"),
            "{point}: {result}"
        );
        let (_, kept) = abandoned_attempt(&fixture, &old);
        assert_eq!(kept["phase"], "ready", "{point}: {kept}");
        assert_eq!(kept["explicit"], false, "{point}");
        let new = fixture.manager().load("worker").unwrap();
        assert_ne!(new.token, old.token, "{point}");
        assert_ne!(new.token, candidate.token, "{point}");
        assert_eq!(new.lifecycle, "running", "{point}");
        assert_eq!(
            result["queued_carried"],
            json!([{"id": "m-1", "sender": "lane-a", "first_line": "please run the gate", "lane": "inbox"}]),
            "{point}: {result}"
        );
    }
}

#[test]
fn an_unprovable_ready_candidate_takes_the_flag_and_a_live_one_refuses_it() {
    // #3437 review, the other two answers. A ready candidate whose
    // pane now runs something agentctl can't identify isn't proved
    // dead, so a plain rerun refuses and names the flag — and that
    // flag has to be a route the fence accepts, which is the
    // circle this closes. A live one keeps its refusal.
    let (fixture, old, candidate) = interrupted_ready("archived");
    let pane = candidate.pane_id.clone().unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(pane.clone());
    fixture
        .client
        .foreground_argv
        .lock()
        .unwrap()
        .insert(pane, vec![vec!["sleep".to_owned(), "600".to_owned()]]);
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("--abandon-candidate` marks it failed"),
        "{error}"
    );
    assert!(journal_path(&fixture, &old).exists(), "{error}");
    let result = fixture
        .manager()
        .revive_with("worker", false, None, TIMEOUT, true)
        .unwrap_or_else(|error| panic!("the named flag didn't work: {error}"));
    assert_eq!(result["revived"], true, "{result}");
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert_eq!(kept["explicit"], true, "{kept}");

    let (fixture, old, _) = interrupted_ready("ready");
    let before = files(&fixture.root.join("registry"));
    let error = fixture
        .manager()
        .revive_with("worker", false, None, TIMEOUT, true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("is not abandoned"), "{error}");
    assert_eq!(files(&fixture.root.join("registry")), before);
    assert!(journal_path(&fixture, &old).exists());
    // And the plain rerun that refusal names publishes it.
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
}

#[test]
fn a_third_generation_beside_a_ready_journal_gets_no_circular_advice() {
    // #3437 review. Nothing here will choose between a journal's
    // candidate and a lane it didn't judge, so this stays an
    // operator's decision — but an honest one, naming the journal
    // and the hand move, rather than a flag the entry judge refuses
    // or a bare rerun that meets the same wall.
    let (fixture, old, candidate) = interrupted_ready("ready");
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let mut record = agent::read_private_json(&path).unwrap();
    record["token"] = json!("0123456789abcdef0123456789abcdef");
    agent::atomic_json(&path, &record).unwrap();
    assert_ne!(record["token"], json!(old.token));
    assert_ne!(record["token"], json!(candidate.token));
    for flag in [false, true] {
        let error = fixture
            .manager()
            .revive_with("worker", false, None, TIMEOUT, flag)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("names neither of") && error.contains("by hand"),
            "flag={flag}: {error}"
        );
        assert!(
            !error.contains("--abandon-candidate` marks it failed"),
            "flag={flag}: {error}"
        );
    }
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(plan["reason"].to_string().contains("by hand"), "{plan}");
    assert!(journal_path(&fixture, &old).exists(), "the journal went");
}

#[test]
fn a_kill_between_an_abandonments_two_renames_finishes_on_the_next_revive() {
    // #3437 review. The journal rename was the decision, an
    // explicit unproven abandonment included, and nothing read
    // the `abandoned.json` beside it: the next revive met the
    // orphaned setup and refused any candidate carrying a pane as
    // possibly launched. The next mint finishes that exact move
    // once the kept journal, the stopped record, the candidate
    // and the standing old generation all agree, and a candidate
    // whose harness runs now stops it instead.
    for live_again in [false, true] {
        let (fixture, old, candidate) = interrupted_after_launch("claude");
        let pane = candidate.pane_id.clone().unwrap();
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(pane.clone());
        super::super::revive::kill_once("abandon-journal-moved");
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fixture
                .manager()
                .revive("worker", false, Some(&old.token), TIMEOUT)
        }));
        assert!(crashed.is_err(), "live={live_again}: the kill didn't land");
        assert!(!journal_path(&fixture, &old).exists());
        assert!(
            stage_path(&fixture, &old).join("agent.json").is_file(),
            "the operation directory moved after all"
        );
        if live_again {
            fixture.client.dead_panes.lock().unwrap().remove(&pane);
            fixture.client.started.store(true, Ordering::Relaxed);
            let error = fixture
                .manager()
                .revive("worker", false, Some(&old.token), TIMEOUT)
                .unwrap_err()
                .to_string();
            assert!(error.contains("live now"), "{error}");
            assert!(
                stage_path(&fixture, &old).join("agent.json").is_file(),
                "{error}"
            );
            // Stopping that harness is the remedy it names, and the
            // rerun after it finishes the move first.
            fixture.client.dead_panes.lock().unwrap().insert(pane);
        }
        let result = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_or_else(|error| panic!("live={live_again}: {error}"));
        assert_eq!(result["revived"], true, "{result}");
        let (_, kept) = abandoned_attempt(&fixture, &old);
        assert_eq!(kept["new_token"], json!(candidate.token), "{kept}");
        assert_ne!(fixture.manager().load("worker").unwrap().token, old.token);
    }
}

#[test]
fn stop_retires_a_dead_revive_candidate_without_relaunching() {
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(candidate.pane_id.clone().unwrap());
    fixture
        .manager()
        .stop_with_options(
            "worker",
            crate::subagents::StopOptions {
                expected_token: Some(old.token.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!journal_path(&fixture, &old).exists());
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert_eq!(kept["new_token"], json!(candidate.token));
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

#[test]
fn a_stop_expecting_another_generation_abandons_nothing() {
    // #3437 review. Both stop doors moved a provably dead
    // candidate's journal away before either one checked the
    // expected token, because the ordinary load refuses a pending
    // revive and there was no record to check until the candidate
    // was out of the way. A wrong token therefore stranded the
    // candidate copy's carry where no standing reader looks for it.
    // The abandonment already proves the generation — a verdict
    // comes back only when the active record names the journal's old
    // token — so that one branch judges the caller's token first,
    // and every other error keeps the words it already had.
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(candidate.pane_id.clone().unwrap());
    let carry = super::unrestored_carry(
        &fixture.root.join("registry"),
        "worker",
        &old.token,
        &["old-1"],
    );
    let candidate_carry = super::unrestored_carry(
        &fixture.root.join("registry"),
        "worker",
        &candidate.token,
        &["old-9"],
    );
    let journal = journal_path(&fixture, &old);
    let journal_bytes = fs::read(&journal).unwrap();
    let staged = stage_path(&fixture, &old).join("agent.json");
    let standing = || {
        assert_eq!(
            fs::read(&journal).unwrap(),
            journal_bytes,
            "the journal moved or changed"
        );
        assert!(staged.is_file(), "the operation directory moved");
        assert_eq!(carry_ids(&carry), json!(["old-1"]));
        assert_eq!(carry_ids(&candidate_carry), json!(["old-9"]));
        assert!(
            !fixture.root.join("registry/.revives/.abandoned").exists(),
            "an attempt was abandoned"
        );
        let record = fixture.manager().read_record("worker").unwrap();
        assert_eq!(record.token, old.token);
        assert_eq!(record.lifecycle, "running");
    };
    let expecting = |token: &str| StopOptions {
        expected_token: Some(token.to_owned()),
        ..StopOptions::default()
    };
    for token in ["someone-elses-generation", ""] {
        let error = fixture
            .manager()
            .stop_with_options("worker", expecting(token))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error, "agent \"worker\" was replaced before this operation",
            "token={token:?}"
        );
        standing();
        // The handover's preflight asks the same abandonment, and it
        // used to abandon on the same terms.
        let error = fixture
            .manager()
            .stop_preflight("worker", &expecting(token))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error, "agent \"worker\" was replaced before this operation",
            "token={token:?}"
        );
        standing();
    }
    // The generation the journal proves still stops, abandoning the
    // dead candidate on the way and relaunching nothing.
    fixture
        .manager()
        .stop_with_options("worker", expecting(&old.token))
        .unwrap();
    assert!(!journal.exists());
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert_eq!(kept["new_token"], json!(candidate.token));
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(carry_ids(&candidate_carry), json!(["old-9"]));

    // Only the dead branch gained a check. A live candidate was
    // never this stop's to move, whatever token it expected, so
    // both doors keep the incomplete refusal the load already gave
    // rather than answering replaced for a lane nobody judged.
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    let carry = super::unrestored_carry(
        &fixture.root.join("registry"),
        "worker",
        &old.token,
        &["old-1"],
    );
    let candidate_carry = super::unrestored_carry(
        &fixture.root.join("registry"),
        "worker",
        &candidate.token,
        &["old-9"],
    );
    let journal = journal_path(&fixture, &old);
    let journal_bytes = fs::read(&journal).unwrap();
    let error = fixture
        .manager()
        .stop_with_options("worker", expecting("someone-elses-generation"))
        .unwrap_err()
        .to_string();
    assert_eq!(error, "revive of 'worker' is incomplete");
    let error = fixture
        .manager()
        .stop_preflight("worker", &expecting("someone-elses-generation"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("revive of 'worker' is incomplete; rerun `agentctl revive worker"),
        "{error}"
    );
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
    assert!(stage_path(&fixture, &old).join("agent.json").is_file());
    assert!(!fixture.root.join("registry/.revives/.abandoned").exists());
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(carry_ids(&candidate_carry), json!(["old-9"]));
    assert_eq!(
        fixture.manager().read_record("worker").unwrap().token,
        old.token
    );
}

#[test]
fn a_stop_preflight_judges_a_dead_candidate_without_moving_it() {
    // #3437 review: judging the stop token first fixed the
    // wrong-token mutation, but a correct-token preflight still
    // abandoned the dead candidate before the guards that may
    // refuse the stop, so a slot nobody could judge left the
    // candidate journal moved away and its copy's carry where no
    // standing reader looks for it. A preflight moves nothing now,
    // in refusal and in success alike; the stop itself still
    // abandons on its way through.
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(candidate.pane_id.clone().unwrap());
    let carry = super::unrestored_carry(
        &fixture.root.join("registry"),
        "worker",
        &old.token,
        &["old-1"],
    );
    let candidate_carry = super::unrestored_carry(
        &fixture.root.join("registry"),
        "worker",
        &candidate.token,
        &["old-9"],
    );
    let journal = journal_path(&fixture, &old);
    let journal_bytes = fs::read(&journal).unwrap();
    let staged = stage_path(&fixture, &old).join("agent.json");
    let standing = || {
        assert_eq!(
            fs::read(&journal).unwrap(),
            journal_bytes,
            "the preflight moved or changed the journal"
        );
        assert!(staged.is_file(), "the operation directory moved");
        assert!(
            !fixture.root.join("registry/.revives/.abandoned").exists(),
            "the preflight abandoned an attempt"
        );
        assert_eq!(carry_ids(&carry), json!(["old-1"]));
        assert_eq!(carry_ids(&candidate_carry), json!(["old-9"]));
        assert_eq!(
            fixture.manager().read_record("worker").unwrap().token,
            old.token
        );
    };
    let expecting = || StopOptions {
        expected_token: Some(old.token.clone()),
        ..StopOptions::default()
    };

    // The slot guard, which is the refusal the review named: the
    // record holds a slot whose blockers nobody here can judge.
    let mut record = fixture.manager().read_record("worker").unwrap();
    record.slot = Some("worker-slot".to_owned());
    fixture.manager().save_as_owner(&record).unwrap();
    let error = fixture
        .manager()
        .stop_preflight("worker", &expecting())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("blockers cannot be judged"),
        "the slot guard didn't refuse: {error}"
    );
    standing();

    // A guard past the slot plan refuses on the same terms.
    record.slot = None;
    fixture.manager().save_as_owner(&record).unwrap();
    let error = fixture
        .manager()
        .stop_preflight(
            "worker",
            &StopOptions {
                expected_record_sha256: Some("0".repeat(64)),
                ..expecting()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("--expected-record-sha256 requires"),
        "{error}"
    );
    standing();

    // Success is a judgement too, since a handover can still fail
    // after it. The stop that follows abandons and retires.
    assert_eq!(
        fixture
            .manager()
            .stop_preflight("worker", &expecting())
            .unwrap(),
        old.token
    );
    standing();
    fixture
        .manager()
        .stop_with_options("worker", expecting())
        .unwrap();
    assert!(!journal.exists(), "the stop didn't abandon the candidate");
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert_eq!(kept["new_token"], json!(candidate.token));
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(carry_ids(&candidate_carry), json!(["old-9"]));
}

#[test]
fn a_candidate_with_a_live_harness_is_never_abandoned() {
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    let before = files(&fixture.root.join("registry"));
    let plan = fixture
        .manager()
        .revive_with("worker", true, None, TIMEOUT, true)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    let error = fixture
        .manager()
        .revive_with("worker", false, None, TIMEOUT, true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("is not abandoned"), "{error}");
    let pane = candidate.pane_id.unwrap();
    assert!(
        error.contains(&pane) || error.contains("process"),
        "{error}"
    );
    assert_eq!(files(&fixture.root.join("registry")), before);
    assert!(journal_path(&fixture, &old).exists());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

#[test]
fn an_unprovable_candidate_is_abandoned_only_when_the_operator_asks() {
    // Interrupted before the candidate recorded a pane: a harness it may have started cannot be
    // checked, so revive refuses and names --abandon-candidate, which then relaunches. The old
    // queue is carried into the new generation (#1413): its prompt keeps its id, is not
    // archived, and is delivered or stays pending in the new queue, never failed unseen.
    let (fixture, old) = recoverable("claude", false);
    let queue = fixture.root.join("registry/agents/worker/queue/inbox");
    agent::create_private_directory(&queue, "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join("m-1.json"),
        &json!({"id": "m-1", "text": "[from lane-a via agentctl · reply: agentctl send lane-a]\nplease run the gate"}),
    )
    .unwrap();
    let queued = files(&queue);
    super::super::revive::fail_once("launching");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("refusing another launch"), "{error}");
    assert!(error.contains("--abandon-candidate"), "{error}");
    let result = fixture
        .manager()
        .revive_with("worker", false, None, TIMEOUT, true)
        .unwrap();
    assert!(result["abandoned_candidate"]["evidence"]
        .as_str()
        .unwrap()
        .contains("recorded no pane"));
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert_eq!(kept["explicit"], true);
    let archive = PathBuf::from(result["archive"].as_str().unwrap());
    assert_eq!(files(&archive.join("queue/inbox")), queued);
    assert_eq!(
        fixture.manager().load("worker").unwrap().lifecycle,
        "running"
    );
    assert_eq!(
        result["queued_carried"],
        json!([{"id": "m-1", "sender": "lane-a", "first_line": "please run the gate", "lane": "inbox"}]),
        "{result}"
    );
    assert_eq!(result["queued_archived"], json!([]), "{result}");
    assert_ne!(
        fixture.manager().message_state("worker", "m-1").unwrap(),
        Some(crate::agent::QueueMessageState::Failed),
        "{result}"
    );
    // With nothing interrupted, there is nothing to abandon.
    assert!(fixture
        .manager()
        .revive_with("worker", false, None, TIMEOUT, true)
        .unwrap_err()
        .to_string()
        .contains("no interrupted revive candidate"));
}

/// The switch journal whose revive stands interrupted at `launching`.
fn standing_switch_journal(fixture: &Fixture, old: &AgentRecord) {
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    agent::atomic_json(
        &restarts.join(format!("{}.json", old.token)),
        &json!({
            "schema": "agentctl-restart/v1", "name": "worker",
            "token": old.token, "phase": "exited", "session": "fresh-session",
            "harness_switch": {"from": "muse", "harness": old.harness,
                               "profile": "fast", "session": "fresh-session"},
        }),
    )
    .unwrap();
}

/// A bare revive that would abandon this candidate on its own
/// judgement refuses in the plan and for real, having changed
/// nothing on disk, closed no pane and launched nothing.
fn assert_abandon_fenced(fixture: &Fixture, old: &AgentRecord, label: &str) {
    standing_switch_journal(fixture, old);
    let before = files(&fixture.root.join("registry"));
    let closed = fixture.client.closed.lock().unwrap().clone();
    let environments = fixture.client.environments.lock().unwrap().len();
    let plan = fixture
        .manager()
        .revive_with("worker", true, None, TIMEOUT, false)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{label}: {plan}");
    let reason = plan["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("interrupted harness switch"),
        "{label}: {reason}"
    );
    assert!(
        reason.contains(
            "instead of abandoning the interrupted revive's candidate and launching again"
        ),
        "{label}: {reason}"
    );
    assert!(
        reason.contains("--switch-profile fast"),
        "{label}: {reason}"
    );
    let error = fixture
        .manager()
        .revive_with("worker", false, None, TIMEOUT, false)
        .unwrap_err()
        .to_string();
    assert_eq!(error, reason, "{label}");
    assert_eq!(
        files(&fixture.root.join("registry")),
        before,
        "{label}: the refusal mutated the registry"
    );
    assert_eq!(*fixture.client.closed.lock().unwrap(), closed, "{label}");
    assert_eq!(
        fixture.client.environments.lock().unwrap().len(),
        environments,
        "{label}"
    );
    assert!(journal_path(fixture, old).exists(), "{label}");
    assert!(
        !fixture.root.join("registry/.revives/.abandoned").exists(),
        "{label}"
    );
}

#[test]
fn a_switch_journal_fences_automatic_abandonment_and_keeps_the_explicit_escape() {
    // A pending revive beside a switch journal belongs to that
    // switch's rerun, finishing it included, and abandoning the
    // candidate on a bare revive's own judgement is the new plan
    // the fence exists to refuse: the dry row used to answer
    // `revive` with an owed note, which restore acted on, and the
    // real run closed the candidate's pane where it owned one,
    // ended the attempt, then refused the relaunch. An operator's
    // explicit flag keeps the exception the strict fence
    // deliberately left it, below.
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(candidate.pane_id.clone().unwrap());
    assert_abandon_fenced(&fixture, &old, "dead");

    // The candidate's pane holds a different conversation, and the
    // revive opened that pane itself, so abandonment would close it.
    let (fixture, old) = recoverable("claude", true);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("claude".to_owned()), Some("different".to_owned())));
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    assert_abandon_fenced(&fixture, &old, "not ours");

    // No pane recorded at all, which only --abandon-candidate
    // answers, and the owning routes pass no such flag. The flag
    // therefore has to work beside the journal or nothing can
    // ever get past this candidate: it marks the attempt failed
    // and launches nothing, and the minting round after it fences
    // the switch again, so the operator reruns the owning route
    // on a lane with no candidate left in the way.
    let (fixture, old) = recoverable("claude", false);
    super::super::revive::fail_once("launching");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    standing_switch_journal(&fixture, &old);
    let switch = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", old.token));
    let owed = fs::read(&switch).unwrap();
    let before = files(&fixture.root.join("registry"));
    let closed = fixture.client.closed.lock().unwrap().clone();
    let environments = fixture.client.environments.lock().unwrap().len();
    // The plan promises no launch, and it says what the flag does
    // before the fence stops the relaunch.
    let plan = fixture
        .manager()
        .revive_with("worker", true, None, TIMEOUT, true)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    let reason = plan["reason"].as_str().unwrap_or_default().to_owned();
    assert!(
        reason.contains("`--abandon-candidate` marks the interrupted revive's candidate failed"),
        "{reason}"
    );
    assert!(reason.contains("handoff is still owed"), "{reason}");
    assert!(reason.contains("--switch-profile fast"), "{reason}");
    assert_eq!(
        files(&fixture.root.join("registry")),
        before,
        "the plan mutated"
    );
    let error = fixture
        .manager()
        .revive_with("worker", false, None, TIMEOUT, true)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("candidate was abandoned and the attempt kept as evidence"),
        "{error}"
    );
    assert!(error.contains("relaunch after it then refused"), "{error}");
    assert!(error.contains("interrupted harness switch"), "{error}");
    assert!(error.contains("handoff is still owed"), "{error}");
    assert!(error.contains("--switch-profile fast"), "{error}");
    assert!(error.contains("instead of a bare revive"), "{error}");
    assert!(
        !journal_path(&fixture, &old).exists(),
        "the escape left the revive journal standing"
    );
    let abandoned: Vec<_> = fs::read_dir(fixture.root.join("registry/.revives/.abandoned"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(abandoned.len(), 1, "{abandoned:?}");
    assert_eq!(
        agent::read_private_json(&abandoned[0].join("abandoned.json")).unwrap()["explicit"],
        true
    );
    assert_eq!(
        fs::read(&switch).unwrap(),
        owed,
        "the switch journal changed"
    );
    assert_eq!(*fixture.client.closed.lock().unwrap(), closed);
    assert_eq!(
        fixture.client.environments.lock().unwrap().len(),
        environments,
        "the escape launched something"
    );
    // And the lane is the switch's alone now, with no candidate
    // for a second flag to abandon.
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("--switch-profile fast"), "{error}");

    // A failed launch in the revive's own pane, which abandonment
    // closes without anyone asking it to.
    let (fixture, old) = recoverable("codex", true);
    fixture
        .client
        .fail_start_once
        .store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    fixture
        .client
        .custom_at_idle_shell
        .store(false, Ordering::Relaxed);
    assert_abandon_fenced(&fixture, &old, "failed in its own pane");
}

#[test]
fn revive_launch_once_latch_refuses_unanchored_interruption_and_gates_ordinary_controls() {
    let (fixture, old) = recoverable("claude", false);
    super::super::revive::fail_once("launching");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
    assert!(fixture
        .manager()
        .get("worker")
        .unwrap_err()
        .to_string()
        .contains("revive"));
    assert!(fixture.manager().stop("worker").is_err());
    assert!(fixture
        .manager()
        .start("worker", &fixture.root, StartOptions::default())
        .is_err());
    let before = files(&fixture.root.join("registry"));
    let dry_run = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(dry_run["action"], "blocked");
    assert!(dry_run["reason"]
        .as_str()
        .unwrap()
        .contains("no automatic relaunch"));
    assert_eq!(files(&fixture.root.join("registry")), before);
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string()
        .contains("refusing another launch"));
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
}

#[test]
fn revive_preserves_unlaunched_partial_setup_before_retrying_once() {
    for point in [
        "operation-created",
        "stage-created",
        "stopped-prepared",
        "candidate-prepared",
    ] {
        let (fixture, old) = recoverable("claude", false);
        super::super::revive::fail_once(point);
        assert!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err(),
            "{point}"
        );
        assert!(!journal_path(&fixture, &old).exists(), "{point}");
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            1,
            "{point}"
        );
        let operation = stage_path(&fixture, &old).parent().unwrap().to_owned();
        let artifacts = files(&operation);
        let before = files(&fixture.root.join("registry"));
        assert_eq!(
            fixture
                .manager()
                .revive("worker", true, None, TIMEOUT)
                .unwrap()["action"],
            "revive",
            "{point}"
        );
        assert_eq!(files(&fixture.root.join("registry")), before, "{point}");
        assert_eq!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .unwrap()["revived"],
            true,
            "{point}"
        );
        let root = fixture.root.join("registry/.revives");
        let orphans: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".orphan-")
            })
            .collect();
        assert_eq!(orphans.len(), 1, "{point}");
        assert_eq!(files(&orphans[0]), artifacts, "{point}");
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            2,
            "{point}"
        );
    }
}

#[test]
fn revive_refuses_orphaned_setup_with_runtime_claims_or_unrecognized_artifacts() {
    for modification in ["pane", "session", "unknown", "symlink", "hardlink"] {
        let (fixture, old) = recoverable("claude", false);
        super::super::revive::fail_once("candidate-prepared");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        let stage = stage_path(&fixture, &old);
        let record_path = stage.join("agent.json");
        match modification {
            "pane" | "session" => {
                let mut candidate = agent::read_private_json(&record_path).unwrap();
                if modification == "pane" {
                    candidate["pane_id"] = json!("unproven-pane");
                } else {
                    candidate["session_agent"] = json!("claude");
                    candidate["session_value"] = old
                        .native_session
                        .as_ref()
                        .map_or(Value::Null, |native| json!(native.value));
                }
                agent::atomic_json(&record_path, &candidate).unwrap();
            }
            "unknown" => fs::write(stage.join("unrecognized"), "retained").unwrap(),
            "symlink" => {
                std::os::unix::fs::symlink(&record_path, stage.join(".agent.json-recovery-1-1-0"))
                    .unwrap()
            }
            _ => fs::hard_link(&record_path, stage.join(".agent.json-recovery-1-1-0")).unwrap(),
        }
        let before = files(&fixture.root.join("registry"));
        assert!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err(),
            "{modification}"
        );
        assert_eq!(
            files(&fixture.root.join("registry")),
            before,
            "{modification}"
        );
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            1,
            "{modification}"
        );
    }
}

#[test]
fn revive_preserves_both_producers_private_setup_temporary_files() {
    let (fixture, old) = recoverable("claude", false);
    super::super::revive::fail_once("candidate-prepared");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let stage = stage_path(&fixture, &old);
    for name in [
        ".agent.json-recovery-17-123456789-0",
        ".agent.json-recovery-19-aabbccddeeff00112233445566778899",
    ] {
        let path = stage.join(name);
        fs::write(&path, b"retained temporary").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let operation = stage.parent().unwrap();
    let artifacts = files(operation);
    assert_eq!(
        fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap()["revived"],
        true
    );
    let orphan = fs::read_dir(fixture.root.join("registry/.revives"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".orphan-")
        })
        .unwrap();
    assert_eq!(files(&orphan), artifacts);
}

#[test]
fn revive_staged_pane_and_session_stay_reserved_across_archive_publication_gap() {
    let (fixture, old) = recoverable("codex", true);
    super::super::revive::fail_once("archived");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    assert!(!fixture.root.join("registry/agents/worker").exists());
    let candidate =
        agent::read_private_json(&stage_path(&fixture, &old).join("agent.json")).unwrap();
    let mut options = fixture.adopt_options();
    options.pane_id = candidate["pane_id"].as_str().unwrap().to_owned();
    let error = fixture
        .manager()
        .adopt("alias", options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already registered"), "{error}");
    assert!(!fixture.root.join("registry/agents/alias").exists());
    assert!(fixture
        .manager()
        .start(
            "duplicate",
            &fixture.root,
            StartOptions {
                resume: old
                    .native_session
                    .as_ref()
                    .map(|native| native.value.clone()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            }
        )
        .unwrap_err()
        .to_string()
        .contains("already registered"));
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    let before = files(&fixture.root.join("registry"));
    assert_eq!(
        fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap()["action"],
        "recover"
    );
    assert_eq!(files(&fixture.root.join("registry")), before);
    assert_eq!(
        fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap()["revived"],
        true
    );
}

// Another lane's planned replace, targeting `target` as its new
// name and recording every choice a replace of `target` itself
// would make with the options below. The loose switch reader
// matches it for `target`, which is the whole point: only the
// journal's own name and phase say whose it is.
fn stranger_planned_replace(fixture: &Fixture, target: &str, brief: &str) -> PathBuf {
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let path = restarts.join("other-generation.json");
    agent::atomic_json(
        &path,
        &json!({
            "schema": "agentctl-restart/v1", "name": "other",
            "token": "other-generation", "phase": "planned",
            "session": "11111111-2222-4333-8444-555555555555",
            "discarded_queued_input": [], "stopped_background_items": [],
            "harness_switch": {"from": "muse", "from_session": "sess-1",
                               "harness": "muse", "profile": null,
                               "session": "11111111-2222-4333-8444-555555555555"},
            "replace": {
                "brief": format!("{brief}\n"), "message_id": "replace-1",
                "digest": format!("{:x}", Sha256::digest(format!("{brief}\0").as_bytes())),
                "handoff": false, "purpose": brief, "pending_cancelled": [],
                "keep_bindings": false, "new_name": target,
                "keep_checkout": false, "task": null, "bases": [], "branches": [],
                "model": null, "effort": null, "purpose_option": null,
                "pending": "Refuse", "bindings": "Refuse", "force": false,
                "slot_plan": null, "recycled": null, "arrivals_cancelled": null,
                "forced": null, "departure": null,
            },
            "old_record": {}, "started_at": 1.0,
        }),
    )
    .unwrap();
    path
}

#[test]
fn an_archived_interactive_lane_with_its_own_journal_finishes_through_it() {
    // A crash after `finish_revive` archived the stopped old
    // generation and before it published the candidate, driven
    // through the real launch. The old record carries a finished
    // stamp, so the archived rename path would have changed its
    // bytes for certain: it cleared the stamp, marked the record
    // running and renamed it live, and the revive behind it then
    // kept failing the journal's original-record check, because
    // the running record matched neither digest the journal
    // pinned. The journal has to judge the exact stopped artifact
    // it archived instead.
    let (fixture, mut old) = recoverable("codex", true);
    let manager = fixture.manager();
    old.set_finished(Some(&Finished::verdict(
        false,
        1.0,
        None,
        None,
        "DONE: the lane finished",
    )));
    manager.save(&old).unwrap();
    super::super::revive::fail_once("archived");
    let error = manager
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("archived"), "{error}");
    let archived = fixture
        .root
        .join("registry/archive")
        .join(format!("worker-{}", old.token));
    let stopped = fs::read(archived.join("agent.json")).unwrap();
    let document: Value = serde_json::from_slice(&stopped).unwrap();
    assert_eq!(document["lifecycle"], "stopped", "{document}");
    assert!(
        document.get("finished").is_some(),
        "the stamp the rename would have cleared: {document}"
    );
    assert!(manager.record_absent("worker").unwrap());
    assert!(journal_path(&fixture, &old).exists(), "the journal stands");
    let launches = fixture.client.environments.lock().unwrap().len();

    // A stranger reserving the name still wins, and this route's
    // fence is an error rather than a blocked row, dry run
    // included. The shared named refusal replacing the strict
    // fence's generic words has to name the rerun instead, since
    // some of its routes meet it after an explicit abandonment and
    // couldn't promise nothing changed there. The byte check
    // below is what proves neither run touches this archive.
    let stranger = stranger_planned_replace(&fixture, "worker", "New work");
    for dry_run in [true, false] {
        let error = manager
            .revive_archived("worker", dry_run, Some(&old.token), TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(error.contains("interrupted replace"), "{error}");
        assert!(
            error.contains("rerun `agentctl replace worker` with the same brief"),
            "{error}"
        );
        assert!(error.contains("instead of a bare revive"), "{error}");
        assert_eq!(fs::read(archived.join("agent.json")).unwrap(), stopped);
        assert!(manager.record_absent("worker").unwrap());
    }
    fs::remove_file(&stranger).unwrap();

    // The dry run promises the pending journal's plan, not an
    // ordinary archived restore, and it changes no file.
    let before = files(&fixture.root.join("registry"));
    let plan = manager
        .revive_archived("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "recover", "{plan}");
    assert_eq!(plan["transaction_phase"], "ready", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .unwrap()
            .contains("incomplete revive transaction"),
        "{plan}"
    );
    assert!(plan.get("archived").is_none(), "{plan}");
    assert_eq!(files(&fixture.root.join("registry")), before);

    // The real rerun finishes the journal: it publishes the
    // candidate the interrupted revive already launched, and the
    // archive keeps the exact stopped bytes, stamp and all.
    let result = manager
        .revive_archived("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(result["previous_token"], old.token, "{result}");
    assert!(
        result.get("archived_carried_edge").is_none(),
        "nothing renamed the archive back: {result}"
    );
    assert_eq!(fs::read(archived.join("agent.json")).unwrap(), stopped);
    assert!(!journal_path(&fixture, &old).exists());
    let live = manager.load("worker").unwrap();
    assert_ne!(live.token, old.token);
    assert!(live.finished().is_none(), "the candidate carries no stamp");
    assert_eq!(
        fixture.client.environments.lock().unwrap().len(),
        launches,
        "the rerun launched nothing again"
    );
}

#[test]
fn a_strangers_planned_replace_cant_settle_this_lanes_debt() {
    // Debt settlement used to exempt a prior journal by path
    // before the claim proved whose it was. The loose reader
    // matched another lane's planned replace when this lane was
    // its `new_name`, so a caller whose flags and brief matched
    // every recorded choice — the journal below records exactly
    // the options this call passes — amended and saved the pinned
    // record as owner, and the claim only refused the operation
    // afterwards. The finished stamp makes that save visible: an
    // amendment clears it. The scope reading no longer takes a
    // stranger's token for this lane's prior at all, so main's
    // strict fence is the refusal that answers now, and it stands
    // ahead of the custody and debt settlements below it; the
    // unchanged bytes are what pin that order.
    let (fixture, mut old) = live_muse_worker();
    let manager = fixture.manager();
    old.set_finished(Some(&Finished::verdict(
        false,
        1.0,
        None,
        None,
        "DONE: the lane finished",
    )));
    manager.save(&old).unwrap();
    let debts = fixture.root.join("registry/.revive-debts");
    agent::create_private_directory(&debts, "test debts", false, false).unwrap();
    let debt = debts.join(format!("{}.json", old.token));
    agent::atomic_json(
        &debt,
        &json!({
            "schema": "agentctl-revive-debt/v1", "name": "worker",
            "journal": "worker-before.json", "published_token": old.token,
            "archive_identity": "worker-before",
            "old_tokens": ["worker-before"], "owed_at": 100.0,
        }),
    )
    .unwrap();
    let journal = stranger_planned_replace(&fixture, "worker", "New work");
    let record_path = fixture.root.join("registry/agents/worker/agent.json");
    let before = fs::read(&record_path).unwrap();
    let debt_before = fs::read(&debt).unwrap();
    let journal_before = fs::read(&journal).unwrap();
    let runs = fixture.client.runs.lock().unwrap().clone();

    let options = ReplaceOptions {
        brief: "New work".to_owned(),
        sender_header: "[from coordinator via agentctl]".to_owned(),
        handoff: None,
        profile: None,
        model: None,
        effort: None,
        purpose: None,
        pending: ReplacePending::Refuse,
        when_idle: false,
        force: false,
        wait_idle: Duration::from_secs(30),
        startup_timeout: TIMEOUT,
        stop_background_tasks: true,
        discard_queued_input: false,
        keep_bindings: false,
        new_name: Some("worker".to_owned()),
        bindings: RenameBindings::Refuse,
        brief_inspected: false,
        keep_checkout: false,
        task: None,
        bases: Vec::new(),
        branches: Vec::new(),
        expected_token: None,
        message_id: None,
        abandon_candidate: false,
    };
    let error = manager.replace("worker", &options).unwrap_err().to_string();
    assert!(
        error.contains("agent 'worker' has an interrupted replace in its planned phase")
            && error.contains("which this route doesn't own")
            && error.contains("nothing was changed"),
        "{error}"
    );
    assert_eq!(
        fs::read(&record_path).unwrap(),
        before,
        "the debt amended beside a journal nobody proved"
    );
    assert_eq!(
        fs::read(&debt).unwrap(),
        debt_before,
        "the debt still stands"
    );
    assert_eq!(fs::read(&journal).unwrap(), journal_before);
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        runs,
        "nothing was typed"
    );

    // The debt was real and amendable all along, which is what
    // makes the refusal above discriminate: once the stranger's
    // journal goes, an ordinary revive settles it and clears the
    // stamp the amendment rejudges.
    fs::remove_file(&journal).unwrap();
    let settled = manager.revive("worker", false, None, TIMEOUT).unwrap();
    assert_eq!(settled["action"], "revive-debt", "{settled}");
    assert_eq!(settled["revive_debt_standing"], false, "{settled}");
    assert!(!debt.exists());
    assert!(manager.read_record("worker").unwrap().finished().is_none());
}

#[test]
fn revive_recovers_failed_or_starting_candidate_only_with_its_saved_live_anchor() {
    for lifecycle in ["starting", "launch_failed"] {
        let (fixture, old) = recoverable("claude", false);
        super::super::revive::fail_once("launched");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        let path = stage_path(&fixture, &old).join("agent.json");
        let mut candidate = agent::read_private_json(&path).unwrap();
        candidate["lifecycle"] = json!(lifecycle);
        candidate["error"] = json!("injected failure after pinning");
        agent::atomic_json(&path, &candidate).unwrap();
        assert_eq!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .unwrap()["revived"],
            true
        );
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
    }
}

#[test]
fn revive_lost_close_acknowledgment_reconciles_only_explicit_absence() {
    let (fixture, old) = recoverable("claude", false);
    fixture
        .client
        .fail_after_close
        .store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string()
        .contains("close is uncertain"));
    assert_eq!(
        agent::read_private_json(&journal_path(&fixture, &old)).unwrap()["phase"],
        "published"
    );
    assert_eq!(
        fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap()["revived"],
        true
    );
    assert_eq!(fixture.client.closed.lock().unwrap().len(), 1);
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

#[test]
fn revive_never_adopts_a_replacement_idle_shell_as_cleanup_authority() {
    let (fixture, old) = recoverable("claude", false);
    fixture.client.fail_close.store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    fixture.client.fail_close.store(false, Ordering::Relaxed);
    fixture
        .client
        .foreign_shell_identity
        .lock()
        .unwrap()
        .starttime_ticks += 1;
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string()
        .contains("shell generation changed"));
    assert!(journal_path(&fixture, &old).exists());
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

#[test]
fn revive_published_retry_does_not_require_the_new_harness_to_still_run() {
    let (fixture, old) = recoverable("claude", false);
    fixture.client.fail_close.store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let new: AgentRecord = serde_json::from_value(
        agent::read_private_json(&fixture.root.join("registry/agents/worker/agent.json")).unwrap(),
    )
    .unwrap();
    kill_owned(&fixture, &new);
    fixture.client.fail_close.store(false, Ordering::Relaxed);
    assert_eq!(
        fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap()["revived"],
        true
    );
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

#[test]
fn revive_published_retry_retains_the_journal_if_a_stage_reappears() {
    let (fixture, old) = recoverable("claude", false);
    super::super::revive::fail_once("published");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let stage = stage_path(&fixture, &old);
    DirBuilder::new().mode(0o700).create(&stage).unwrap();
    fs::copy(
        fixture.root.join("registry/agents/worker/agent.json"),
        stage.join("agent.json"),
    )
    .unwrap();
    let before = files(&fixture.root.join("registry"));
    assert_eq!(
        fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap()["action"],
        "blocked"
    );
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string()
        .contains("conflicting staged generation"));
    assert_eq!(files(&fixture.root.join("registry")), before);
    assert!(journal_path(&fixture, &old).exists());
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

#[test]
fn revive_detects_changed_old_bytes_and_staged_directory_generation() {
    for mutation in ["old-bytes", "new-directory", "new-policy", "stopped-bytes"] {
        let (fixture, old) = recoverable("claude", false);
        super::super::revive::fail_once("ready");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        match mutation {
            "old-bytes" => {
                let path = fixture.root.join("registry/agents/worker/agent.json");
                let mut value = agent::read_private_json(&path).unwrap();
                value["opaque"] = json!("changed");
                agent::atomic_json(&path, &value).unwrap();
            }
            "new-directory" => {
                let path = stage_path(&fixture, &old);
                let bytes = fs::read(path.join("agent.json")).unwrap();
                fs::rename(&path, path.with_file_name("replaced-new")).unwrap();
                agent::create_private_directory(&path, "replacement test candidate", false, false)
                    .unwrap();
                fs::write(path.join("agent.json"), bytes).unwrap();
                fs::set_permissions(path.join("agent.json"), fs::Permissions::from_mode(0o600))
                    .unwrap();
            }
            "new-policy" => {
                let path = stage_path(&fixture, &old).join("agent.json");
                let mut value = agent::read_private_json(&path).unwrap();
                value["arguments"] = json!(["--resume", "different"]);
                agent::atomic_json(&path, &value).unwrap();
            }
            _ => {
                let path = stage_path(&fixture, &old)
                    .parent()
                    .unwrap()
                    .join("stopped.json");
                let mut value = agent::read_private_json(&path).unwrap();
                value["opaque"] = json!("changed");
                agent::atomic_json(&path, &value).unwrap();
            }
        }
        assert!(
            fixture
                .manager()
                .revive("worker", false, None, TIMEOUT)
                .is_err(),
            "{mutation}"
        );
        assert!(journal_path(&fixture, &old).exists());
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
        assert!(fixture.client.closed.lock().unwrap().is_empty());
    }
}

#[test]
fn pending_failed_candidate_reserves_its_pane_and_native_conversation() {
    let (fixture, old) = recoverable("claude", false);
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let path = stage_path(&fixture, &old).join("agent.json");
    let mut candidate = agent::read_private_json(&path).unwrap();
    candidate["lifecycle"] = json!("launch_failed");
    agent::atomic_json(&path, &candidate).unwrap();
    let pane = candidate["pane_id"].as_str().unwrap();
    assert_eq!(
        fixture
            .manager()
            .claim_owner(pane, candidate["terminal_id"].as_str(), Some("peer"))
            .unwrap(),
        Some("worker".to_owned())
    );
    let native = old.native_session.unwrap();
    assert_eq!(
        fixture
            .manager()
            .identity_owner(&native.agent, &native.value, Some("peer"))
            .unwrap()
            .unwrap()
            .name,
        "worker"
    );
}

#[test]
fn revive_all_snapshots_tokens_and_continues_independent_blocked_records() {
    let (fixture, old) = recoverable("claude", false);
    let manager = fixture.manager();
    let mut peer = old.clone();
    peer.name = "peer".to_owned();
    peer.token = "different-generation".to_owned();
    peer.native_session = None;
    peer.session_agent = None;
    peer.session_value = None;
    // The clone's spec named the worker's session, which now binds
    // (#1603 agentctl-orphaned-harness); this peer names none.
    peer.clear_launch_spec_session();
    peer.harness_identity = None;
    peer.anchor_rule = None;
    peer.pane_id = Some("unknown-pane".to_owned());
    peer.tab_id = Some("unknown-tab".to_owned());
    peer.terminal_id = Some("unknown-terminal".to_owned());
    let directory = fixture.root.join("registry/agents/peer");
    agent::create_private_directory(&directory, "test blocked peer", false, false).unwrap();
    manager.save(&peer).unwrap();
    let plan = manager.revive_all(true, TIMEOUT).unwrap();
    assert_eq!(plan["blocked"], 1);
    assert_eq!(plan["revived"], 0);
    let result = manager.revive_all(false, TIMEOUT).unwrap();
    assert_eq!(result["blocked"], 1);
    assert_eq!(result["revived"], 1);
    assert_eq!(result["agents"].as_array().unwrap().len(), 2);
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

fn profile_fixture() -> (Fixture, AgentRecord, PathBuf) {
    profile_fixture_with(&[], json!({}))
}

/// `profile_fixture` with extra profile argv and profile keys (#2994).
fn profile_fixture_with(extra_argv: &[&str], extra: Value) -> (Fixture, AgentRecord, PathBuf) {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test profile config", false, false).unwrap();
    let path = directory.join("profiles.json");
    let argv: Vec<String> = ["--allowedTools", "Read", "--dangerously-skip-permissions"]
        .iter()
        .chain(extra_argv)
        .map(|item| (*item).to_owned())
        .collect();
    let mut profile = json!({"harness":"claude","mode":"interactive","model":"opus","reasoning_effort":"high",
        "argv": argv.clone(), "env":{"RECOVERY_MODE":"profile-private-value"}});
    for (key, value) in extra.as_object().unwrap() {
        profile[key] = value.clone();
    }
    let no_mcp_servers = profile.get("coordinator_lean").is_some();
    agent::atomic_json(
        &path,
        &json!({"schema":"agentctl-profiles/v1","profiles":{
            "claude-recovery": profile
        }}),
    )
    .unwrap();
    let harness_args = argv;
    fixture
        .manager()
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "high",
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("claude-recovery".to_owned()),
                model: Some("opus".to_owned()),
                harness_args,
                no_mcp_servers,
                environment: vec!["RECOVERY_MODE=profile-private-value".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let old = fixture.manager().load("worker").unwrap();
    kill_owned(&fixture, &old);
    (fixture, old, path)
}

#[test]
fn revive_loads_profile_environment_privately_and_keeps_its_policy() {
    let (fixture, old, _) = profile_fixture();
    let before = files(&fixture.root.join("registry"));
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive");
    assert!(!plan.to_string().contains("profile-private-value"));
    assert_eq!(files(&fixture.root.join("registry")), before);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["profile"], "claude-recovery");
    assert!(!result.to_string().contains("profile-private-value"));
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(&new.arguments[2..], &old.arguments[2..]);
    assert_eq!(
        fixture.client.environments.lock().unwrap()[1],
        ["RECOVERY_MODE=profile-private-value"]
    );
}

#[test]
fn revive_rebuilds_a_spec_from_the_current_profile() {
    // #1928: declared settings apply at the next natural restart or
    // restore, so a revive launches what the profile says now instead of
    // replaying the stored arguments forever.
    for field in ["model", "argv", "environment"] {
        let (fixture, _, path) = profile_fixture();
        let mut config = agent::read_private_json(&path).unwrap();
        let profile = &mut config["profiles"]["claude-recovery"];
        match field {
            "model" => profile["model"] = json!("different"),
            "argv" => {
                profile["argv"] = json!([
                    "--allowedTools",
                    "Read,Write",
                    "--dangerously-skip-permissions"
                ])
            }
            _ => profile["env"] = json!({"DIFFERENT_MODE":"profile-private-value"}),
        }
        agent::atomic_json(&path, &config).unwrap();
        let manager = fixture.manager();
        let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
        assert_eq!(plan["action"], "revive", "{field}: {plan}");
        assert!(
            plan["profile_refresh"]["fields"]
                .as_array()
                .is_some_and(|fields| fields.iter().any(|value| value == field
                    || (field == "environment" && value == "environment_names"))),
            "{field}: {plan}"
        );
        assert!(!plan.to_string().contains("profile-private-value"));
        manager.revive("worker", false, None, TIMEOUT).unwrap();
        let new = manager.load("worker").unwrap();
        match field {
            "model" => assert_eq!(new.model.as_deref(), Some("different")),
            "argv" => assert!(new
                .arguments
                .windows(2)
                .any(|pair| pair == ["--allowedTools", "Read,Write"])),
            _ => {
                assert_eq!(new.environment_names, ["DIFFERENT_MODE"]);
                assert_eq!(
                    fixture.client.environments.lock().unwrap()[1],
                    ["DIFFERENT_MODE=profile-private-value"]
                );
            }
        }
        assert!(manager.status("worker").unwrap()["profile_drift"].is_null());
    }
}

#[test]
fn revive_carries_settings_the_profile_gained_after_launch() {
    // #1928 incident shape: a lane launched before its profile gained
    // `--settings` is revived after the edit, and the new generation
    // carries the flag; the refresh report names flags only, never values.
    let (fixture, old, path) = profile_fixture();
    let mut config = agent::read_private_json(&path).unwrap();
    config["profiles"]["claude-recovery"]["argv"] = json!([
        "--allowedTools",
        "Read",
        "--dangerously-skip-permissions",
        "--settings",
        "/private/lane-settings.json"
    ]);
    agent::atomic_json(&path, &config).unwrap();
    let manager = fixture.manager();
    // A running lane keeps showing drift, so an operator knows a restart
    // is pending; nothing restarts it for them.
    let drift = &manager.status("worker").unwrap()["profile_drift"];
    assert_eq!(drift["fields"], json!(["argv"]), "{drift}");
    let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert_eq!(
        plan["profile_refresh"]["flags"],
        json!(["--settings"]),
        "{plan}"
    );
    assert!(!plan["profile_refresh"]
        .to_string()
        .contains("lane-settings"));
    let result = manager.revive("worker", false, None, TIMEOUT).unwrap();
    assert_eq!(
        result["profile_refresh"]["flags"],
        json!(["--settings"]),
        "{result}"
    );
    assert!(!result["profile_refresh"]
        .to_string()
        .contains("lane-settings"));
    let new = manager.load("worker").unwrap();
    assert!(new
        .arguments
        .windows(2)
        .any(|pair| pair == ["--settings", "/private/lane-settings.json"]));
    let spec = new.launch_spec.as_ref().unwrap();
    assert!(spec["argv"]
        .as_array()
        .unwrap()
        .windows(2)
        .any(|pair| pair == [json!("--settings"), json!("/private/lane-settings.json")]));
    assert_eq!(
        new.resume,
        old.native_session
            .as_ref()
            .map(|native| native.value.clone())
    );
    assert!(manager.status("worker").unwrap()["profile_drift"].is_null());
}

#[test]
fn restart_rebuilds_from_the_current_profile_without_the_refresh_flag() {
    // #1928: a plain restart refreshes through its revive; the explicit
    // --refresh-profile stays valid but is no longer the only path.
    let (fixture, _old, path) = profile_fixture();
    edit_profile(&path);
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(
        result["profile_refresh"],
        json!(["environment_names", "argv"]),
        "{result}"
    );
    let new = fixture.manager().load("worker").unwrap();
    assert!(new
        .arguments
        .windows(2)
        .any(|pair| pair == ["--allowedTools", "Read,Write"]));
    assert_eq!(new.environment_names, ["RECOVERY_MODE", "ULTRA_MODE"]);
}

#[test]
fn revive_without_a_spec_refuses_profile_model_effort_argv_and_environment_name_drift() {
    for field in ["model", "effort", "argv", "environment"] {
        let (fixture, mut old, path) = profile_fixture();
        old.launch_spec = None;
        fixture.manager().save(&old).unwrap();
        let mut config = agent::read_private_json(&path).unwrap();
        let profile = &mut config["profiles"]["claude-recovery"];
        match field {
            "model" => profile["model"] = json!("different"),
            "effort" => profile["reasoning_effort"] = json!("medium"),
            "argv" => profile["argv"] = json!(["--allowedTools", "Read,Write"]),
            _ => profile["env"] = json!({"DIFFERENT_MODE":"profile-private-value"}),
        }
        agent::atomic_json(&path, &config).unwrap();
        let plan = fixture
            .manager()
            .revive("worker", true, None, TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "blocked", "{field}");
        assert!(!plan.to_string().contains("profile-private-value"));
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
    }
}

// #1023 agentctl-restart-profile-refresh: an operator can move a stopped or restarted agent onto
// its profile's current definition without a new start.

/// Give the fixture's profile a new environment variable and new argv, as an operator editing
/// profiles.json does.
fn edit_profile(path: &Path) {
    let mut config = agent::read_private_json(path).unwrap();
    let profile = &mut config["profiles"]["claude-recovery"];
    profile["argv"] = json!([
        "--allowedTools",
        "Read,Write",
        "--dangerously-skip-permissions"
    ]);
    profile["env"] = json!({"RECOVERY_MODE": "profile-private-value", "ULTRA_MODE": "on"});
    agent::atomic_json(path, &config).unwrap();
}

#[test]
fn revive_with_a_refreshed_profile_launches_its_new_environment_on_the_same_conversation() {
    let (fixture, old, path) = profile_fixture();
    let manager = fixture.manager();
    assert!(manager.status("worker").unwrap()["profile_drift"].is_null());
    edit_profile(&path);
    let drift = &manager.status("worker").unwrap()["profile_drift"];
    assert_eq!(
        drift["fields"],
        json!(["environment_names", "argv"]),
        "{drift}"
    );
    assert_eq!(drift["fix"], "agentctl restart worker --refresh-profile");
    let refreshed = manager.refresh_profile("worker").unwrap();
    assert_eq!(refreshed["changed"], json!(["environment_names", "argv"]));
    assert!(!refreshed.to_string().contains("profile-private-value"));
    manager.revive("worker", false, None, TIMEOUT).unwrap();
    assert_eq!(
        fixture.client.environments.lock().unwrap()[1],
        ["RECOVERY_MODE=profile-private-value", "ULTRA_MODE=on"]
    );
    let new = manager.load("worker").unwrap();
    assert_eq!(
        new.resume,
        old.native_session
            .as_ref()
            .map(|native| native.value.clone())
    );
    assert!(new
        .arguments
        .windows(2)
        .any(|pair| pair == ["--allowedTools", "Read,Write"]));
    assert_eq!(new.environment_names, ["RECOVERY_MODE", "ULTRA_MODE"]);
    assert!(manager.status("worker").unwrap()["profile_drift"].is_null());
}

#[test]
fn restart_with_a_refreshed_profile_relaunches_from_it() {
    let (fixture, _old, path) = profile_fixture();
    edit_profile(&path);
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(30),
            TIMEOUT,
            false,
            true,
            false,
        )
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(
        result["profile_refresh"],
        json!(["environment_names", "argv"])
    );
    assert_eq!(
        fixture.client.environments.lock().unwrap()[1],
        ["RECOVERY_MODE=profile-private-value", "ULTRA_MODE=on"]
    );
}

#[test]
fn a_profile_refresh_refuses_a_running_harness_and_a_profile_that_changed_harness() {
    let (fixture, old, path) = profile_fixture();
    let manager = fixture.manager();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    let error = manager.refresh_profile("worker").unwrap_err().to_string();
    assert!(error.contains("--refresh-profile"), "{error}");
    kill_owned(&fixture, &old);
    let mut config = agent::read_private_json(&path).unwrap();
    config["profiles"]["claude-recovery"]["harness"] = json!("codex");
    config["profiles"]["claude-recovery"]["argv"] = json!(["--yolo"]);
    agent::atomic_json(&path, &config).unwrap();
    let error = manager.refresh_profile("worker").unwrap_err().to_string();
    assert!(error.contains("another harness or mode"), "{error}");
    assert_eq!(manager.load("worker").unwrap(), old);
}

#[test]
fn revive_checks_recorded_slot_path_and_isolation_in_read_only_preflight() {
    for field in ["path", "isolation"] {
        let (fixture, mut old) = recoverable("claude", false);
        old.slot = Some("slot_name".to_owned());
        old.slot_project = Some(fixture.root.display().to_string());
        old.slot_isolation = Some("userns".to_owned());
        let spec = old.launch_spec.as_mut().unwrap();
        spec["slot"] = json!(old.slot);
        spec["slot_project"] = json!(old.slot_project);
        spec["slot_isolation"] = json!(old.slot_isolation);
        fixture.manager().save(&old).unwrap();
        let bin = fixture.root.join("wrkslots-test");
        let output_path = if field == "path" {
            fixture.root.join("changed")
        } else {
            fixture.root.clone()
        };
        let output = json!({"command":"exec owner-policy", "slot_path":output_path, "cwd":output_path, "isolation":if field == "path" { "userns" } else { "cgroup" }}).to_string();
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' '{}'\n",
            output.replace('\'', "'\\''")
        );
        fs::write(&bin, script).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let before = files(&fixture.root.join("registry"));
        let mut manager = fixture.manager();
        manager.revive_wrkslots_executable = Some(bin);
        let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
        assert_eq!(plan["action"], "blocked");
        assert!(
            plan["reason"]
                .as_str()
                .unwrap()
                .contains("landing directory"),
            "{plan}"
        );
        assert_eq!(files(&fixture.root.join("registry")), before);
        assert_eq!(fixture.client.environments.lock().unwrap().len(), 1);
    }
}

#[test]
fn revive_heals_a_slot_project_recorded_as_the_slot_itself() {
    let _procs = super::pretend_processes(Vec::new());
    // #1140: the record names its own slot directory as the project.
    // Forcing that root resolves double-nested, so the plan retries
    // unforced, the slot manager discovers the holding root, and only the
    // exact recorded cwd and isolation are accepted. (Dry run: the fake
    // Herdr reports every pane at the fixture root, so a real launch into
    // the nested slot directory cannot be modelled here.)
    let (fixture, mut old) = recoverable("claude", false);
    let project = fixture.root.join("project");
    let slot_dir = project.join("worktrees/slots/existing_slot");
    fs::create_dir_all(&slot_dir).unwrap();
    fs::write(project.join(".wrkslots.yml"), "project\n").unwrap();
    fs::write(slot_dir.join(".wrkslots.yml"), "slot copy\n").unwrap();
    let slot_dir = fs::canonicalize(&slot_dir).unwrap();
    old.cwd = slot_dir.display().to_string();
    old.slot = Some("existing_slot".to_owned());
    old.slot_project = Some(slot_dir.display().to_string());
    old.slot_isolation = Some("userns".to_owned());
    let spec = old.launch_spec.as_mut().unwrap();
    spec["cwd"] = json!(old.cwd);
    spec["slot"] = json!(old.slot);
    spec["slot_project"] = json!(old.slot_project);
    spec["slot_isolation"] = json!(old.slot_isolation);
    fixture.manager().save(&old).unwrap();
    // The recorded pane is gone (a reboot took it), so the recovery proof
    // is the missing-pane one and never compares the fake pane's cwd.
    let pane = old.pane_id.clone().unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|row| row.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    // Like the real slot manager: a forced root resolves nested under it;
    // unforced discovery from the slot resolves the slot itself.
    let nested = slot_dir.join("worktrees/slots/existing_slot");
    let argv_log = fixture.root.join("wrkslots-argv");
    let bin = fixture.root.join("wrkslots-test");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncase \"$*\" in *--project-root*) \
         printf '%s\\n' '{{\"command\":\"exec nested\",\"slot_path\":\"{1}\",\"cwd\":\"{1}\",\"isolation\":\"userns\"}}' ;;\n\
         *) printf '%s\\n' '{{\"command\":\"exec healed\",\"slot_path\":\"{2}\",\"cwd\":\"{2}\",\"isolation\":\"userns\"}}' ;;\nesac\n",
        argv_log.display(),
        nested.display(),
        slot_dir.display(),
    );
    fs::write(&bin, script).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(bin);
    let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    let argv = fs::read_to_string(&argv_log).unwrap();
    assert!(
        !argv.contains("--project-root"),
        "the heal must not force the recorded root: {argv}"
    );
}

#[test]
fn revive_reuses_the_recorded_slot_without_allocation_or_rebinding() {
    let (fixture, mut old) = recoverable("claude", false);
    old.slot = Some("existing_slot".to_owned());
    old.slot_project = Some(fixture.root.display().to_string());
    old.slot_isolation = Some("userns".to_owned());
    let spec = old.launch_spec.as_mut().unwrap();
    spec["slot"] = json!(old.slot);
    spec["slot_project"] = json!(old.slot_project);
    spec["slot_isolation"] = json!(old.slot_isolation);
    fixture.manager().save(&old).unwrap();
    let output = json!({"command":"exec preserved-owner-policy", "slot_path":fixture.root, "cwd":fixture.root, "isolation":"userns"}).to_string();
    let bin = fixture.root.join("wrkslots-test");
    fs::write(
        &bin,
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{}'\n",
            output.replace('\'', "'\\''")
        ),
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(bin);
    let before = files(&fixture.root.join("registry"));
    assert_eq!(
        manager.revive("worker", true, None, TIMEOUT).unwrap()["action"],
        "revive"
    );
    assert_eq!(files(&fixture.root.join("registry")), before);
    assert!(fixture.client.slot_commands.lock().unwrap().is_empty());
    assert_eq!(
        manager.revive("worker", false, None, TIMEOUT).unwrap()["revived"],
        true
    );
    let new = manager.load("worker").unwrap();
    assert_eq!(new.slot, old.slot);
    assert_eq!(new.slot_project, old.slot_project);
    assert_eq!(new.slot_isolation, old.slot_isolation);
    assert_eq!(
        *fixture.client.slot_commands.lock().unwrap(),
        [(
            new.pane_id.unwrap(),
            "exec preserved-owner-policy".to_owned()
        )]
    );
    assert_eq!(fixture.client.environments.lock().unwrap().len(), 2);
}

/// A Muse lane started in the Eden slot, with the session capture
/// a live lane would have left, then killed (#3195).
fn dead_eden_muse(fixture: &Fixture, eden: &EdenSlot, mode: &str, alias: bool) -> AgentRecord {
    let landing = if alias { &eden.alias } else { &eden.mount };
    start_in_eden_slot(
        fixture,
        eden,
        "worker",
        "muse",
        eden.launch(Some(mode), alias, false),
        landing,
    )
    .unwrap();
    let mut record = fixture.manager().load("worker").unwrap();
    record.session_agent = Some("muse".to_owned());
    record.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&record).unwrap();
    kill_owned(fixture, &record);
    record
}

#[test]
fn an_eden_muse_alias_replays_on_revive_twice() {
    // #3195: the recorded alias, not the mount and not the slot
    // directory, is where every generation works. Reviving twice
    // matters because the first revive writes the record and launch
    // spec the second one has to accept.
    let fixture = Fixture::new();
    let eden = EdenSlot::new(&fixture, "userns");
    let old = dead_eden_muse(&fixture, &eden, "userns", true);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(eden.script.clone());

    // A journal candidate with a different alias or slot directory
    // isn't this lane's generation, however well the rest matches.
    let candidate = |old: &AgentRecord| {
        let mut candidate = old.clone();
        candidate.token = "candidate-generation".to_owned();
        candidate.resume = Some("sess-1".to_owned());
        candidate.native_session = Some(NativeSession::new("muse", "sess-1", "asserted"));
        candidate.arguments = old
            .arguments
            .iter()
            .cloned()
            .chain(["resume".to_owned(), "sess-1".to_owned()])
            .collect();
        candidate
    };
    assert!(manager
        .candidate_policy_matches(&candidate(&old), &old, None)
        .unwrap());
    let mut moved_alias = candidate(&old);
    moved_alias.slot_checkout_alias = Some(eden.mount.display().to_string());
    assert!(!manager
        .candidate_policy_matches(&moved_alias, &old, None)
        .unwrap());
    let mut moved_slot = candidate(&old);
    moved_slot.slot_path = Some(eden.project.display().to_string());
    assert!(!manager
        .candidate_policy_matches(&moved_slot, &old, None)
        .unwrap());
    // The self-referential heal is recognised from the slot
    // directory even though the cwd is the alias outside it.
    let mut self_referential = old.clone();
    self_referential.slot_project = Some(eden.slot_path.display().to_string());
    assert!(manager
        .candidate_policy_matches(&candidate(&old), &self_referential, None)
        .unwrap());

    let call = format!(
        "--project-root {} shell-command s1 --checkout-alias {} --isolation userns --format json",
        eden.project.display(),
        eden.alias.display()
    );
    let mut previous = old;
    for generation in 1..=2 {
        let result = manager.revive("worker", false, None, TIMEOUT).unwrap();
        assert_eq!(result["revived"], true, "generation {generation}: {result}");
        let new = manager.load("worker").unwrap();
        assert_ne!(new.token, previous.token);
        assert_eq!(new.cwd, eden.alias.display().to_string());
        assert_eq!(
            new.slot_path.as_deref(),
            Some(eden.slot_path.display().to_string().as_str())
        );
        assert_eq!(
            new.slot_checkout_alias.as_deref(),
            Some(eden.alias.display().to_string().as_str())
        );
        assert_eq!(new.slot_isolation.as_deref(), Some("userns"));
        let spec = new.launch_spec.as_ref().unwrap();
        assert_eq!(spec["slot_path"], json!(new.slot_path));
        assert_eq!(spec["slot_checkout_alias"], json!(new.slot_checkout_alias));
        assert_eq!(
            new.arguments,
            [
                "--approval-mode=never",
                "--disable-sandbox",
                "resume",
                "sess-1"
            ],
            "generation {generation}"
        );
        // Every generation asked the slot manager for exactly the
        // start's launch, entered the box at the alias, and took
        // Muse's boxed form there.
        assert_eq!(
            eden.shell_calls(),
            vec![call.clone(); generation + 1],
            "generation {generation}"
        );
        let commands = fixture.client.slot_commands.lock().unwrap().clone();
        assert_eq!(commands.len(), generation + 1);
        assert_eq!(
            commands.last().unwrap().1,
            format!(
                "exec wrkslots run s1 --slot-type agent --cwd {} --isolation userns --checkout-alias {}",
                eden.alias.display(),
                eden.alias.display()
            )
        );
        assert!(
            fixture
                .client
                .tab_cwds
                .lock()
                .unwrap()
                .iter()
                .all(|(_, cwd)| *cwd == eden.alias.display().to_string()),
            "no tab landed anywhere but the alias"
        );
        let boxed = fixture.client.boxed_launches.lock().unwrap().clone();
        assert_eq!(boxed.len(), generation + 1);
        assert!(boxed.iter().all(|(_, harness)| harness == "muse"));
        kill_owned(&fixture, &new);
        previous = new;
    }
    assert!(
        eden.calls()
            .iter()
            .any(|call| call.contains("transfer-owner s1")),
        "the slot owner moves to the revived harness: {:?}",
        eden.calls()
    );
}

#[test]
fn revive_heals_an_eden_slot_project_recorded_as_the_slot_itself() {
    // #1140 through #3195's landing: the record names its slot
    // directory as the project while its cwd is the alias, so the
    // heal has to compare against the recorded slot path. Forcing
    // that root would double-nest; the plan retries unforced and
    // still asks for the alias.
    let fixture = Fixture::new();
    let eden = EdenSlot::new(&fixture, "userns");
    let mut old = dead_eden_muse(&fixture, &eden, "userns", true);
    old.slot_project = Some(eden.slot_path.display().to_string());
    old.launch_spec.as_mut().unwrap()["slot_project"] = json!(old.slot_project);
    fixture.manager().save(&old).unwrap();
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(eden.script.clone());
    let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    let calls = eden.shell_calls();
    let last = calls.last().unwrap();
    assert!(
        !last.contains("--project-root"),
        "the heal must not force the recorded root: {last}"
    );
    assert!(
        last.contains(&format!("--checkout-alias {}", eden.alias.display())),
        "{last}"
    );
}

#[test]
fn an_old_eden_record_refuses_revive_with_the_remedy() {
    // #3195: an older record's cwd is the slot directory, so the
    // checkout reads as a changed mapping although nothing moved.
    // The refusal says what happened and how to start the lane
    // again, and a root record gets the root refusal rather than
    // the mapping one.
    for (mode, needle) in [
        ("cgroup", "this record predates #3195"),
        ("root", "root isolation, which can't enter one"),
    ] {
        let fixture = Fixture::new();
        let eden = EdenSlot::new(&fixture, "userns");
        let mut old = dead_eden_muse(&fixture, &eden, "cgroup", false);
        old.cwd = eden.slot_path.display().to_string();
        old.slot_path = None;
        old.slot_checkout_alias = None;
        old.slot_isolation = Some(mode.to_owned());
        if mode == "root" {
            old.adapter = "herdr-relay".to_owned();
        }
        let spec = old.launch_spec.as_mut().unwrap();
        spec["cwd"] = json!(old.cwd);
        spec["slot_path"] = Value::Null;
        spec["slot_checkout_alias"] = Value::Null;
        spec["slot_isolation"] = json!(mode);
        fixture.manager().save(&old).unwrap();
        *fixture.client.reported_cwd.lock().unwrap() = Some(eden.slot_path.display().to_string());
        let mut manager = fixture.manager();
        manager.revive_wrkslots_executable = Some(eden.script.clone());
        let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
        assert_eq!(plan["action"], "blocked", "{mode}: {plan}");
        let reason = plan["reason"].as_str().unwrap_or_default();
        assert!(reason.contains(needle), "{mode}: {reason}");
        assert!(
            reason.contains(
                "stop it with `agentctl stop worker --keep-slot` and start the lane again with --slot s1"
            ),
            "{mode}: a plain stop would remove the slot the remedy reuses: {reason}"
        );
        assert!(
            reason.contains("--resume"),
            "{mode}: the conversation can carry over: {reason}"
        );
        assert_eq!(
            fixture.client.tab_cwds.lock().unwrap().len(),
            1,
            "{mode}: only the original start made a tab"
        );
        assert_eq!(fixture.client.slot_commands.lock().unwrap().len(), 1);
    }
}

#[test]
fn revive_refuses_a_dead_eden_mount_behind_an_empty_alias() {
    // #3195: the recorded cwd is the alias, and it still stands empty
    // on the host after the mount dies, so every check revive used to
    // make -- the cwd directory, the slot mapping, the isolation --
    // passes. The checkout path itself is the only thing that knows.
    let fixture = Fixture::new();
    let eden = EdenSlot::new(&fixture, "userns");
    let old = dead_eden_muse(&fixture, &eden, "userns", true);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(eden.script.clone());
    assert_eq!(
        manager.revive("worker", true, None, TIMEOUT).unwrap()["action"],
        "revive",
        "the lane plans while its mount stands"
    );
    fs::remove_dir_all(&eden.mount).unwrap();
    for mount in ["missing", "a regular file"] {
        let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
        assert_eq!(plan["action"], "blocked", "{mount}: {plan}");
        let reason = plan["reason"].as_str().unwrap_or_default();
        assert!(
            reason.contains(&format!(
                "the Eden checkout is not a directory: {}; its mount is missing or dead",
                eden.mount.display()
            )),
            "{mount}: {reason}"
        );
        if mount == "missing" {
            fs::write(&eden.mount, "not a mount\n").unwrap();
        }
    }
    assert_eq!(manager.load("worker").unwrap().token, old.token);
    assert_eq!(
        fixture.client.tab_cwds.lock().unwrap().len(),
        1,
        "only the original start made a tab"
    );
    assert_eq!(fixture.client.slot_commands.lock().unwrap().len(), 1);
}

#[test]
fn a_record_naming_a_validate_slot_refuses_its_relaunch_by_name() {
    // #3132 slot-type-launch: revive asks shell-command again, so a
    // record an older pairing or a hand wrote meets the same named
    // refusal a start does. The plan and the real revive agree, and
    // the record stands for a coordinator rather than being moved.
    let fixture = Fixture::new();
    let eden = EdenSlot::new(&fixture, "cgroup");
    let old = dead_eden_muse(&fixture, &eden, "cgroup", false);
    eden.make_validate();
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(eden.script.clone());
    let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    // The real revive carries the same refusal as its error.
    let reasons = [
        plan["reason"].as_str().unwrap_or_default().to_owned(),
        manager
            .revive("worker", false, None, TIMEOUT)
            .unwrap_err()
            .to_string(),
    ];
    for reason in &reasons {
        assert!(
            reason.contains("is a validate slot, and agentctl binds lanes to agent slots only")
                && reason.contains(&format!(
                    "wrkslots run s1 --slot-type validate --cwd {} -- COMMAND",
                    eden.mount.display()
                )),
            "{reason}"
        );
    }
    assert_eq!(manager.load("worker").unwrap().token, old.token);
    assert_eq!(
        fixture.client.tab_cwds.lock().unwrap().len(),
        1,
        "only the original start made a tab"
    );
    assert_eq!(fixture.client.slot_commands.lock().unwrap().len(), 1);
}

/// Record `existing_slot` in the fixture root on `old` and its launch spec.
fn record_existing_slot(fixture: &Fixture, old: &mut AgentRecord) {
    old.slot = Some("existing_slot".to_owned());
    old.slot_project = Some(fixture.root.display().to_string());
    old.slot_isolation = Some("userns".to_owned());
    let spec = old.launch_spec.as_mut().unwrap();
    spec["slot"] = json!(old.slot);
    spec["slot_project"] = json!(old.slot_project);
    spec["slot_isolation"] = json!(old.slot_isolation);
    fixture.manager().save(old).unwrap();
}

fn pinned_pid(record: &AgentRecord) -> u64 {
    record
        .harness_identity
        .as_ref()
        .or(record.custom_process_identity.as_ref())
        .expect("pinned harness")
        .pid
}

/// A fake `wrkslots` at the team folder's `bin/wrkslots` (where
/// `project_wrkslots` finds it) answering shell-command, status (generation
/// 3, owner `owner_pid`), and transfer-owner (refused while told to), and
/// logging every call. Returns the executable and its call log.
fn revive_fake_wrkslots(fixture: &Fixture, owner_pid: u64, refuse: bool) -> (PathBuf, PathBuf) {
    let bin_directory = fixture.root.join("bin");
    fs::create_dir_all(&bin_directory).unwrap();
    let bin = bin_directory.join("wrkslots");
    let calls = fixture.root.join("wrkslots-calls");
    let refuse_path = fixture.root.join("owner-refuse");
    if refuse {
        fs::write(&refuse_path, b"").unwrap();
    }
    let status = json!({"active": [{
        "slot": "existing_slot", "generation": 3, "agent": "slot-agent",
        "owner": {"pid": owner_pid}, "owner_state": "live",
    }]})
    .to_string();
    let shell = json!({
        "command": "exec preserved-owner-policy",
        "slot_path": fixture.root, "cwd": fixture.root, "isolation": "userns",
    })
    .to_string();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in\n\
         *transfer-owner*) if [ -e '{}' ]; then echo 'REFUSED: slot existing_slot owner is live' >&2; exit 3; fi; echo transferred; exit 0 ;;\n\
         *status*) printf '%s\\n' '{}'; exit 0 ;;\n\
         *) printf '%s\\n' '{}'; exit 0 ;;\nesac\n",
        calls.display(),
        refuse_path.display(),
        status,
        shell,
    );
    fs::write(&bin, script).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    (bin, calls)
}

#[test]
fn slotted_revive_transfers_the_slot_to_the_new_harness() {
    // #1130 restore-slot-rebind: a standalone revive rebinds like restart does.
    let (fixture, mut old) = recoverable("claude", false);
    record_existing_slot(&fixture, &mut old);
    let (bin, calls) = revive_fake_wrkslots(&fixture, pinned_pid(&old), false);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(bin);
    let result = manager.revive("worker", false, None, TIMEOUT).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(result["slot_owner"], "transferred", "{result}");
    let new = manager.load("worker").unwrap();
    let calls = fs::read_to_string(&calls).unwrap();
    assert!(calls.contains("status --slot existing_slot"), "{calls}");
    assert!(
        calls.contains(&format!(
            "transfer-owner existing_slot --agent slot-agent --owner-pid {} \
             --expected-generation 3",
            pinned_pid(&new)
        )),
        "{calls}"
    );
}

#[test]
fn slotted_revive_reports_owed_when_the_transfer_is_refused() {
    let (fixture, mut old) = recoverable("claude", false);
    record_existing_slot(&fixture, &mut old);
    let (bin, _calls) = revive_fake_wrkslots(&fixture, pinned_pid(&old), true);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(bin);
    let result = manager.revive("worker", false, None, TIMEOUT).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert!(
        result["slot_owner"]["owed"]
            .as_str()
            .is_some_and(|reason| reason.contains("REFUSED")),
        "{result}"
    );
    assert!(manager.load("worker").is_ok(), "the revive still succeeds");
}

#[test]
fn live_slotted_revive_plan_reports_ownership_without_transferring() {
    // A second revive while the harness lives changes nothing: the plan
    // reads the slot owner and reports already-owned, or owed with the
    // rebind remedy, and never calls transfer-owner over a live harness.
    for owner_matches in [true, false] {
        let (fixture, mut old) = recoverable("claude", false);
        record_existing_slot(&fixture, &mut old);
        fixture.client.dead_panes.lock().unwrap().clear();
        fixture.client.started.store(true, Ordering::Relaxed);
        let owner = if owner_matches {
            pinned_pid(&old)
        } else {
            999_999
        };
        let (bin, calls) = revive_fake_wrkslots(&fixture, owner, false);
        let mut manager = fixture.manager();
        manager.revive_wrkslots_executable = Some(bin);
        let before = files(&fixture.root.join("registry"));
        let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
        assert_eq!(plan["action"], "skip", "{plan}");
        if owner_matches {
            assert_eq!(plan["slot_owner"], "already-owned", "{plan}");
        } else {
            assert!(
                plan["slot_owner"]["owed"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("rebind-slot")),
                "{plan}"
            );
        }
        let calls = fs::read_to_string(&calls).unwrap_or_default();
        assert!(calls.contains("status"), "{calls}");
        assert!(!calls.contains("transfer-owner"), "{calls}");
        assert_eq!(files(&fixture.root.join("registry")), before);
    }
}

#[test]
fn revive_without_a_slot_makes_no_wrkslots_calls() {
    let (fixture, old) = recoverable("claude", false);
    let (bin, calls) = revive_fake_wrkslots(&fixture, pinned_pid(&old), false);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(bin);
    let result = manager.revive("worker", false, None, TIMEOUT).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert!(result.get("slot_owner").is_none(), "{result}");
    assert!(
        !calls.exists() || fs::read_to_string(&calls).unwrap().is_empty(),
        "a non-slot revive never consults wrkslots"
    );
}

// --- Native ids captured at start and adopt (#916 muse-native-session-id) -----------------------

/// Pretend the agent's processes hold these files open until the guard drops.
struct PretendHeld;

impl Drop for PretendHeld {
    fn drop(&mut self) {
        crate::subagents::revive::HELD_FILES.with(|cell| *cell.borrow_mut() = None);
    }
}

#[must_use]
fn pretend_held(files: Vec<PathBuf>) -> PretendHeld {
    crate::subagents::revive::HELD_FILES.with(|cell| *cell.borrow_mut() = Some(files));
    PretendHeld
}

/// Pretend the Muse data root lives at `root` until the guard drops (#948).
struct PretendMuseStore;

impl Drop for PretendMuseStore {
    fn drop(&mut self) {
        crate::subagents::revive::MUSE_STORE_ROOT.with(|cell| *cell.borrow_mut() = None);
    }
}

#[must_use]
fn pretend_muse_store(fixture: &Fixture) -> (PathBuf, PretendMuseStore) {
    let root = fixture.root.join("data/muse");
    crate::subagents::revive::MUSE_STORE_ROOT.with(|cell| *cell.borrow_mut() = Some(root.clone()));
    (root, PretendMuseStore)
}

/// A session journal under the store naming `cwd`, as a Muse runtime writes it.
fn fake_muse_journal(root: &Path, id: &str, cwd: &Path) {
    let dir = root.join("sessions/2026/11/06").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("session.jsonl"),
        format!("{{\"cwd\":\"{}\"}}\n", cwd.display()),
    )
    .unwrap();
}

/// What a fake Muse writes when it starts: `<data>/muse/sessions/2026/11/06/<id>/` with the
/// `.session.lock` its runtime holds (`pid=`, `host=`). Returns the lock.
fn fake_muse_session(fixture: &Fixture, id: &str) -> PathBuf {
    fake_muse_session_as(fixture, id, 4242)
}

/// A fake session whose lock names `pid`, as a real runtime's lock
/// names its own process (#1934 D1).
fn fake_muse_session_as(fixture: &Fixture, id: &str, pid: u64) -> PathBuf {
    let dir = fixture.root.join("data/muse/sessions/2026/11/06").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("session.jsonl"), "").unwrap();
    let lock = dir.join(".session.lock");
    fs::write(&lock, format!("pid={pid}\nhost=localhost\n")).unwrap();
    lock
}

/// A fixture whose Herdr reports no native session, as it reports none for Muse or Codex.
fn unreported() -> Fixture {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    fixture
}

fn start_worker(fixture: &Fixture, harness: &str) -> Value {
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: harness.to_owned(),
                harness_args: match harness {
                    "claude" => vec!["--dangerously-skip-permissions".to_owned()],
                    "codex" => vec!["--yolo".to_owned()],
                    _ => vec!["--approval-mode=never".to_owned()],
                },
                ..StartOptions::default()
            },
        )
        .unwrap()
}

/// Stop `worker` (which archives it), then revive it from the archive.
fn stop_and_revive_archived(fixture: &Fixture) -> crate::subagents::Result<Value> {
    let record = fixture.manager().load("worker").unwrap();
    let stopped = fixture.manager().stop("worker").unwrap();
    assert!(stopped["archive"].is_string(), "{stopped}");
    kill_owned(fixture, &record);
    fixture
        .manager()
        .revive_archived("worker", false, None, TIMEOUT)
}

#[test]
fn a_muse_lane_records_the_session_its_runtime_holds_and_revives_from_the_archive_without_a_bind() {
    let fixture = unreported();
    let id = "01a1ab0f-0a3c-73c1-8056-ee5296bc1574";
    let lock = fake_muse_session(&fixture, id);
    // A sub-agent's session the runtime also holds is not the lane's own.
    let sub = fixture
        .root
        .join("data/muse/sessions/2026/11/06")
        .join(id)
        .join("subagent/child/.session.lock");
    fs::create_dir_all(sub.parent().unwrap()).unwrap();
    fs::write(&sub, "pid=4242\n").unwrap();
    let held = pretend_held(vec![lock, sub, fixture.root.join("data/muse/cron.db")]);
    let status = start_worker(&fixture, "muse");
    assert!(status.get("native_session_warning").is_none(), "{status}");
    let record = fixture.manager().load("worker").unwrap();
    let native = record.native_session.clone().expect("captured at start");
    assert_eq!((native.agent.as_str(), native.value.as_str()), ("muse", id));
    assert_eq!(native.source, "observed");
    assert_eq!(
        record.session_value, None,
        "Herdr reported none; nothing claims it did"
    );
    drop(held);

    let revived = stop_and_revive_archived(&fixture).unwrap();
    assert_eq!(revived["revived"], true, "{revived}");
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(new.arguments, ["--approval-mode=never", "resume", id]);
}

#[test]
fn a_second_lane_holding_the_same_session_is_recorded_as_unknown_naming_the_first() {
    // #928, #1934 D1: a lock naming the first lane's runtime pid is
    // the first lane's session, however many lanes' fd walks hold it;
    // the second lane is never given it. (Before D1 the second lane
    // captured it and the duplicate guard left it unknown instead.)
    let fixture = unreported();
    let id = "33333333-3333-3333-3333-333333333333";
    let lock = fake_muse_session(&fixture, id);
    let _held = pretend_held(vec![lock]);
    let first = start_worker(&fixture, "muse");
    assert!(first.get("native_session_warning").is_none(), "{first}");
    fixture
        .manager()
        .start(
            "other",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("other").unwrap();
    assert!(
        record.native_session.is_none(),
        "peer's session was recorded"
    );
    let first = fixture.manager().load("worker").unwrap();
    assert_eq!(first.native_session.as_ref().unwrap().value, id);
}

#[test]
fn a_muse_lane_holding_two_sessions_is_recorded_as_unknown_and_says_so() {
    let fixture = unreported();
    let first = fake_muse_session(&fixture, "11111111-1111-1111-1111-111111111111");
    let second = fake_muse_session(&fixture, "22222222-2222-2222-2222-222222222222");
    let _held = pretend_held(vec![first, second]);
    let status = start_worker(&fixture, "muse");
    let warning = status["native_session_warning"]
        .as_str()
        .unwrap_or_default();
    assert!(warning.contains("2 muse sessions"), "{status}");
    assert!(warning.contains("bind-session worker"), "{warning}");
    let record = fixture.manager().load("worker").unwrap();
    assert!(record.native_session.is_none(), "one of two was guessed");
    let note = &record.extra[crate::subagents::revive::NATIVE_SESSION_UNKNOWN];
    assert_eq!(
        note["candidates"],
        json!([
            "11111111-1111-1111-1111-111111111111",
            "22222222-2222-2222-2222-222222222222"
        ])
    );

    let refused = stop_and_revive_archived(&fixture).unwrap_err().to_string();
    assert!(refused.contains("no native conversation ID"), "{refused}");
    assert!(refused.contains("does not guess"), "{refused}");
}

#[test]
fn a_muse_lane_records_the_session_the_store_names_by_pid_at_start() {
    // #948 condition 3: the fd walk holds nothing (the runtime is not a
    // descendant the walk can see), but the store names the session by
    // the pinned pid, so start records it and restore never discovers.
    let fixture = unreported();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let id = "88888888-8888-8888-8888-888888888888";
    let runtime = store.join("runtime/muse/sessions");
    fs::create_dir_all(&runtime).unwrap();
    fs::write(
        runtime.join(format!("{id}.json")),
        json!({"session_id": id, "process_generation_hint": "pid=4242"}).to_string(),
    )
    .unwrap();
    let _held = pretend_held(Vec::new());
    let status = start_worker(&fixture, "muse");
    assert!(status.get("native_session_missing").is_none(), "{status}");
    let record = fixture.manager().load("worker").unwrap();
    let native = record.native_session.clone().expect("captured at start");
    assert_eq!(native.value, id);
    assert_eq!(native.source, "observed");
}

#[test]
fn a_copied_lock_from_another_host_records_nothing() {
    // #2013: a lock dotsync copied from another host names this
    // lane's pid but a foreign host; it attributes nothing.
    let fixture = unreported();
    let dir = fixture
        .root
        .join("data/muse/sessions/2026/11/06/01a1ab0f-0a3c-73c1-8056-ee5296bc1574");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("session.jsonl"), "").unwrap();
    let lock = dir.join(".session.lock");
    fs::write(&lock, "pid=4242\nhost=otherhost999\n").unwrap();
    let _held = pretend_held(vec![lock]);
    start_worker(&fixture, "muse");
    assert!(fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .is_none());
}

#[test]
fn the_store_report_wins_over_a_held_peer_lock() {
    // #1945: Muse's own report for the pinned pid is preferred over
    // anything the fd walk happens to hold, so a peer lock can never
    // outrank it.
    let fixture = unreported();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let id = "88888888-8888-8888-8888-888888888888";
    let runtime = store.join("runtime/muse/sessions");
    fs::create_dir_all(&runtime).unwrap();
    fs::write(
        runtime.join(format!("{id}.json")),
        json!({"session_id": id, "process_generation_hint": "pid=4242"}).to_string(),
    )
    .unwrap();
    let peer = fake_muse_session_as(&fixture, "99999999-9999-4999-8999-999999999999", 424_242);
    let _held = pretend_held(vec![peer]);
    start_worker(&fixture, "muse");
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.native_session.as_ref().unwrap().value, id);
}

#[test]
fn a_held_path_outside_the_store_tree_attributes_nothing() {
    // #1945: held paths count only inside the store's own sessions
    // tree; a same-shaped path elsewhere is never this lane's session.
    let fixture = unreported();
    let (_store, _store_guard) = pretend_muse_store(&fixture);
    let dir = fixture
        .root
        .join("elsewhere/muse/sessions/2026/11/06/01a1ab0f-0a3c-73c1-8056-ee5296bc1574");
    fs::create_dir_all(&dir).unwrap();
    let lock = dir.join(".session.lock");
    fs::write(&lock, "pid=4242\nhost=localhost\n").unwrap();
    let _held = pretend_held(vec![lock]);
    start_worker(&fixture, "muse");
    assert!(fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .is_none());
}

#[test]
fn doctor_names_a_live_muse_lane_whose_store_match_is_ambiguous() {
    // #948 condition 4: the pre-reboot check. Several store sessions name
    // the lane's cwd, so revive would refuse; doctor says so while the
    // lane can still be bound by hand.
    let fixture = unreported();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    fake_muse_journal(
        &store,
        "99999999-9999-9999-9999-999999999999",
        &fixture.root,
    );
    fake_muse_journal(
        &store,
        "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
        &fixture.root,
    );
    let _held = pretend_held(Vec::new());
    start_worker(&fixture, "muse");
    let report = fixture.manager().doctor(false).unwrap();
    let row = report["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "worker")
        .unwrap_or_else(|| panic!("no doctor row: {report}"));
    let findings: Vec<&str> = row["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding.as_str().unwrap())
        .collect();
    assert!(findings.contains(&"native-session-missing"), "{findings:?}");
    assert!(
        findings.contains(&"native-session-ambiguous"),
        "{findings:?}"
    );
}

#[test]
fn a_muse_lane_with_no_native_id_is_flagged_live_and_revives_through_the_single_store_match() {
    // #948: capture missed this lane entirely, so the record names no
    // session. Status flags it while it lives, and after archival the one
    // store journal naming its cwd is recorded and resumed; none holds.
    let fixture = unreported();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let id = "44444444-4444-4444-4444-444444444444";
    fake_muse_journal(&store, id, &fixture.root);
    let _held = pretend_held(Vec::new());
    let status = start_worker(&fixture, "muse");
    assert_eq!(status["native_session_missing"], json!(true), "{status}");
    let record = fixture.manager().load("worker").unwrap();
    assert!(record.native_session.is_none(), "capture still missed");

    let revived = stop_and_revive_archived(&fixture).unwrap();
    assert_eq!(revived["revived"], true, "{revived}");
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(new.arguments, ["--approval-mode=never", "resume", id]);
    assert_eq!(
        new.native_session
            .as_ref()
            .map(|native| native.value.as_str()),
        Some(id),
        "the store match was recorded"
    );
}

#[test]
fn revive_refuses_zero_and_several_store_matches_with_candidates_listed() {
    // #948: a shared cwd is how a wrong session gets bound, so several
    // store journals naming the record's cwd refuse and name them all.
    let fixture = unreported();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    fake_muse_journal(
        &store,
        "55555555-5555-5555-5555-555555555555",
        &fixture.root,
    );
    fake_muse_journal(
        &store,
        "66666666-6666-6666-6666-666666666666",
        &fixture.root,
    );
    let _held = pretend_held(Vec::new());
    start_worker(&fixture, "muse");
    let refused = stop_and_revive_archived(&fixture).unwrap_err().to_string();
    assert!(refused.contains("no native conversation ID"), "{refused}");
    assert!(
        refused.contains("55555555-5555-5555-5555-555555555555"),
        "{refused}"
    );
    assert!(
        refused.contains("66666666-6666-6666-6666-666666666666"),
        "{refused}"
    );
    assert!(refused.contains("does not guess"), "{refused}");

    // Zero matches keep the plain refusal.
    let fixture = unreported();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    fake_muse_journal(
        &store,
        "77777777-7777-7777-7777-777777777777",
        Path::new("/somewhere/else"),
    );
    let _held = pretend_held(Vec::new());
    start_worker(&fixture, "muse");
    let refused = stop_and_revive_archived(&fixture).unwrap_err().to_string();
    assert!(refused.contains("no native conversation ID"), "{refused}");
    assert!(
        !refused.contains("77777777-7777-7777-7777-777777777777"),
        "{refused}"
    );
}

/// Plant `record` as an archived generation, as `stop` leaves it (#2124).
fn plant_archived(fixture: &Fixture, record: &AgentRecord) {
    let archive = fixture.root.join("registry/archive");
    agent::create_private_directory(&archive, "test agent archive", false, false).unwrap();
    let dir = archive.join(format!("{}-{}", record.name, record.token));
    agent::create_private_directory(&dir, "test archived agent", false, false).unwrap();
    agent::atomic_json(&dir.join("agent.json"), &json!(record)).unwrap();
}

#[test]
fn revive_discovered_session_refuses_when_an_archived_peer_shares_the_cwd() {
    // #2124: the record names no session and the store holds exactly one
    // for its cwd, but an archived seat shares that cwd, so the one found
    // cannot be told apart from the peer's. Revive refuses, naming both.
    let fixture = unreported();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let id = "44444444-4444-4444-4444-444444444444";
    fake_muse_journal(&store, id, &fixture.root);
    let _held = pretend_held(Vec::new());
    start_worker(&fixture, "muse");
    let mut peer = fixture.manager().load("worker").unwrap();
    peer.name = "peer-seat".to_owned();
    peer.token = "peer-token".to_owned();
    peer.lifecycle = "stopped".to_owned();
    plant_archived(&fixture, &peer);

    let refused = stop_and_revive_archived(&fixture).unwrap_err().to_string();
    assert!(refused.contains("\"peer-seat\""), "{refused}");
    assert!(refused.contains("\"worker\""), "{refused}");
    assert!(refused.contains("bind-session worker"), "{refused}");
    assert!(
        fixture.manager().load("worker").is_err()
            || fixture
                .manager()
                .load("worker")
                .unwrap()
                .native_session
                .is_none(),
        "the discovered session was bound despite the refusal"
    );
}

#[test]
fn revive_refuses_a_session_recorded_for_an_archived_codex_peer() {
    // #2124, the consumer case in miniature: two Codex seats, one cwd.
    // The peer is archived holding its session observed; this seat's
    // record was made to name that session, and revive must refuse it
    // naming both seats instead of binding it a second time.
    let (fixture, mut old) = recoverable("codex", true);
    let mut peer = old.clone();
    peer.name = "peer-seat".to_owned();
    peer.token = "peer-token".to_owned();
    peer.lifecycle = "stopped".to_owned();
    peer.native_session = Some(NativeSession::new("codex", "peer-thread", "observed"));
    peer.session_agent = Some("codex".to_owned());
    peer.session_value = Some("peer-thread".to_owned());
    plant_archived(&fixture, &peer);

    old.native_session = None;
    old.launch_spec = None;
    old.session_agent = Some("codex".to_owned());
    old.session_value = Some("peer-thread".to_owned());
    fixture.manager().save(&old).unwrap();
    let refused = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("\"peer-seat\""), "{refused}");
    assert!(refused.contains("\"worker\""), "{refused}");
}

#[test]
fn revive_duplicate_refusal_distinguishes_a_recorded_spec_session_from_a_discovered_one() {
    // #1603 agentctl-orphaned-harness: `observed` is provenance, not
    // evidence that revive discovered the session. A launch spec may
    // record an observed session, so the duplicate refusal must use
    // whether the record names it, while a session found on disk for
    // a record naming none stays discovered.
    let (fixture, mut old) = recoverable("claude", false);
    let recorded = old.effective_native_session().unwrap().value;
    no_sessions(&mut old);
    set_spec_session_source(&mut old, &recorded, "observed");
    fixture.manager().save(&old).unwrap();
    let mut peer = old.clone();
    peer.name = "peer-seat".to_owned();
    peer.token = "peer-token".to_owned();
    peer.lifecycle = "stopped".to_owned();
    plant_archived(&fixture, &peer);
    let refused = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("already registered as \"peer-seat\"; it was recorded for \"worker\""),
        "{refused}"
    );
    assert!(!refused.contains("discovered"), "{refused}");

    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    fixture.manager().save(&old).unwrap();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let discovered = "44444444-4444-4444-8444-444444444444";
    fake_muse_journal(&store, discovered, &fixture.root);
    let elsewhere = fixture.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let mut peer = old.clone();
    peer.name = "peer-seat".to_owned();
    peer.token = "peer-token".to_owned();
    peer.lifecycle = "stopped".to_owned();
    peer.cwd = elsewhere.to_string_lossy().into_owned();
    peer.native_session = Some(NativeSession::new("muse", discovered, "observed"));
    plant_archived(&fixture, &peer);
    let refused = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains(
            "already registered as \"peer-seat\"; it was discovered, not recorded for \"worker\""
        ),
        "{refused}"
    );
}

/// Name `session` only in `record`'s launch spec, building a valid spec
/// when the fixture record has none (#1603 agentctl-orphaned-harness).
fn set_spec_session(record: &mut AgentRecord, session: &str) {
    set_spec_session_source(record, session, "caller");
}

fn set_spec_session_source(record: &mut AgentRecord, session: &str, source: &str) {
    if let Some(spec) = record.launch_spec.as_mut() {
        spec["native_session"] = json!({
            "agent": record.harness, "value": session, "source": source
        });
        return;
    }
    let spec = crate::subagents::launch_spec::build(crate::subagents::launch_spec::SpecFields {
        source: "adopt",
        captured_at: 1.0,
        harness: &record.harness,
        executable: None,
        argv: &[],
        cwd: &record.cwd,
        profile: record.profile.as_deref(),
        environment_names: &record.environment_names,
        slot: record.slot.as_deref(),
        slot_project: record.slot_project.as_deref(),
        slot_isolation: record.slot_isolation.as_deref(),
        slot_path: record.slot_path.as_deref(),
        slot_checkout_alias: record.slot_checkout_alias.as_deref(),
        workspace_label: None,
        native_session: Some((session, source)),
    })
    .unwrap();
    record.launch_spec = Some(spec);
}

/// The #1603 agentctl-orphaned-harness shape: the top-level session and the launch spec's name
/// different conversations, with `session_value` aligned with the top
/// field so the record still loads.
fn disagreeing(record: &mut AgentRecord, top: &str, spec: &str) {
    record.native_session = Some(NativeSession::new(&record.harness.clone(), top, "asserted"));
    record.session_agent = Some(record.harness.clone());
    record.session_value = Some(top.to_owned());
    record.resume = None;
    record.goal_session_id = None;
    set_spec_session(record, spec);
}

#[test]
fn revive_refuses_disagreeing_session_fields_naming_both_ids() {
    // #1603 agentctl-orphaned-harness: neither direction may be chosen silently. Revive proper
    // preferred the spec, other readers the top field, so one shape
    // revived the correct conversation by luck and the reverse shape
    // the wrong one.
    for (top, spec) in [("top-wrong", "spec-correct"), ("top-correct", "spec-wrong")] {
        let (fixture, mut old) = recoverable("claude", false);
        disagreeing(&mut old, top, spec);
        fixture.manager().save(&old).unwrap();
        let plan = fixture
            .manager()
            .revive("worker", true, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "blocked", "{plan}");
        let reason = plan["reason"].as_str().unwrap();
        assert!(reason.contains(top) && reason.contains(spec), "{reason}");
        let refused = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(refused.contains(top) && refused.contains(spec), "{refused}");
        assert!(
            !journal_path(&fixture, &old).exists(),
            "a refused plan left a revive journal"
        );
        assert_eq!(fixture.manager().load("worker").unwrap().token, old.token);
    }
}

/// Clear every recorded session form, so a test names exactly the
/// forms it means to (#1603 agentctl-orphaned-harness).
fn no_sessions(record: &mut AgentRecord) {
    record.native_session = None;
    record.session_agent = None;
    record.session_value = None;
    record.resume = None;
    record.goal_session_id = None;
    record.clear_launch_spec_session();
}

#[test]
fn public_revive_stops_a_wrapper_without_naming_its_session() {
    // #2731: the census names headless.session when a disagreement
    // check reads it. A wrapper this build has no headless adapter
    // for still stops before disagreement, sole or dissenting, and
    // its refusal names the harness rather than any session (#3328:
    // a supported wrapper revives, and its plan names the recorded
    // session on purpose).
    let x = "11111111-1111-1111-1111-111111111111";
    for goal in [None, Some("22222222-2222-2222-2222-222222222222")] {
        let (fixture, mut old) = recoverable("codex", true);
        // Every harness start can launch has an adapter now, so the
        // wrapper this build can't run is a future harness's record.
        old.harness = "a-future-harness".to_owned();
        old.launch_spec = None;
        no_sessions(&mut old);
        old.goal_session_id = goal.map(str::to_owned);
        old.adapter = "harness-wrapper".to_owned();
        old.mode = "headless".to_owned();
        old.backend = "none".to_owned();
        old.extra.insert(
            "headless".to_owned(),
            json!({"schema": "agentctl-headless/v1", "harness": "a-future-harness", "session": x}),
        );
        fixture.manager().save(&old).unwrap();
        let refused = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("has no headless adapter"),
            "goal={goal:?}: {refused}"
        );
        assert!(!refused.contains("headless.session"), "{refused}");
        assert!(!refused.contains(x), "{refused}");
        assert!(!journal_path(&fixture, &old).exists(), "goal={goal:?}");
        assert_eq!(fixture.manager().load("worker").unwrap().token, old.token);
    }
}

#[test]
fn revive_refuses_a_top_absent_session_the_launch_spec_contradicts() {
    // #1603 agentctl-orphaned-harness: with no top-level native
    // session, revive took the spec's id over every other form the
    // record names, silently. Each form alone must refuse, naming
    // the field and both ids; so must two forms with no spec session
    // at all, and a three-way disagreement names all three.
    for (field, value) in [
        ("session_value", "session-a"),
        ("resume", "resume-a"),
        ("goal_session_id", "goal-a"),
    ] {
        let (fixture, mut old) = recoverable("claude", false);
        no_sessions(&mut old);
        match field {
            "session_value" => {
                old.session_agent = Some(old.harness.clone());
                old.session_value = Some(value.to_owned());
            }
            "resume" => old.resume = Some(value.to_owned()),
            _ => old.goal_session_id = Some(value.to_owned()),
        }
        set_spec_session(&mut old, "spec-b");
        fixture.manager().save(&old).unwrap();
        let plan = fixture
            .manager()
            .revive("worker", true, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "blocked", "{field}: {plan}");
        let reason = plan["reason"].as_str().unwrap();
        assert!(
            reason.contains(field) && reason.contains(value) && reason.contains("spec-b"),
            "{field}: {reason}"
        );
        let refused = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains(value) && refused.contains("spec-b"),
            "{field}: {refused}"
        );
        assert!(
            !journal_path(&fixture, &old).exists(),
            "{field}: a refused plan left a revive journal"
        );
        assert_eq!(fixture.manager().load("worker").unwrap().token, old.token);
    }
    for spec in [None, Some("spec-b")] {
        let (fixture, mut old) = recoverable("claude", false);
        no_sessions(&mut old);
        old.session_agent = Some(old.harness.clone());
        old.session_value = Some("session-a".to_owned());
        old.resume = Some("resume-c".to_owned());
        if let Some(spec) = spec {
            set_spec_session(&mut old, spec);
        }
        fixture.manager().save(&old).unwrap();
        let refused = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_err()
            .to_string();
        for id in ["session-a", "resume-c"].into_iter().chain(spec) {
            assert!(refused.contains(id), "spec={spec:?}: {refused}");
        }
        assert!(!journal_path(&fixture, &old).exists(), "spec={spec:?}");
    }
}

#[test]
fn restart_refuses_a_top_absent_disagreement_before_exit() {
    // #1603 agentctl-orphaned-harness: restart read the spec's id as
    // the recorded one and its revive preflight saw no top-level
    // field to contradict it, so it exited the harness and revived
    // the spec's conversation over `session_value`. The plain path
    // and the profile refresh, which rebuilds the spec around that
    // same id before planning, must both refuse first.
    let (fixture, mut old) = live_muse_worker();
    no_sessions(&mut old);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("session-a".to_owned());
    set_spec_session(&mut old, "spec-b");
    fixture.manager().save(&old).unwrap();
    let refused = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("session-a") && refused.contains("spec-b"),
        "{refused}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not touch the harness"
    );
    assert!(
        !fixture
            .root
            .join(format!("registry/.restarts/{}.json", old.token))
            .exists(),
        "a refused restart left a restart journal"
    );
    assert_eq!(fixture.manager().load("worker").unwrap().token, old.token);

    let (fixture, mut old, _path) = profile_fixture();
    no_sessions(&mut old);
    old.session_agent = Some("claude".to_owned());
    old.session_value = Some("session-a".to_owned());
    set_spec_session(&mut old, "spec-b");
    fixture.manager().save(&old).unwrap();
    let refused = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(30),
            TIMEOUT,
            false,
            true,
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("session-a") && refused.contains("spec-b"),
        "a profile refresh laundered the disagreement: {refused}"
    );
    assert_eq!(fixture.manager().load("worker").unwrap(), old);
}

#[test]
fn restart_with_resume_refuses_a_top_absent_disagreement_before_ending_anything() {
    // #1603 agentctl-orphaned-harness: the same-pane recovery
    // restart plans no revive and preferred `session_value`, the
    // opposite id from revive's spec, so it needs the refusal of
    // its own, before it ends the harness.
    let (fixture, mut old) = recoverable("claude", false);
    no_sessions(&mut old);
    old.session_agent = Some("claude".to_owned());
    old.session_value = Some("session-a".to_owned());
    set_spec_session(&mut old, "spec-b");
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    assert!(
        old.harness_anchor().is_some(),
        "the fixture must reach the relaunch this refuses"
    );
    let refused = fixture
        .manager()
        .restart_with_resume("worker")
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("session-a") && refused.contains("spec-b"),
        "{refused}"
    );
    assert!(
        fixture.client.ended.lock().unwrap().is_empty(),
        "a refused same-pane restart must not end the harness"
    );
    assert_eq!(fixture.manager().load("worker").unwrap().token, old.token);
}

/// A live Muse worker whose `sess-old` conversation `bind-session`
/// asserted (so `goal_session_id` names it too), whose pane now runs
/// the recorded argv resumed on `sess-new` (#1603
/// agentctl-orphaned-harness).
fn bound_muse_resumed_elsewhere() -> Fixture {
    let (fixture, old) = recoverable("muse", false);
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    fixture
        .manager()
        .bind_session("worker", "sess-old", None)
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.goal_session_id.as_deref(), Some("sess-old"));
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .remove(&pane);
    let mut fresh = vec!["/usr/local/bin/muse".to_owned()];
    fresh.extend(record.arguments.iter().cloned());
    fresh.extend(["resume".to_owned(), "sess-new".to_owned()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, fresh);
    fixture
}

/// The authorised new-conversation rebind of
/// [`bound_muse_resumed_elsewhere`], with the process it pinned live
/// in the pane as the fake's custom process.
fn rebind_to_sess_new(fixture: &Fixture) -> AgentRecord {
    fixture
        .manager()
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    fixture.client.custom_processes.lock().unwrap().insert(
        record.pane_id.clone().unwrap(),
        record.custom_process_identity.clone().unwrap(),
    );
    record
}

#[test]
fn an_authorised_rebind_of_a_bound_session_restarts() {
    // #1603 agentctl-orphaned-harness: `bind-session` wrote the old
    // id into `goal_session_id` too, and the new-conversation rebind
    // left it there, so the disagreement refusal made an authorised
    // rebind unrestartable. The rebind is the
    // operator's word on the current conversation, so a recorded
    // goal session follows it, as a recorded resume already did.
    let fixture = bound_muse_resumed_elsewhere();
    let record = rebind_to_sess_new(&fixture);
    assert_eq!(record.goal_session_id.as_deref(), Some("sess-new"));
    assert_eq!(record.session_disagreement(), None);
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["session"], "sess-new", "{result}");
}

#[test]
fn a_stale_goal_session_refuses_until_the_rebind_is_repeated() {
    // #1603 agentctl-orphaned-harness, the stale-record decision: a
    // record an earlier build rebound without moving
    // `goal_session_id` is not healed by choosing the other fields
    // over it. That shape is also a genuine disagreement -- an
    // operator-bound goal session against primaries nothing proves
    // authorised -- and `goal_session_id` is the live typing pin as
    // well as a binding, so it keeps its veto. Repeating the
    // authorised rebind is the live repair, as it is for a queue
    // binding an earlier rebind left behind (#1020).
    let fixture = bound_muse_resumed_elsewhere();
    let mut record = rebind_to_sess_new(&fixture);
    record.goal_session_id = Some("sess-old".to_owned());
    fixture.manager().save(&record).unwrap();
    let refused = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("goal_session_id")
            && refused.contains("sess-old")
            && refused.contains("sess-new"),
        "{refused}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not touch the harness"
    );
    let repaired = rebind_to_sess_new(&fixture);
    assert_eq!(repaired.goal_session_id.as_deref(), Some("sess-new"));
    assert_eq!(repaired.session_disagreement(), None);
}

#[test]
fn automatic_capture_never_writes_over_any_recorded_selector() {
    // #1603 agentctl-orphaned-harness: a record naming its
    // conversation in any one form alone -- a spec-only anchor, a
    // resume-only or goal-only older record, the flat observed field,
    // or the top field -- is never given a different native session
    // by the pane's report or by the files its process holds. The
    // recorded id itself still captures.
    let (fixture, mut base) = recoverable("muse", false);
    no_sessions(&mut base);
    let mut info = fixture
        .client
        .pane_info(base.pane_id.as_ref().unwrap())
        .unwrap();
    info.session_agent = Some("muse".to_owned());
    info.session_value = Some("sess-new".to_owned());
    let id = "33333333-3333-4333-8333-333333333333";
    let pid = base.custom_process_identity.as_ref().unwrap().pid;
    let lock = fake_muse_session_as(&fixture, id, pid);
    let _held = pretend_held(vec![lock]);
    for field in [
        "native_session",
        "session_value",
        "resume",
        "goal_session_id",
        "launch_spec.native_session",
    ] {
        let mut record = base.clone();
        let name = |record: &mut AgentRecord, value: &str| match field {
            "native_session" => {
                record.native_session = Some(NativeSession::new("muse", value, "asserted"))
            }
            "session_value" => {
                record.session_agent = Some("muse".to_owned());
                record.session_value = Some(value.to_owned());
            }
            "resume" => record.resume = Some(value.to_owned()),
            "goal_session_id" => record.goal_session_id = Some(value.to_owned()),
            _ => set_spec_session(record, value),
        };
        name(&mut record, "sess-old");
        assert!(
            record.capture_native_session(&info).is_err(),
            "{field}: a pane report was recorded over it"
        );
        assert_eq!(
            crate::subagents::revive::capture_held_session(&mut record),
            None
        );
        assert_eq!(
            record
                .native_session
                .as_ref()
                .map(|native| native.value.as_str()),
            (field == "native_session").then_some("sess-old"),
            "{field}: a held session was recorded over it"
        );
        // The recorded id itself is no contradiction.
        no_sessions(&mut record);
        name(&mut record, id);
        assert_eq!(
            crate::subagents::revive::capture_held_session(&mut record),
            None
        );
        assert_eq!(record.native_session.as_ref().unwrap().value, id, "{field}");
    }
}

#[test]
fn a_goal_only_record_is_neither_auto_freshed_nor_restarted_new() {
    // #1603 agentctl-orphaned-harness: `goal_session_id` is veto-only,
    // so a record naming nothing else has no session a revive may
    // discover or invent and no session a same-pane restart may
    // resume. Neither path may clear the pin by choosing another
    // conversation; only an explicit fresh mark may.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    old.launch_spec = None;
    old.goal_session_id = Some("sess-old".to_owned());
    fixture.manager().save(&old).unwrap();
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"].as_str().unwrap().contains("goal_session_id"),
        "{plan}"
    );
    assert!(!journal_path(&fixture, &old).exists());

    let (fixture, mut old) = recoverable("claude", false);
    no_sessions(&mut old);
    old.goal_session_id = Some("sess-old".to_owned());
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    let refused = fixture
        .manager()
        .restart_with_resume("worker")
        .unwrap_err()
        .to_string();
    assert!(refused.contains("goal_session_id"), "{refused}");
    assert!(
        fixture.client.ended.lock().unwrap().is_empty(),
        "a refused same-pane restart must not end the harness"
    );
}

#[test]
fn a_goal_only_record_does_not_revive_a_discovered_session() {
    // #1603 agentctl-orphaned-harness: a sole goal pin disagrees with
    // nothing on the record, so the disagreement refusal cannot see
    // it. The one session discovery finds for the cwd is still not
    // the pinned conversation, and the plan must refuse it rather
    // than clear the pin by reviving it.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    old.goal_session_id = Some("sess-old".to_owned());
    fixture.manager().save(&old).unwrap();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let discovered = "44444444-4444-4444-8444-444444444444";
    fake_muse_journal(&store, discovered, &fixture.root);
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    let reason = plan["reason"].as_str().unwrap();
    assert!(
        reason.contains("goal_session_id")
            && reason.contains("sess-old")
            && reason.contains(discovered),
        "{reason}"
    );
    assert!(!journal_path(&fixture, &old).exists());
    assert_eq!(fixture.manager().load("worker").unwrap(), old);
}

#[test]
fn a_goal_only_revive_keeps_its_planned_session_when_a_neighbour_appears() {
    // #1603 agentctl-orphaned-harness: the plan already pinned the
    // one discovery agreeing with the goal, but candidate checking
    // discovered the cwd again. A neighbour appearing at launch made
    // that several and stranded the journal; the candidate is the pin.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    let goal = "44444444-4444-4444-8444-444444444444";
    old.goal_session_id = Some(goal.to_owned());
    fixture.manager().save(&old).unwrap();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    fake_muse_journal(&store, goal, &fixture.root);
    let neighbour = "55555555-5555-4555-8555-555555555555";
    let neighbour_store = store.clone();
    let neighbour_root = fixture.root.clone();
    let candidate = fixture
        .root
        .join("registry/.revives")
        .join(&old.token)
        .join("new/agent.json");
    *fixture.client.on_read.lock().unwrap() = Some(Box::new(move || {
        if candidate.exists() {
            fake_muse_journal(&neighbour_store, neighbour, &neighbour_root);
        }
    }));
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert!(
        store
            .join("sessions/2026/11/06")
            .join(neighbour)
            .join("session.jsonl")
            .exists(),
        "the launch hook never added the neighbour"
    );
    assert_eq!(result["revived"], true, "{result}");
    let revived = fixture.manager().load("worker").unwrap();
    assert_eq!(revived.resume.as_deref(), Some(goal));
    assert_eq!(revived.native_session.unwrap().value, goal);
}

#[test]
fn restart_refuses_before_exit_when_revive_would_choose_another_session() {
    // #1603 agentctl-orphaned-harness: the running argv names a
    // conversation no selector records, and the revive preflight
    // would auto-fresh a Muse record with no spec. Restart must
    // compare that plan with the running session before the exit,
    // not exit one conversation and revive another.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    old.launch_spec = None;
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    let pid = old.custom_process_identity.as_ref().unwrap().pid;
    fixture.client.command_lines.lock().unwrap().insert(
        pid,
        vec![
            "/usr/local/bin/muse".to_owned(),
            "--approval-mode=never".to_owned(),
            "resume".to_owned(),
            "sess-running".to_owned(),
        ],
    );
    let refused = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("sess-running"), "{refused}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("/exit")),
        "a refused restart must not touch the harness"
    );
    assert_eq!(fixture.manager().load("worker").unwrap(), old);
}

#[test]
fn restart_pins_a_derived_only_session_through_the_exit() {
    // #1603 agentctl-orphaned-harness: agreeing with the preflight
    // plan is not enough while the idle wait can add a neighbour
    // session to the cwd. Revive then discovered several, auto-freshed
    // a Muse record with no spec, and stranded its journal in
    // verification. The planned session itself is what resumes, and
    // the candidate is its durable pin afterwards.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    old.launch_spec = None;
    fixture.manager().save(&old).unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    let running = "44444444-4444-4444-8444-444444444444";
    let pid = old.custom_process_identity.as_ref().unwrap().pid;
    fixture.client.command_lines.lock().unwrap().insert(
        pid,
        vec![
            "/usr/local/bin/muse".to_owned(),
            "--approval-mode=never".to_owned(),
            "resume".to_owned(),
            running.to_owned(),
        ],
    );
    let (store, _store_guard) = pretend_muse_store(&fixture);
    fake_muse_journal(&store, running, &fixture.root);
    let neighbour_store = store.clone();
    let neighbour_root = fixture.root.clone();
    *fixture.client.on_run.lock().unwrap() = Some(Box::new(move |text| {
        if text == "/exit" {
            fake_muse_journal(
                &neighbour_store,
                "55555555-5555-4555-8555-555555555555",
                &neighbour_root,
            );
        }
    }));
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["session"], running, "{result}");
    let restarted = fixture.manager().load("worker").unwrap();
    assert_eq!(restarted.resume.as_deref(), Some(running));
    assert_eq!(restarted.native_session.unwrap().value, running);
    assert_eq!(
        &restarted.arguments[restarted.arguments.len() - 2..],
        ["resume", running]
    );
}

#[test]
fn a_fresh_revive_resumes_neither_disagreeing_session() {
    // #1603 agentctl-orphaned-harness: an explicit fresh revive chooses neither recorded id, so
    // the disagreement does not strand the record.
    let (fixture, mut old) = recoverable("claude", false);
    disagreeing(&mut old, "top-wrong", "spec-correct");
    fixture.manager().save(&old).unwrap();
    let fresh = fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(new.native_session.unwrap().value, fresh);
    assert_ne!(fresh, "top-wrong");
    assert_ne!(fresh, "spec-correct");
}

#[test]
fn an_orphan_stale_session_neither_becomes_nor_vetoes_the_conversation() {
    // #1603 agentctl-orphaned-harness: the recorded pane's snapshot
    // agrees its stale report with the record's conversation, but an
    // orphan candidate (#2882) is classified by label, directory and
    // idle shell alone. Its session report is unvalidated, so it may
    // not supply a conversation the record names none of, nor veto
    // the one the record names.
    let (fixture, mut old) = recoverable("claude", false);
    no_sessions(&mut old);
    fixture.manager().save(&old).unwrap();
    orphan_candidate(&fixture, &old, "orphan", "orphan-tab");
    fixture.client.session_only_panes.lock().unwrap().insert(
        "orphan".to_owned(),
        ("claude".to_owned(), "orphan-stale".to_owned()),
    );
    let info = fixture.client.pane_info("orphan").unwrap();
    assert_eq!(info.agent, None);
    assert_eq!(info.session_value.as_deref(), Some("orphan-stale"));
    let _procs = super::pretend_processes(Vec::new());
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .unwrap()
            .contains("no native conversation"),
        "{plan}"
    );
    assert_eq!(plan["native_session"], serde_json::Value::Null, "{plan}");
    assert!(!journal_path(&fixture, &old).exists());

    let (fixture, old) = recoverable("claude", false);
    let recorded = old.effective_native_session().unwrap().value;
    orphan_candidate(&fixture, &old, "orphan", "orphan-tab");
    fixture.client.session_only_panes.lock().unwrap().insert(
        "orphan".to_owned(),
        ("claude".to_owned(), "orphan-stale".to_owned()),
    );
    let _procs = super::pretend_processes(Vec::new());
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let revived = fixture.manager().load("worker").unwrap();
    assert_eq!(revived.native_session.unwrap().value, recorded);
    assert_eq!(revived.resume.as_deref(), Some(recorded.as_str()));
}

#[test]
fn a_fresh_revive_reproves_the_stale_report_not_the_fresh_session() {
    // #1603 agentctl-orphaned-harness: the record names no session,
    // so its recorded pane's stale report was agreed with the one
    // discovery, and a fresh mark then chose another conversation.
    // Re-proving the presentation before launch with the fresh id as
    // the pin made the snapshot compare the report with that id and
    // refuse its own proof; the proved report is the pin. Muse mints
    // its own conversation (#3090 agentctl-harness-switch-in-place),
    // so the fresh mark is only the attempt's identity: when the new
    // pane reports and holds nothing, no selector may carry the marker
    // or the stale report it replaced.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    old.pane_reported_by_agentctl = true;
    fixture.manager().save(&old).unwrap();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let stale = "44444444-4444-4444-8444-444444444444";
    fake_muse_journal(&store, stale, &fixture.root);
    fixture
        .client
        .stale_reported_panes
        .lock()
        .unwrap()
        .insert(old.pane_id.clone().unwrap());
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("muse".to_owned()), Some(stale.to_owned())));
    assert_eq!(
        fixture
            .client
            .pane_info(old.pane_id.as_ref().unwrap())
            .unwrap()
            .session_value
            .as_deref(),
        Some(stale)
    );
    let fresh = fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    assert_ne!(fresh, stale);
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let revived = fixture.manager().load("worker").unwrap();
    assert!(revived.native_session.is_none(), "{revived:?}");
    assert!(revived.resume.is_none());
    let selectors = [
        revived.resume.as_deref(),
        revived.native_session.as_ref().map(|n| n.value.as_str()),
        revived.session_value.as_deref(),
        revived.goal_session_id.as_deref(),
        revived
            .launch_spec
            .as_ref()
            .and_then(|spec| spec["native_session"]["value"].as_str()),
    ];
    assert!(
        selectors
            .iter()
            .all(|value| *value != Some(fresh.as_str()) && *value != Some(stale)),
        "marker {fresh} or stale {stale} in {selectors:?}"
    );
}

#[test]
fn a_pending_revive_plan_keeps_the_candidate_session_when_a_neighbour_appears() {
    // #1603 agentctl-orphaned-harness: the plan document discovered
    // the cwd again, so a neighbour appearing after the candidate
    // launched made a recover plan name no session. The candidate
    // is the pin, as it is for verification.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    fixture.manager().save(&old).unwrap();
    let (store, _store_guard) = pretend_muse_store(&fixture);
    let discovered = "44444444-4444-4444-8444-444444444444";
    fake_muse_journal(&store, discovered, &fixture.root);
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert_eq!(plan["native_session"]["value"], discovered, "{plan}");
    assert_eq!(plan["native_session"]["source"], "observed", "{plan}");
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    fake_muse_journal(
        &store,
        "55555555-5555-4555-8555-555555555555",
        &fixture.root,
    );
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "recover", "{plan}");
    assert_eq!(plan["native_session"]["value"], discovered, "{plan}");
    // The candidate's structured pin, not the discovery that chose
    // it or a source inferred from the sessionless old record.
    assert_eq!(plan["native_session"]["source"], "asserted", "{plan}");
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(
        fixture.manager().load("worker").unwrap().resume.as_deref(),
        Some(discovered)
    );
}

#[test]
fn a_revive_dry_run_keeps_the_chosen_session_provenance() {
    // #1603 agentctl-orphaned-harness: the structured session the
    // launch plan chose carries its own source, but the plan called
    // every spec selector asserted while an unpinned row kept a
    // spec-observed session observed. The pin reuses that fallback,
    // as in the Python edition: caller and argv spec sources are
    // asserted, and a reported session or resume naming the spec's
    // conversation keeps the fallback's provenance.
    for (shape, source) in [
        ("session-only", "observed"),
        ("resume-only", "asserted"),
        ("spec-observed", "observed"),
        ("spec-caller", "asserted"),
        ("spec-argv", "asserted"),
        ("session-spec-caller", "observed"),
        ("resume-spec-observed", "asserted"),
    ] {
        let (fixture, mut old) = recoverable("claude", false);
        let recorded = old.effective_native_session().unwrap().value;
        no_sessions(&mut old);
        match shape {
            "session-only" | "session-spec-caller" => {
                old.session_agent = Some(old.harness.clone());
                old.session_value = Some(recorded.clone());
                if shape == "session-spec-caller" {
                    set_spec_session_source(&mut old, &recorded, "caller");
                }
            }
            "resume-only" | "resume-spec-observed" => {
                old.resume = Some(recorded.clone());
                if shape == "resume-spec-observed" {
                    set_spec_session_source(&mut old, &recorded, "observed");
                }
            }
            spec => {
                set_spec_session_source(&mut old, &recorded, spec.strip_prefix("spec-").unwrap())
            }
        }
        fixture.manager().save(&old).unwrap();
        let plan = fixture
            .manager()
            .revive("worker", true, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "revive", "{shape}: {plan}");
        assert_eq!(plan["native_session"]["value"], recorded, "{shape}: {plan}");
        assert_eq!(plan["native_session"]["source"], source, "{shape}: {plan}");
        assert!(!journal_path(&fixture, &old).exists(), "{shape}");
    }
}

#[test]
fn a_revive_dry_run_keeps_an_observed_top_session_beside_a_spec() {
    // #1603 agentctl-orphaned-harness: the launch plan called a
    // spec's conversation asserted even when the top field had
    // observed that same conversation, and a profile refresh first
    // copied the top field into a null spec session as asserted. A
    // spec or its refresh changes the launch policy, not that
    // provenance, as in the Python edition.
    for shape in ["spec", "profile-spec", "profile-spec-null"] {
        let (fixture, mut old, path) = if shape == "spec" {
            let (fixture, old) = recoverable("claude", false);
            (fixture, old, None)
        } else {
            let (fixture, old, path) = profile_fixture();
            edit_profile(&path);
            (fixture, old, Some(path))
        };
        let recorded = old.effective_native_session().unwrap().value;
        old.native_session = Some(NativeSession::new(
            &old.harness.clone(),
            &recorded,
            "observed",
        ));
        old.session_agent = None;
        old.session_value = None;
        old.resume = None;
        old.goal_session_id = None;
        if shape == "profile-spec-null" {
            old.clear_launch_spec_session();
        } else {
            set_spec_session(&mut old, &recorded);
        }
        fixture.manager().save(&old).unwrap();
        let expected = json!({
            "schema": "agentctl-native-session/v1", "agent": "claude",
            "value": recorded, "source": "observed"
        });
        let plan = fixture
            .manager()
            .revive("worker", true, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "revive", "{shape}: {plan}");
        assert_eq!(plan["native_session"], expected, "{shape}: {plan}");
        if path.is_some() {
            assert!(!plan["profile_refresh"].is_null(), "{shape}: {plan}");
            // The durable refresh keeps the spec copy's own source,
            // and a copy it synthesizes from the top field keeps the
            // top field's, so the plan after it is unchanged.
            fixture.manager().refresh_profile("worker").unwrap();
            let saved = fixture.manager().load("worker").unwrap();
            assert_eq!(
                saved.launch_spec.as_ref().unwrap()["native_session"]["source"],
                if shape == "profile-spec-null" {
                    "observed"
                } else {
                    "caller"
                },
                "{shape}"
            );
            let plan = fixture
                .manager()
                .revive("worker", true, Some(&old.token), TIMEOUT)
                .unwrap();
            assert_eq!(plan["action"], "revive", "{shape}: {plan}");
            assert_eq!(plan["native_session"], expected, "{shape}: {plan}");
        }
    }
}

#[test]
fn unpinned_revive_rows_name_the_recorded_session() {
    // #1603 agentctl-orphaned-harness: a blocked or skipped row has
    // no launch-plan pin, so it names the record's reported session,
    // resume or launch spec, as in the Python edition. The spec's
    // caller and argv sources are asserted in the top field's
    // vocabulary, not invalid sessions the fallback dropped; a
    // veto-only goal, a flat-field contradiction and an incomplete
    // provider name none, and no row discovers a session alone.
    for (shape, source) in [
        ("session-only", Some("observed")),
        ("resume-only", Some("asserted")),
        ("spec-observed", Some("observed")),
        ("spec-caller", Some("asserted")),
        ("spec-argv", Some("asserted")),
        ("goal-only", None),
        ("session-vs-resume", None),
        ("incomplete-provider", None),
    ] {
        let (fixture, mut old) = recoverable("claude", false);
        let recorded = old.effective_native_session().unwrap().value;
        no_sessions(&mut old);
        match shape {
            "session-only" | "session-vs-resume" => {
                old.session_agent = Some(old.harness.clone());
                old.session_value = Some(recorded.clone());
                if shape == "session-vs-resume" {
                    old.resume = Some("other-session".to_owned());
                }
            }
            "resume-only" => old.resume = Some(recorded.clone()),
            "goal-only" => old.goal_session_id = Some(recorded.clone()),
            "incomplete-provider" => {
                old.session_agent = Some(old.harness.clone());
                old.resume = Some(recorded.clone());
            }
            spec => {
                set_spec_session_source(&mut old, &recorded, spec.strip_prefix("spec-").unwrap())
            }
        }
        old.harness_identity = None;
        old.anchor_rule = None;
        fixture.manager().save(&old).unwrap();
        let expected = source.map_or(Value::Null, |source| {
            json!({
                "schema": "agentctl-native-session/v1", "agent": old.harness,
                "value": recorded, "source": source
            })
        });
        let blocked = fixture
            .manager()
            .revive("worker", true, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(blocked["action"], "blocked", "{shape}: {blocked}");
        assert_eq!(blocked["native_session"], expected, "{shape}: {blocked}");
        old.lifecycle = "stopped".to_owned();
        fixture.manager().save(&old).unwrap();
        let skipped = fixture
            .manager()
            .revive("worker", true, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(skipped["action"], "skip", "{shape}: {skipped}");
        assert_eq!(skipped["native_session"], expected, "{shape}: {skipped}");
    }
}

#[test]
fn fresh_revive_dry_runs_name_the_fresh_session_not_the_recorded_one() {
    // #1603 agentctl-orphaned-harness: the launch was already correct,
    // but the revive and recover rows preferred the recorded conversation over
    // the durable fresh mark, the candidate it launched, and the mark
    // an abandoned candidate leaves for the relaunch.
    let (fixture, mut old) = recoverable("claude", false);
    disagreeing(&mut old, "top-wrong", "spec-correct");
    fixture.manager().save(&old).unwrap();
    let fresh = fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert_eq!(plan["native_session"]["value"], fresh, "{plan}");
    assert!(!journal_path(&fixture, &old).exists());

    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "recover", "{plan}");
    assert_eq!(plan["native_session"]["value"], fresh, "{plan}");

    let (_, candidate, _) =
        super::super::revive::read_record_at(&stage_path(&fixture, &old), "worker").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(candidate.pane_id.unwrap());
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert!(
        plan["reason"].as_str().unwrap().contains("abandoned"),
        "{plan}"
    );
    assert_eq!(plan["native_session"]["value"], fresh, "{plan}");
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(
        fixture
            .manager()
            .load("worker")
            .unwrap()
            .native_session
            .unwrap()
            .value,
        fresh
    );

    // The other abandoned row: an unproven candidate whose launch
    // failed in a pane this revive opened.
    let (fixture, mut old) = recoverable("claude", false);
    disagreeing(&mut old, "top-wrong", "spec-correct");
    fixture.manager().save(&old).unwrap();
    let fresh = fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    fixture
        .client
        .fail_start_once
        .store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    fixture
        .client
        .custom_at_idle_shell
        .store(false, Ordering::Relaxed);
    let plan = fixture
        .manager()
        .revive("worker", true, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert!(
        plan["reason"].as_str().unwrap().contains("launch failed"),
        "{plan}"
    );
    assert_eq!(plan["native_session"]["value"], fresh, "{plan}");
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(
        fixture
            .manager()
            .load("worker")
            .unwrap()
            .native_session
            .unwrap()
            .value,
        fresh
    );
}

#[test]
fn an_auto_fresh_revive_dry_run_names_no_ephemeral_session() {
    // #1603 agentctl-orphaned-harness: a Muse record naming no
    // conversation gets a new id from each launch plan, so the id a
    // dry run minted is not the one a real revive would use. An
    // explicit fresh mark or a launched candidate is durable and is
    // named; this ephemeral id is not.
    let (fixture, mut old) = recoverable("muse", false);
    no_sessions(&mut old);
    old.launch_spec = None;
    fixture.manager().save(&old).unwrap();
    let (_store, _store_guard) = pretend_muse_store(&fixture);
    for _ in 0..2 {
        let plan = fixture
            .manager()
            .revive("worker", true, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(plan["action"], "revive", "{plan}");
        assert_eq!(plan["native_session"], serde_json::Value::Null, "{plan}");
    }
    assert!(!journal_path(&fixture, &old).exists());
    assert_eq!(fixture.manager().load("worker").unwrap(), old);
}

#[test]
fn revive_archived_refuses_disagreeing_sessions_before_the_rename() {
    // #1603 agentctl-orphaned-harness: the archived record is checked where it sits, so a refusal
    // leaves it archived instead of restored and marked running.
    let (fixture, mut old) = recoverable("claude", false);
    disagreeing(&mut old, "top-wrong", "spec-correct");
    old.lifecycle = "stopped".to_owned();
    plant_archived(&fixture, &old);
    fs::remove_dir_all(fixture.root.join("registry/agents/worker")).unwrap();
    for dry_run in [true, false] {
        let refused = fixture
            .manager()
            .revive_archived("worker", dry_run, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("top-wrong") && refused.contains("spec-correct"),
            "{refused}"
        );
        assert!(
            fixture
                .root
                .join(format!("registry/archive/worker-{}", old.token))
                .exists(),
            "the archive was renamed despite the refusal"
        );
        assert!(!fixture.root.join("registry/agents/worker").exists());
    }
}

#[test]
fn revive_refuses_a_session_a_peer_names_only_in_its_launch_spec() {
    // #1603 agentctl-orphaned-harness: spec-only ownership was the hole
    // in the #2124 agentctl-native-session-cross-binding owner scan, live and archived alike.
    for archived in [false, true] {
        let (fixture, mut old) = recoverable("codex", true);
        let mut peer = old.clone();
        peer.name = "peer-seat".to_owned();
        peer.token = "peer-token".to_owned();
        peer.lifecycle = if archived { "stopped" } else { "running" }.to_owned();
        peer.pane_id = Some("peer-pane".to_owned());
        peer.tab_id = Some("peer-tab".to_owned());
        peer.terminal_id = Some("peer-terminal".to_owned());
        peer.native_session = None;
        peer.session_agent = None;
        peer.session_value = None;
        peer.resume = None;
        peer.goal_session_id = None;
        set_spec_session(&mut peer, "peer-thread");
        if archived {
            plant_archived(&fixture, &peer);
        } else {
            let directory = fixture.root.join("registry/agents/peer-seat");
            agent::create_private_directory(&directory, "test live peer", false, false).unwrap();
            fixture.manager().save(&peer).unwrap();
        }
        old.native_session = None;
        old.launch_spec = None;
        old.session_agent = Some("codex".to_owned());
        old.session_value = Some("peer-thread".to_owned());
        fixture.manager().save(&old).unwrap();
        let refused = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("\"peer-seat\""),
            "archived={archived}: {refused}"
        );
    }
}

#[test]
fn bind_session_refuses_a_session_the_launch_spec_contradicts() {
    // #1603 agentctl-orphaned-harness: binding a second id over a
    // spec-only record would manufacture the disagreement revive refuses.
    let fixture = Fixture::new();
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    fixture.adopt();
    let mut record = fixture.manager().load("foreign").unwrap();
    set_spec_session(&mut record, "spec-thread");
    fixture.manager().save(&record).unwrap();
    let refused = fixture
        .manager()
        .bind_session("foreign", "other-thread", None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("already bound"), "{refused}");
    // The spec's own session still binds.
    fixture
        .manager()
        .bind_session("foreign", "spec-thread", None)
        .unwrap();
    assert_eq!(
        fixture
            .manager()
            .load("foreign")
            .unwrap()
            .native_session
            .unwrap()
            .value,
        "spec-thread"
    );
}

#[test]
fn an_archived_transfer_clears_the_spec_session_and_keeps_a_differing_flat_one() {
    // #1603 agentctl-orphaned-harness: a spec-only archived owner now
    // binds, so the #2981 bind-archived-session-transfer same-seat transfer must clear the spec too,
    // or the session stays doubly owned. A flat selector naming
    // another conversation is not this transfer's to erase, any more
    // than a differing spec session is.
    for differing in [None, Some("other-thread")] {
        let fixture = Fixture::new();
        fixture.adopt();
        fixture.manager().stop("foreign").unwrap();
        let (owner_path, mut owner) = fixture
            .manager()
            .archived_records_with_paths()
            .into_iter()
            .next()
            .unwrap();
        owner.native_session = None;
        owner.session_agent = None;
        owner.session_value = None;
        owner.resume = None;
        owner.goal_session_id = differing.map(str::to_owned);
        set_spec_session(&mut owner, "thread");
        agent::atomic_json(&owner_path, &owner.document().unwrap()).unwrap();
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert("owned".to_owned());
        fixture
            .client
            .report_session
            .store(false, Ordering::Relaxed);
        let mut second = Fake::pane("second");
        second.tab_id = "second-tab".to_owned();
        fixture.client.panes.lock().unwrap().push(second);
        let mut options = fixture.adopt_options();
        options.pane_id = "second".to_owned();
        fixture.manager().adopt("second", options).unwrap();
        fixture.client.report_session.store(true, Ordering::Relaxed);
        *fixture.client.session_override.lock().unwrap() =
            Some((Some("codex".to_owned()), Some("thread".to_owned())));
        let result = fixture
            .manager()
            .bind_session("second", "thread", None)
            .unwrap();
        assert_eq!(result["transferred_from"][0]["name"], "foreign", "{result}");
        let archived = fixture.manager().archived_records_with_paths();
        assert_eq!(archived.len(), 1);
        let (_, owner) = &archived[0];
        assert!(owner.native_session.is_none(), "differing={differing:?}");
        assert_eq!(
            owner.goal_session_id.as_deref(),
            differing,
            "a differing flat session is not this transfer's to erase"
        );
        assert_eq!(
            owner.launch_spec.as_ref().unwrap()["native_session"],
            Value::Null,
            "differing={differing:?}: the transferred session stayed in the archived launch spec"
        );
    }
}
#[test]
fn an_archived_transfer_keeps_another_providers_same_id() {
    // #1603 agentctl-orphaned-harness: ownership is provider-local,
    // so clearing by id alone would erase a Claude spec naming the
    // same string as the transferred Codex session, and dropping
    // `session_agent` would re-home the Codex goal pin left behind.
    let fixture = Fixture::new();
    fixture.adopt();
    fixture.manager().stop("foreign").unwrap();
    let (owner_path, mut owner) = fixture
        .manager()
        .archived_records_with_paths()
        .into_iter()
        .next()
        .unwrap();
    owner.harness = "claude".to_owned();
    owner.native_session = None;
    owner.session_agent = Some("codex".to_owned());
    owner.session_value = Some("thread".to_owned());
    owner.resume = None;
    owner.goal_session_id = Some("codex-goal".to_owned());
    owner.launch_spec = None;
    set_spec_session(&mut owner, "thread");
    agent::atomic_json(&owner_path, &owner.document().unwrap()).unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let mut second = Fake::pane("second");
    second.tab_id = "second-tab".to_owned();
    fixture.client.panes.lock().unwrap().push(second);
    let mut options = fixture.adopt_options();
    options.pane_id = "second".to_owned();
    fixture.manager().adopt("second", options).unwrap();
    fixture.client.report_session.store(true, Ordering::Relaxed);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("codex".to_owned()), Some("thread".to_owned())));
    fixture
        .manager()
        .bind_session("second", "thread", None)
        .unwrap();
    let archived = fixture.manager().archived_records_with_paths();
    let (_, owner) = &archived[0];
    assert!(owner.session_value.is_none());
    assert_eq!(owner.session_agent.as_deref(), Some("codex"));
    assert_eq!(owner.goal_session_id.as_deref(), Some("codex-goal"));
    assert_eq!(owner.launch_spec_session(), Some("thread"));
}

#[test]
fn adopt_refuses_a_session_whose_owner_is_archived() {
    // #2124: adoption is a binding too; an archived seat still owns its
    // session, so a second name cannot adopt the pane reporting it.
    let fixture = Fixture::new();
    fixture.adopt();
    fixture.manager().stop("foreign").unwrap();
    let mut options = fixture.adopt_options();
    options.pane_id = "owned".to_owned();
    let refused = fixture
        .manager()
        .adopt("second", options)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("already registered as"), "{refused}");
    assert!(refused.contains("\"foreign\""), "{refused}");
    assert!(fixture.manager().load("second").is_err());
}

#[test]
fn bind_session_refuses_an_archived_owner() {
    // #2124: bind-session names both seats when the session already
    // belongs to an archived record.
    let fixture = Fixture::new();
    fixture.adopt();
    fixture.manager().stop("foreign").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let mut second = Fake::pane("second");
    second.tab_id = "second-tab".to_owned();
    fixture.client.panes.lock().unwrap().push(second);
    let mut options = fixture.adopt_options();
    options.pane_id = "second".to_owned();
    fixture.manager().adopt("second", options).unwrap();
    let refused = fixture
        .manager()
        .bind_session("second", "thread", None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("already registered as"), "{refused}");
    assert!(refused.contains("\"foreign\""), "{refused}");
}

#[test]
fn bind_session_transfers_from_an_archived_owner_with_live_evidence() {
    // #2981: an explicit bind transfers the session from an archived
    // owner when the target pane reports the session live and both
    // records share the canonical cwd; the archived record's session
    // fields clear and both records gain lineage.
    let fixture = Fixture::new();
    fixture.adopt();
    fixture.manager().stop("foreign").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let mut second = Fake::pane("second");
    second.tab_id = "second-tab".to_owned();
    fixture.client.panes.lock().unwrap().push(second);
    let mut options = fixture.adopt_options();
    options.pane_id = "second".to_owned();
    fixture.manager().adopt("second", options).unwrap();
    fixture.client.report_session.store(true, Ordering::Relaxed);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("codex".to_owned()), Some("thread".to_owned())));
    let result = fixture
        .manager()
        .bind_session("second", "thread", None)
        .unwrap();
    assert_eq!(result["transferred_from"][0]["name"], "foreign");
    let record = fixture.manager().load("second").unwrap();
    assert_eq!(record.native_session.as_ref().unwrap().value, "thread");
    let archived = fixture.manager().archived_records_with_paths();
    assert_eq!(archived.len(), 1);
    let (_, owner) = &archived[0];
    assert!(owner.native_session.is_none());
    assert!(owner.session_value.is_none());
    assert!(owner.session_agent.is_none());
    let lineage = crate::lineage::read(fixture.manager().registry(), "foreign").unwrap();
    assert!(
        lineage
            .entries
            .iter()
            .any(|entry| entry["relation"] == "session-transferred"
                && entry["successor"]["name"] == "second"
                && entry["session"] == "thread"),
        "{:?}",
        lineage.entries
    );
}

#[test]
fn bind_session_transfers_from_two_archived_generations() {
    // #2981: every archived generation binding the session clears in
    // one transfer.
    let fixture = Fixture::new();
    fixture.adopt();
    fixture.manager().stop("foreign").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    let archived = fixture.manager().archived_records_with_paths();
    let (first_path, first) = archived.into_iter().next().unwrap();
    let second_dir = fixture
        .root
        .join("registry/archive/foreign-older-generation");
    std::fs::create_dir_all(&second_dir).unwrap();
    let mut older = first.clone();
    older.token = "older-generation-token".to_owned();
    agent::atomic_json(&second_dir.join("agent.json"), &older.document().unwrap()).unwrap();
    let _ = first_path;
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let mut second = Fake::pane("second");
    second.tab_id = "second-tab".to_owned();
    fixture.client.panes.lock().unwrap().push(second);
    let mut options = fixture.adopt_options();
    options.pane_id = "second".to_owned();
    fixture.manager().adopt("second", options).unwrap();
    fixture.client.report_session.store(true, Ordering::Relaxed);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("codex".to_owned()), Some("thread".to_owned())));
    let result = fixture
        .manager()
        .bind_session("second", "thread", None)
        .unwrap();
    assert_eq!(result["transferred_from"].as_array().unwrap().len(), 2);
    for (_, owner) in fixture.manager().archived_records_with_paths() {
        assert!(owner.native_session.is_none());
        assert!(owner.session_value.is_none());
    }
}

#[test]
fn bind_session_refuses_when_a_live_owner_also_binds() {
    // #2981: a live owner keeps the session even when an archived
    // generation also binds it; the archived record is untouched.
    let fixture = Fixture::new();
    fixture.adopt();
    let live = fixture.manager().load("foreign").unwrap();
    let archive_dir = fixture.root.join("registry/archive/other-archived");
    std::fs::create_dir_all(&archive_dir).unwrap();
    let mut archived_copy = live.clone();
    archived_copy.name = "other".to_owned();
    archived_copy.token = "archived-copy-token".to_owned();
    archived_copy.lifecycle = "stopped".to_owned();
    agent::atomic_json(
        &archive_dir.join("agent.json"),
        &archived_copy.document().unwrap(),
    )
    .unwrap();
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let mut second = Fake::pane("second");
    second.tab_id = "second-tab".to_owned();
    fixture.client.panes.lock().unwrap().push(second);
    let mut options = fixture.adopt_options();
    options.pane_id = "second".to_owned();
    fixture.manager().adopt("second", options).unwrap();
    fixture.client.report_session.store(true, Ordering::Relaxed);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("codex".to_owned()), Some("thread".to_owned())));
    let refused = fixture
        .manager()
        .bind_session("second", "thread", None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("already registered as"), "{refused}");
    let archived = fixture.manager().archived_records_with_paths();
    assert_eq!(archived.len(), 1);
    assert_eq!(
        archived[0].1.native_session.as_ref().unwrap().value,
        "thread",
        "the archived generation keeps its session"
    );
}

#[test]
fn discovered_session_bind_never_transfers_from_an_archived_owner() {
    // #2981: only an explicit bind transfers. The chat bridge's
    // discovered-session bind refuses an archived owner instead.
    let fixture = Fixture::new();
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("claude".to_owned()), Some("thread".to_owned())));
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("claude"));
    fixture.client.started.store(true, Ordering::Relaxed);
    let mut foreign_options = fixture.adopt_options();
    foreign_options.pane_id = "claude".to_owned();
    foreign_options.harness = "claude".to_owned();
    fixture.manager().adopt("foreign", foreign_options).unwrap();
    fixture.manager().stop("foreign").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("claude".to_owned());
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut worker = fixture.manager().load("worker").unwrap();
    worker.native_session = None;
    worker.session_value = None;
    worker.session_agent = None;
    worker.goal_session_id = None;
    worker.resume = None;
    // Names none in any form (#1603 agentctl-orphaned-harness): the
    // spec's session would already be bound.
    worker.clear_launch_spec_session();
    fixture.manager().save(&worker).unwrap();
    fixture.client.report_session.store(true, Ordering::Relaxed);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("claude".to_owned()), Some("thread".to_owned())));
    let refused = fixture
        .manager()
        .bind_discovered_session("worker", "thread")
        .unwrap_err()
        .to_string();
    assert!(refused.contains("already registered as"), "{refused}");
    let archived = fixture.manager().archived_records_with_paths();
    assert_eq!(
        archived[0].1.native_session.as_ref().unwrap().value,
        "thread"
    );
}

#[test]
fn bind_session_refuses_an_archived_transfer_across_cwds() {
    // #2981: the same live evidence under a different canonical cwd is
    // not a same-seat transfer; the archived owner keeps the session.
    let fixture = Fixture::new();
    fixture.adopt();
    fixture.manager().stop("foreign").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let mut second = Fake::pane("second");
    second.tab_id = "second-tab".to_owned();
    fixture.client.panes.lock().unwrap().push(second);
    let elsewhere = fixture.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut options = fixture.adopt_options();
    options.pane_id = "second".to_owned();
    fixture.manager().adopt("second", options).unwrap();
    let archived = fixture.manager().archived_records_with_paths();
    let (owner_path, mut owner) = archived.into_iter().next().unwrap();
    owner.cwd = elsewhere.to_string_lossy().into_owned();
    agent::atomic_json(&owner_path, &owner.document().unwrap()).unwrap();
    fixture.client.report_session.store(true, Ordering::Relaxed);
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("codex".to_owned()), Some("thread".to_owned())));
    let refused = fixture
        .manager()
        .bind_session("second", "thread", None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("already registered as"), "{refused}");
}

#[test]
fn a_lane_holding_an_archived_peers_session_is_recorded_as_unknown() {
    // #2124 pane recovery: the first seat is archived holding its
    // session; a second seat whose processes hold the same session file
    // is recorded unknown, never given the archived seat's session.
    let fixture = unreported();
    let id = "33333333-3333-3333-3333-333333333333";
    let lock = fake_muse_session(&fixture, id);
    let held = pretend_held(vec![lock.clone()]);
    start_worker(&fixture, "muse");
    let first = fixture.manager().load("worker").unwrap();
    assert_eq!(first.native_session.as_ref().unwrap().value, id);
    fixture.manager().stop("worker").unwrap();
    drop(held);

    let _held = pretend_held(vec![lock]);
    fixture
        .manager()
        .start(
            "other",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("other").unwrap();
    assert!(
        record.native_session.is_none(),
        "archived peer's session was recorded for the second seat"
    );
}

#[test]
fn doctor_lists_a_native_session_recorded_under_two_names() {
    // #2124 registry check: a planted duplicate is listed with each
    // binding's time and source; same-name generations are not a
    // duplicate.
    let fixture = Fixture::new();
    fixture.adopt();
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(report["native_session_duplicates"], json!([]), "{report}");
    let mut peer = fixture.manager().load("foreign").unwrap();
    peer.name = "peer-seat".to_owned();
    peer.token = "peer-token".to_owned();
    peer.lifecycle = "stopped".to_owned();
    peer.created_at = 1_700_000_000.0;
    plant_archived(&fixture, &peer);
    // An archived generation of the same name and session is one seat.
    let mut own_archive = fixture.manager().load("foreign").unwrap();
    own_archive.token = "older-token".to_owned();
    own_archive.lifecycle = "stopped".to_owned();
    plant_archived(&fixture, &own_archive);

    let report = fixture.manager().doctor(false).unwrap();
    let duplicates = report["native_session_duplicates"].as_array().unwrap();
    assert_eq!(duplicates.len(), 1, "{report}");
    assert_eq!(duplicates[0]["session"], "thread");
    let bindings = duplicates[0]["bindings"].as_array().unwrap();
    let names: Vec<&str> = bindings
        .iter()
        .map(|binding| binding["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"foreign"), "{bindings:?}");
    assert!(names.contains(&"peer-seat"), "{bindings:?}");
    let peer_binding = bindings
        .iter()
        .find(|binding| binding["name"] == "peer-seat")
        .unwrap();
    assert_eq!(peer_binding["archived"], json!(true));
    assert_eq!(peer_binding["source"], "observed");
    assert_eq!(peer_binding["recorded_at"], json!(1_700_000_000.0));
    assert_eq!(report["clean"], json!(false), "{report}");
}

#[test]
fn a_codex_lane_records_its_main_thread_rollout_and_revives_from_the_archive() {
    let fixture = unreported();
    let sessions = fixture.root.join("codex/sessions/2026/11/06");
    fs::create_dir_all(&sessions).unwrap();
    let thread = "01a19d09-4d93-70c0-b001-2f419851ddf2";
    let main = sessions.join(format!("rollout-2026-11-06T00-00-00-{thread}.jsonl"));
    fs::write(
        &main,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{thread}\",\"session_id\":\"{thread}\",\"source\":\"cli\"}}}}\n"
        ),
    )
    .unwrap();
    // A sub-agent thread's rollout, held by the same process, is not the lane's conversation.
    let child =
        sessions.join("rollout-2026-11-06T00-00-09-01a1ab92-3fc4-7b13-b906-ac1289ce1f14.jsonl");
    fs::write(
        &child,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"01a1ab92-3fc4-7b13-b906-ac1289ce1f14\",\"session_id\":\"{thread}\",\"parent_thread_id\":\"{thread}\",\"source\":{{\"subagent\":{{}}}}}}}}\n"
        ),
    )
    .unwrap();
    let held = pretend_held(vec![main, child]);
    start_worker(&fixture, "codex");
    let native = fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .expect("captured at start");
    assert_eq!(
        (native.agent.as_str(), native.value.as_str()),
        ("codex", thread)
    );
    drop(held);

    let revived = stop_and_revive_archived(&fixture).unwrap();
    assert_eq!(revived["revived"], true, "{revived}");
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(new.arguments[..2], ["resume", thread]);
}

#[test]
fn a_claude_lane_carries_the_id_it_was_launched_with_and_revives_from_the_archive() {
    let fixture = unreported();
    start_worker(&fixture, "claude");
    let record = fixture.manager().load("worker").unwrap();
    let native = record.native_session.clone().expect("assigned at launch");
    assert_eq!(native.source, "asserted");
    assert_eq!(
        record.arguments,
        [
            "--session-id",
            &native.value,
            "--dangerously-skip-permissions"
        ]
    );

    let revived = stop_and_revive_archived(&fixture).unwrap();
    assert_eq!(revived["revived"], true, "{revived}");
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(
        new.arguments,
        ["--resume", &native.value, "--dangerously-skip-permissions"]
    );
}

#[test]
fn adopting_a_muse_or_codex_lane_records_the_session_it_holds() {
    for harness in ["muse", "codex"] {
        let fixture = unreported();
        let held = match harness {
            // The adopted lane's lock names the pid adopt pins (the
            // fake's first pane pid), as a real runtime's lock does.
            "muse" => fake_muse_session_as(&fixture, "33333333-3333-3333-3333-333333333333", 300),
            _ => {
                let dir = fixture.root.join("codex/sessions/2026/11/06");
                fs::create_dir_all(&dir).unwrap();
                let path = dir
                    .join("rollout-2026-11-06T00-00-00-33333333-3333-3333-3333-333333333333.jsonl");
                fs::write(
                    &path,
                    "{\"type\":\"session_meta\",\"payload\":{\"id\":\"33333333-3333-3333-3333-333333333333\",\"source\":\"cli\"}}\n",
                )
                .unwrap();
                path
            }
        };
        let _held = pretend_held(vec![held]);
        fixture.prepare_foreign();
        // The pane runs the harness being adopted.
        fixture
            .client
            .launches
            .lock()
            .unwrap()
            .insert("owned".to_owned(), (harness.to_owned(), Vec::new()));
        let mut options = fixture.adopt_options();
        options.harness = harness.to_owned();
        let adopted = fixture.manager().adopt("foreign", options).unwrap();
        assert!(adopted.get("native_session_warning").is_none(), "{adopted}");
        let native = fixture
            .manager()
            .load("foreign")
            .unwrap()
            .native_session
            .expect("captured at adopt");
        assert_eq!(
            (native.agent.as_str(), native.value.as_str()),
            (harness, "33333333-3333-3333-3333-333333333333")
        );
    }
}

#[test]
fn a_codex_lane_whose_rollout_appears_with_its_brief_records_it_after_delivery() {
    // Codex writes its rollout only once it has a first prompt: nothing is held at launch.
    let fixture = unreported();
    let dir = fixture.root.join("codex/sessions/2026/11/06");
    fs::create_dir_all(&dir).unwrap();
    let thread = "44444444-4444-4444-4444-444444444444";
    let rollout = dir.join(format!("rollout-2026-11-06T00-00-00-{thread}.jsonl"));
    fs::write(
        &rollout,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{thread}\",\"source\":\"cli\"}}}}\n"),
    )
    .unwrap();
    let _held = pretend_held(Vec::new());
    *fixture.client.on_run.lock().unwrap() = Some(Box::new(move |_| {
        crate::subagents::revive::HELD_FILES
            .with(|cell| *cell.borrow_mut() = Some(vec![rollout.clone()]));
    }));
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                brief: Some("first task".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let native = fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .expect("captured once the brief was delivered");
    assert_eq!(native.value, thread);
}

// --- Repeated stop and revive (#920 revive-repeat-incomplete) -----------------------------------

/// Start `worker` under `harness` (Herdr reporting its native session), then stop it and
/// revive it from the archive `cycles` times; every cycle must complete.
fn stop_revive_cycles(harness: &str, cycles: usize) -> Fixture {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: harness.to_owned(),
                harness_args: match harness {
                    "claude" => vec!["--dangerously-skip-permissions".to_owned()],
                    "codex" => vec!["--yolo".to_owned()],
                    _ => vec!["--approval-mode=never".to_owned()],
                },
                ..StartOptions::default()
            },
        )
        .unwrap();
    let first = fixture.manager().load("worker").unwrap();
    let conversation = first.native_session.clone().unwrap().value;
    for cycle in 1..=cycles {
        let record = fixture.manager().load("worker").unwrap();
        let stopped = fixture.manager().stop("worker").unwrap();
        assert!(
            stopped["archive"].is_string(),
            "{harness} cycle {cycle}: {stopped}"
        );
        kill_owned(&fixture, &record);
        let revived = fixture
            .manager()
            .revive_archived("worker", false, None, TIMEOUT)
            .unwrap_or_else(|error| panic!("{harness} cycle {cycle}: {error}"));
        assert_eq!(
            revived["revived"], true,
            "{harness} cycle {cycle}: {revived}"
        );
        let now = fixture.manager().load("worker").unwrap();
        assert_eq!(now.lifecycle, "running", "{harness} cycle {cycle}");
        assert_eq!(
            now.native_session
                .as_ref()
                .map(|native| native.value.as_str()),
            Some(conversation.as_str()),
            "{harness} cycle {cycle} resumed another conversation"
        );
        assert!(
            !fixture
                .root
                .join("registry/.revives")
                .join(format!("{}.json", record.token))
                .exists(),
            "{harness} cycle {cycle} left its revive journal"
        );
    }
    fixture
}

#[test]
fn five_stop_and_revive_cycles_complete_for_every_harness_that_revives() {
    let _procs = super::pretend_processes(Vec::new());
    for harness in ["claude", "codex", "muse"] {
        let fixture = stop_revive_cycles(harness, 5);
        let ended = fixture.client.ended.lock().unwrap().len();
        // Only Muse is asked to exit before its pane closes: it records whether it ended cleanly.
        assert_eq!(ended, if harness == "muse" { 5 } else { 0 }, "{harness}");
    }
}

#[test]
fn stop_asks_a_muse_lane_to_exit_before_closing_its_pane() {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let pinned = record.custom_process_identity.clone().unwrap();
    let stopped = fixture.manager().stop("worker").unwrap();
    assert_eq!(stopped["harness_exited"], true, "{stopped}");
    assert_eq!(*fixture.client.ended.lock().unwrap(), [pinned.pid]);
    assert_eq!(
        *fixture.client.closed.lock().unwrap(),
        [record.pane_id.unwrap()]
    );
}

#[test]
fn an_incomplete_revive_recovers_by_running_the_printed_command_as_printed() {
    for harness in ["claude", "muse"] {
        let (fixture, old) = recoverable(harness, true);
        fixture
            .client
            .fail_ready_once
            .store(true, Ordering::Relaxed);
        let error = fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(error.contains("incomplete"), "{harness}: {error}");
        // The printed recovery: a command line in backquotes, run exactly as printed.
        let printed = error
            .split('`')
            .nth(1)
            .unwrap_or_else(|| panic!("{harness}: no command printed in {error}"));
        let words: Vec<&str> = printed.split_whitespace().collect();
        assert_eq!(words[..2], ["agentctl", "revive"], "{harness}: {printed}");
        assert_eq!(words[2], "worker", "{harness}: {printed}");
        let token = words
            .iter()
            .position(|word| *word == "--expected-token")
            .map(|index| words[index + 1]);
        let revived = fixture
            .manager()
            .revive("worker", false, token, TIMEOUT)
            .unwrap_or_else(|error| panic!("{harness}: `{printed}` refused: {error}"));
        assert_eq!(revived["revived"], true, "{harness}: {revived}");
        assert_eq!(revived["previous_token"], old.token, "{harness}");
    }
}

#[test]
fn a_failed_launch_whose_harness_never_came_up_in_its_own_pane_is_abandoned_and_relaunched() {
    // #920: a Codex revive under load opened its candidate pane, but Codex never came up and the
    // launch failed. The pane holds something agentctl cannot call an idle shell, so #899 alone
    // would leave the candidate unproven and refuse; the pane is this revive's own, so the
    // printed rerun closes it, keeps the attempt as evidence, and launches afresh.
    let (fixture, old) = recoverable("codex", true);
    fixture
        .client
        .fail_start_once
        .store(true, Ordering::Relaxed);
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("incomplete"), "{error}");
    let (_, candidate, _) =
        super::super::revive::read_record_at(&stage_path(&fixture, &old), "worker").unwrap();
    assert_eq!(candidate.lifecycle, "launch_failed");
    let pane = candidate
        .pane_id
        .clone()
        .expect("the candidate's pane was opened");
    assert_ne!(Some(&pane), old.pane_id.as_ref());
    fixture
        .client
        .custom_at_idle_shell
        .store(false, Ordering::Relaxed);
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(
        plan["action"], "revive",
        "the dry run says what the rerun does: {plan}"
    );
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap_or_else(|error| panic!("the printed rerun refused: {error}"));
    assert_eq!(result["revived"], true, "{result}");
    let evidence = result["abandoned_candidate"]["evidence"]
        .as_str()
        .unwrap_or_default();
    assert!(evidence.contains("never came up"), "{result}");
    assert!(fixture.client.closed.lock().unwrap().contains(&pane));
    let (_, kept) = abandoned_attempt(&fixture, &old);
    assert_eq!(kept["explicit"], false);
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(new.lifecycle, "running");
    assert_eq!(
        new.native_session.as_ref().map(|native| &native.value),
        old.native_session.as_ref().map(|native| &native.value),
        "the relaunch resumed another conversation"
    );
    assert_ne!(new.pane_id.as_deref(), Some(pane.as_str()));
}

/// Write one launch profile into the fixture's project and return its directory.
fn write_profile(fixture: &Fixture, name: &str, profile: Value) {
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test profile config", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({"schema": "agentctl-profiles/v1", "profiles": {name: profile}}),
    )
    .unwrap();
}

#[test]
fn revive_replays_the_synthesized_ultra_gate_from_the_recorded_effort() {
    // #1412: start synthesizes the Muse ultra gate from the effort, not from the
    // profile's env; a revive that only replayed the profile's env would launch
    // ultra without its gate and Muse would fall back to xhigh.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    write_profile(
        &fixture,
        "muse-ultra",
        json!({"harness": "muse", "mode": "interactive", "reasoning_effort": "ultra",
               "argv": ["--approval-mode=never"],
               "env": {"RECOVERY_MODE": "on"}}),
    );
    fixture
        .manager()
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "ultra",
            StartOptions {
                harness: "muse".to_owned(),
                profile: Some("muse-ultra".to_owned()),
                environment: vec!["RECOVERY_MODE=on".to_owned()],
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let old = fixture.manager().load("worker").unwrap();
    assert_eq!(
        old.environment_names,
        ["MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT", "RECOVERY_MODE"]
    );
    let status = fixture.manager().status("worker").unwrap();
    assert_eq!(
        status["launch_env_keys"],
        json!(["MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT", "RECOVERY_MODE"]),
        "{status}"
    );
    kill_owned(&fixture, &old);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let environments = fixture.client.environments.lock().unwrap();
    assert_eq!(environments.len(), 2);
    assert!(
        environments[1].contains(&"RECOVERY_MODE=on".to_owned()),
        "{environments:?}"
    );
    assert!(
        environments[1].contains(&"MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT=on".to_owned()),
        "{environments:?}"
    );
}

#[test]
fn ultra_profile_status_reports_only_real_environment_drift() {
    // #1834: the gate start synthesizes is part of the launch, not drift;
    // only a later profile environment change reports drift.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    write_profile(
        &fixture,
        "muse-ultra",
        json!({"harness": "muse", "mode": "interactive", "reasoning_effort": "ultra",
               "argv": ["--approval-mode=never"],
               "env": {"RECOVERY_MODE": "on"}}),
    );
    fixture
        .manager()
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "ultra",
            StartOptions {
                harness: "muse".to_owned(),
                profile: Some("muse-ultra".to_owned()),
                environment: vec!["RECOVERY_MODE=on".to_owned()],
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    assert!(fixture.manager().status("worker").unwrap()["profile_drift"].is_null());
    let path = fixture.root.join(".agentctl/profiles.json");
    let mut config = agent::read_private_json(&path).unwrap();
    config["profiles"]["muse-ultra"]["env"] = json!({"RECOVERY_MODE": "on", "EXTRA_MODE": "on"});
    agent::atomic_json(&path, &config).unwrap();
    let drift = &fixture.manager().status("worker").unwrap()["profile_drift"];
    assert_eq!(drift["fields"], json!(["environment_names"]), "{drift}");
    assert_eq!(drift["fix"], "agentctl restart worker --refresh-profile");
}

#[test]
fn restart_with_profile_environment_relaunches_in_a_fresh_tab_with_it() {
    // #1412: restart goes through revive; an env-carrying lane takes a fresh tab
    // that receives the recorded profile environment, never the old pane.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    write_profile(
        &fixture,
        "muse-env",
        json!({"harness": "muse", "mode": "interactive", "argv": ["--approval-mode=never"], "env": {"RECOVERY_MODE": "on"}}),
    );
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                profile: Some("muse-env".to_owned()),
                environment: vec!["RECOVERY_MODE=on".to_owned()],
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let old = fixture.manager().load("worker").unwrap();
    let pane = old.pane_id.clone().unwrap();
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.exit_to_shell.store(true, Ordering::Relaxed);
    // A live Muse pane shows its composer frame; restart's verified
    // idle proof reads it (#2838 agentctl-model-failure-idle).
    let rule = "─".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "old transcript\n{rule}\n❯\n{rule}\nmodel-a-preview · xhigh · /work · YOLO\n"
    ));
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    let new = fixture.manager().load("worker").unwrap();
    assert_ne!(new.pane_id.as_deref(), Some(pane.as_str()));
    let environments = fixture.client.environments.lock().unwrap();
    assert_eq!(environments.len(), 2);
    assert_eq!(environments[1], ["RECOVERY_MODE=on"]);
}

#[test]
fn harness_wrapper_record_is_alive_only_when_its_wrapper_answers() {
    // #1916, as #3328 re-judges it: the notice check dry-runs a revive
    // and trusts only a "skip ... alive" plan, and for a headless
    // coordinator the wrapper is that proof. A harness identity alone
    // can't be, since it can outlive the wrapper that drains the queue
    // a notice would land in — and it can also be missing while the
    // wrapper holds the harness in restart backoff.
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.harness_identity = Some(headless_identity(HEADLESS_NEW_BOOT, 777));
    manager.save(&record).unwrap();
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(
        plan["action"], "revive",
        "no wrapper, no alive skip: {plan}"
    );

    super::headless::serve_fake_wrapper(
        &manager.directory("lead").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 777,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242}),
    );
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "skip", "{plan}");
    assert_eq!(
        plan["reason"], "recorded harness process is alive",
        "{plan}"
    );
}

#[test]
fn harness_wrapper_record_with_a_dead_or_reused_harness_identity_is_not_alive() {
    // #1916: the proof must never call a dead, stale or reused process
    // Alive. Without a wrapper none of them skips; the lane plans as
    // the revive it is.
    for case in ["dead", "stale-pid", "reused-pid"] {
        let fixture = Fixture::new();
        dead_headless(&fixture);
        let manager = fixture.manager();
        let mut record = manager.load("lead").unwrap();
        let mut identity = headless_identity(HEADLESS_OLD_BOOT, 111);
        match case {
            "stale-pid" => identity.pid += 1000,
            "reused-pid" => identity.starttime_ticks += 1,
            _ => {}
        }
        record.harness_identity = Some(identity);
        manager.save(&record).unwrap();
        let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
        assert_eq!(plan["action"], "revive", "{case}: {plan}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn harness_wrapper_liveness_tracks_a_real_child_process() {
    // #1916, as #3328 re-judges it: spawn a real child and record its
    // real /proc identity the way the wrapper does. While it runs
    // without a wrapper it's an orphan a revive must not start a
    // second writer beside, so the plan blocks; a reused pid and a
    // killed child both plan as the dead lane they are. Liveness reads
    // /proc only, so a real client over the fixture's registry needs
    // no Herdr executable behind it.
    use std::os::fd::AsRawFd as _;

    struct Guard(std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let fixture = Fixture::new();
    dead_headless(&fixture);
    let executable = fs::canonicalize("/usr/bin/sleep").unwrap();
    let mut child = Guard(
        std::process::Command::new(&executable)
            .arg("300")
            .spawn()
            .unwrap(),
    );
    let pid = u64::from(child.0.id());
    // Pin the identity only once the exec has landed: before that the
    // forked child still carries this test binary's image. The bound
    // only reports a hang; the wait is the /proc condition itself.
    let started = std::time::Instant::now();
    while fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|path| path != executable) {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "pid {pid} never exec'd {}",
            executable.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let identity = crate::client::live_custom_process(pid).unwrap().identity;
    let mut old = fixture.manager().load("lead").unwrap();
    old.harness_identity = Some(identity.clone());
    fixture.manager().save(&old).unwrap();
    let client = HerdrClient::with_executable("direct", &fixture.root.join("herdr")).unwrap();
    let manager = ManagedAgents::new(&client, &fixture.root.join("registry"))
        .unwrap()
        .with_inherited_workspace(None);
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("still running without its wrapper")),
        "{plan}"
    );
    // A reused pid (same pid, another generation) is no orphan.
    let mut reused = old.clone();
    reused.harness_identity.as_mut().unwrap().starttime_ticks += 1;
    fixture.manager().save(&reused).unwrap();
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    fixture.manager().save(&old).unwrap();
    // Kill it and wait on the kernel's own exit indication, then re-check.
    let pinned = agent_queue::identity::open_pidfd(pid).unwrap();
    child.0.kill().unwrap();
    let mut descriptor = libc::pollfd {
        fd: pinned.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: descriptor is initialized and refers to the owned child's pidfd.
    assert_eq!(unsafe { libc::poll(&mut descriptor, 1, 120_000) }, 1);
    assert_ne!(descriptor.revents & libc::POLLIN, 0);
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    child.0.wait().unwrap();
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
}

#[test]
fn restart_with_resume_refuses_a_recorded_launch_environment_before_ending_anything() {
    // #1412: a same-pane relaunch cannot re-apply a recorded launch environment,
    // so it refuses with the fresh-tab remedy and ends nothing.
    let (fixture, old) = recoverable("muse", true);
    let mut record = old.clone();
    record.environment_names = vec!["RECOVERY_MODE".to_owned()];
    fixture.manager().save(&record).unwrap();
    let error = fixture.manager().restart_with_resume("worker").unwrap_err();
    assert!(
        error.to_string().contains("recorded launch environment"),
        "{error}"
    );
    assert!(
        error.to_string().contains("agentctl restart worker"),
        "{error}"
    );
    assert!(
        fixture.client.ended.lock().unwrap().is_empty(),
        "a refused same-pane restart must not end the harness"
    );
}

#[test]
fn revive_clears_a_candidate_at_the_hooks_dialog_and_publishes() {
    // #1932: the candidate Muse shows the plugin-hooks trust dialog;
    // verification answers it per policy and the revive completes.
    let (fixture, _old) = recoverable("muse", true);
    *fixture.client.screen.lock().unwrap() = Some(
        "Review plugin hooks\n\
         39 new or changed hooks need your trust.\n\
         Hooks run commands on your machine when their event matches.\n\
         Approval follows the declaration, including after script updates.\n\
         \n\n\n\
         ⟩ 1. Review hooks\n\
         \x20 2. Trust all and continue\n\
         \x20 3. Continue without trusting\n\
         Up/Down to choose, Enter to confirm. Esc continues without trusting.\n"
            .to_owned(),
    );
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let answers = fixture.client.hooks_answers.lock().unwrap();
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0].1, "decline");
}

// --- #1934: the session directory held open, promote, backfill, candidate publish -------------

#[test]
fn a_muse_lane_holding_only_its_session_directory_records_it_at_start_and_revives() {
    // The runtime holds its session directory (or only its journal) open,
    // not always the lock: that held path still names the session, pinned
    // to the launched process, so revive resumes it after a reboot
    // instead of scanning the store by cwd.
    for held_kind in ["directory", "journal"] {
        let fixture = unreported();
        let id = "01a1ab0f-0a3c-73c1-8056-ee5296bc1574";
        let lock = fake_muse_session(&fixture, id);
        let dir = lock.parent().unwrap().to_path_buf();
        let held_path = if held_kind == "directory" {
            dir.clone()
        } else {
            dir.join("session.jsonl")
        };
        let held = pretend_held(vec![held_path]);
        let status = start_worker(&fixture, "muse");
        assert!(status.get("native_session_warning").is_none(), "{status}");
        let record = fixture.manager().load("worker").unwrap();
        let native = record.native_session.clone().expect("captured at start");
        assert_eq!((native.agent.as_str(), native.value.as_str()), ("muse", id));
        assert_eq!(native.source, "observed");
        drop(held);
        let revived = stop_and_revive_archived(&fixture).unwrap();
        assert_eq!(revived["revived"], true, "{revived}");
        let new = fixture.manager().load("worker").unwrap();
        assert_eq!(new.arguments, ["--approval-mode=never", "resume", id]);
    }
}

#[test]
fn a_peer_lanes_lock_is_never_recorded_however_long_it_is_held() {
    // #1934 D1: a Muse process transiently holds other lanes'
    // .session.lock files. A held lock naming another lane's pid
    // attributes nothing; the lane's own journal still attributes its
    // own session beside it.
    let fixture = unreported();
    let peer = fake_muse_session_as(&fixture, "99999999-9999-4999-8999-999999999999", 424_242);
    let own_id = "01a1ab0f-0a3c-73c1-8056-ee5296bc1574";
    let own_lock = fake_muse_session(&fixture, own_id);
    let own_dir = own_lock.parent().unwrap().to_path_buf();
    let held = pretend_held(vec![peer, own_dir.join("session.jsonl")]);
    let status = start_worker(&fixture, "muse");
    assert!(status.get("native_session_warning").is_none(), "{status}");
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.native_session.as_ref().unwrap().value, own_id);
    drop(held);

    // The peer lock alone records nothing at all.
    let fixture = unreported();
    let peer = fake_muse_session_as(&fixture, "99999999-9999-4999-8999-999999999999", 424_242);
    let _held = pretend_held(vec![peer]);
    start_worker(&fixture, "muse");
    assert!(fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .is_none());

    // A peer journal held open attributes nothing either: only the
    // session's own lock, naming this lane's pid, attributes any
    // held form (kernel-lock evidence, 2026-11-20).
    let fixture = unreported();
    let peer = fake_muse_session_as(&fixture, "99999999-9999-4999-8999-999999999999", 424_242);
    let peer_journal = peer.parent().unwrap().join("session.jsonl");
    let own_id = "01a1ab0f-0a3c-73c1-8056-ee5296bc1574";
    let own_lock = fake_muse_session(&fixture, own_id);
    let own_journal = own_lock.parent().unwrap().join("session.jsonl");
    let _held = pretend_held(vec![peer_journal, own_journal]);
    start_worker(&fixture, "muse");
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.native_session.as_ref().unwrap().value, own_id);
}

#[test]
fn promote_records_the_muse_session_the_pinned_process_holds() {
    let fixture = unreported();
    let id = "22222222-2222-4222-8222-222222222222";
    // The lock names the pid promote will pin (the fake's first pane pid).
    let lock = fake_muse_session_as(&fixture, id, 300);
    // Start with nothing held, then leave the record as a timed-out
    // launch left it: running in its pane, recorded with no anchor and
    // no session. Promote pins the live process and records its session.
    let _none = pretend_held(Vec::new());
    start_worker(&fixture, "muse");
    let mut record = fixture.manager().load("worker").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("agent start: timed out waiting for agent startup".to_owned());
    record.harness_identity = None;
    record.anchor_rule = None;
    record.terminal_id = None;
    record.native_session = None;
    fixture.manager().save(&record).unwrap();
    let _held = pretend_held(vec![lock]);
    let result = fixture
        .manager()
        .promote("worker", Some(&record.token))
        .unwrap();
    assert_eq!(result["promoted"], true, "{result}");
    let promoted = fixture.manager().load("worker").unwrap();
    assert_eq!(promoted.lifecycle, "running");
    assert!(promoted.harness_anchor().is_some());
    let native = promoted
        .native_session
        .clone()
        .expect("recorded at promote");
    assert_eq!((native.agent.as_str(), native.value.as_str()), ("muse", id));
}

#[test]
fn doctor_repair_records_a_live_muse_session_and_never_guesses_among_several() {
    let fixture = unreported();
    let id = "33333333-3333-4333-8333-333333333333";
    let lock = fake_muse_session(&fixture, id);
    let _none = pretend_held(Vec::new());
    start_worker(&fixture, "muse");
    assert!(fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .is_none());
    let _held = pretend_held(vec![lock]);
    let report = fixture.manager().doctor_repairing(false, true).unwrap();
    let row = report["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "worker")
        .unwrap_or_else(|| panic!("no doctor row: {report}"));
    assert_eq!(row["native_session_repaired"], json!(id), "{row}");
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.native_session.as_ref().unwrap().value, id);

    // Several held sessions: repaired never guesses between them.
    let fixture = unreported();
    let first = fake_muse_session(&fixture, "44444444-4444-4444-8444-444444444444");
    let second = fake_muse_session(&fixture, "55555555-5555-4555-8555-555555555555");
    let _none = pretend_held(Vec::new());
    start_worker(&fixture, "muse");
    let _held = pretend_held(vec![first, second]);
    let report = fixture.manager().doctor_repairing(false, true).unwrap();
    let row = report["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "worker")
        .unwrap_or_else(|| panic!("no doctor row: {report}"));
    assert!(row.get("native_session_repaired").is_none(), "{row}");
    assert!(fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .is_none());
}

/// An interrupted revive's candidate, unanchored as a kill mid-launch
/// leaves it, with its Muse still live in the candidate's pane.
fn unanchored_live_candidate() -> (Fixture, AgentRecord, AgentRecord) {
    // A Muse lane that recorded its session at start, killed, then a
    // revive interrupted after its candidate launched.
    let fixture = unreported();
    let id = "77777777-7777-4777-8777-777777777777";
    let lock = fake_muse_session(&fixture, id);
    {
        let _held = pretend_held(vec![lock]);
        start_worker(&fixture, "muse");
    }
    let old = fixture.manager().load("worker").unwrap();
    assert_eq!(old.native_session.as_ref().unwrap().value, id);
    kill_owned(&fixture, &old);
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .is_err());
    let path = stage_path(&fixture, &old);
    let (_, candidate, _) = super::super::revive::read_record_at(&path, "worker").unwrap();
    let path = stage_path(&fixture, &old).join("agent.json");
    let mut staged = agent::read_private_json(&path).unwrap();
    staged["harness_identity"] = Value::Null;
    staged["anchor_rule"] = Value::Null;
    staged["terminal_id"] = Value::Null;
    agent::atomic_json(&path, &staged).unwrap();
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    (fixture, old, candidate)
}

#[test]
fn revive_publishes_a_live_unanchored_candidate_on_its_recorded_session() {
    let (fixture, old, candidate) = unanchored_live_candidate();
    let session = candidate.native_session.as_ref().unwrap().value.clone();
    // The lock names the candidate's own runtime pid, as a real one does.
    let pid = candidate
        .custom_process_identity
        .as_ref()
        .map_or(4242, |identity| identity.pid);
    let lock = fake_muse_session_as(&fixture, &session, pid);
    let _held = pretend_held(vec![lock]);
    let launches = fixture.client.environments.lock().unwrap().len();
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "recover", "{plan}");
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let published = fixture.manager().load("worker").unwrap();
    assert_eq!(published.token, candidate.token);
    assert!(
        published.harness_anchor().is_some() || published.custom_process_identity.is_some(),
        "published candidate is pinned"
    );
    assert!(published.terminal_id.is_some());
    assert_eq!(published.native_session.as_ref().unwrap().value, session);
    assert!(!journal_path(&fixture, &old).exists());
    // Published, not relaunched: no new launch environment was delivered.
    assert_eq!(fixture.client.environments.lock().unwrap().len(), launches);
}

#[test]
fn revive_refuses_a_live_candidate_on_a_different_session() {
    let (fixture, old, _candidate) = unanchored_live_candidate();
    let lock = fake_muse_session(&fixture, "66666666-6666-4666-8666-666666666666");
    let _held = pretend_held(vec![lock]);
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not independently verified"), "{error}");
    // The inspect hint names the staged record with the marker, never the
    // raw old token in its .revives/<old_token>/ path (#2743).
    assert!(!error.contains(&old.token), "{error}");
    assert!(
        error.contains(&crate::subagents::token_marker(&old.token)),
        "{error}"
    );
    assert!(journal_path(&fixture, &old).exists());
    // The old generation is still the active one; the candidate stays staged.
    let active =
        agent::read_private_json(&fixture.root.join("registry/agents/worker/agent.json")).unwrap();
    assert_eq!(active["token"], json!(old.token), "{active}");
}

/// Write the fixture's profiles document with one claude profile
/// carrying `argv` (#1992 scratch-registry reproduction helper).
fn write_drift_profile(fixture: &Fixture, argv: &[&str]) {
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test profile config", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "profiles": {"driftp": {"harness": "claude", "mode": "interactive", "argv": argv}},
        }),
    )
    .unwrap();
}

#[test]
fn an_interrupted_revive_finishes_against_its_recorded_spec_after_the_profile_drifts() {
    // #1992: a candidate launched from the profile as it was, then
    // the profile gained an argument. Finishing must verify against
    // the recorded launch spec, not today's profile, and publish
    // the live candidate.
    let (fixture, mut old, candidate) = {
        // Start the candidate's generation as a revive would record
        // it: old carries the profile and the recorded spec of the
        // launching build, before the interrupted revive runs.
        let (fixture, old) = recoverable("claude", true);
        let mut old = old;
        write_drift_profile(&fixture, &["--dangerously-skip-permissions"]);
        old.profile = Some("driftp".to_owned());
        old.launch_spec.as_mut().unwrap()["argv"] = json!(["--dangerously-skip-permissions"]);
        fixture.manager().save(&old).unwrap();
        super::super::revive::fail_once("launched");
        assert!(fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .is_err());
        let path = stage_path(&fixture, &old);
        let (_, candidate, _) = super::super::revive::read_record_at(&path, "worker").unwrap();
        (fixture, old, candidate)
    };
    let _ = &mut old;
    // The profile drifts after the candidate launched.
    write_drift_profile(
        &fixture,
        &[
            "--dangerously-skip-permissions",
            "--settings",
            "drifted.json",
        ],
    );
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let published = fixture.manager().load("worker").unwrap();
    assert_eq!(published.token, candidate.token);
    assert!(!journal_path(&fixture, &old).exists());
}

#[test]
fn a_dead_candidate_in_a_vanished_pane_abandons_only_with_the_pinned_token() {
    // #1992 (b): the candidate died and its pane vanished; the
    // pinned abandon (expected old token, journal-pinned candidate)
    // is the way out, and a wrong token refuses.
    let (fixture, old, candidate) = interrupted_after_launch("claude");
    let pane = candidate.pane_id.clone().unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|item| item.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    fixture.client.started.store(false, Ordering::Relaxed);
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    // A wrong expected token refuses and keeps the journal.
    let error = fixture
        .manager()
        .revive_with("worker", false, Some("not-the-token"), TIMEOUT, true)
        .unwrap_err()
        .to_string();
    assert!(!error.is_empty(), "wrong token must refuse");
    assert!(journal_path(&fixture, &old).exists());
    // The pinned token abandons the dead candidate and relaunches.
    let result = fixture
        .manager()
        .revive_with("worker", false, Some(&old.token), TIMEOUT, true)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert!(!journal_path(&fixture, &old).exists());
    assert_ne!(
        fixture.manager().load("worker").unwrap().token,
        candidate.token
    );
}

#[test]
fn revive_renders_the_lean_settings_a_profile_gained_after_launch() {
    // #2322: a coordinator whose profile gains coordinator_lean after its
    // launch is relaunched with the rendered lean settings and, since the
    // key implies it, with no MCP servers, though its recorded arguments
    // have neither.
    let (fixture, old, path) = profile_fixture();
    assert!(!old
        .arguments
        .iter()
        .any(|argument| argument == "--settings"));
    let mut config = agent::read_private_json(&path).unwrap();
    config["profiles"]["claude-recovery"]["coordinator_lean"] = json!({"lanes": ["worker-hands"]});
    agent::atomic_json(&path, &config).unwrap();
    let manager = fixture.manager();
    manager.revive("worker", false, None, TIMEOUT).unwrap();
    let new = manager.load("worker").unwrap();
    let settings = crate::lean::settings_path(&manager.registry, "worker");
    assert!(
        new.arguments
            .windows(2)
            .any(|pair| pair[0] == "--settings" && pair[1] == settings.display().to_string()),
        "{:?}",
        new.arguments
    );
    assert!(
        new.arguments
            .iter()
            .any(|argument| argument == "--strict-mcp-config"),
        "{:?}",
        new.arguments
    );
    let rendered: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert!(rendered["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .contains("'--lane' 'worker-hands'"));
}

#[test]
fn revive_renders_the_command_guard_a_profile_gained_after_launch() {
    // #2994: as the lean case above, and the candidate verification
    // compares without the rendered guard settings.
    let (fixture, _old, path) = profile_fixture();
    let mut config = agent::read_private_json(&path).unwrap();
    config["profiles"]["claude-recovery"]["command_guard"] = json!(true);
    agent::atomic_json(&path, &config).unwrap();
    let manager = fixture.manager();
    manager.revive("worker", false, None, TIMEOUT).unwrap();
    let new = manager.load("worker").unwrap();
    let settings = crate::command_guard::settings_path(&manager.registry, "worker");
    assert!(
        new.arguments
            .windows(2)
            .any(|pair| pair[0] == "--settings" && pair[1] == settings.display().to_string()),
        "{:?}",
        new.arguments
    );
    let rendered: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert!(rendered["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .contains("'command-guard-hook'"));
}

#[test]
fn revive_keeps_the_operators_settings_beside_the_rendered_hooks() {
    // #2994: a profile with its own --settings and the guard (or lean, or
    // both) revives. The refreshed spec carries the operator's settings,
    // the candidate the rendered merge, and the recorded spec the rendered
    // file; the candidate verification must not call that a generation
    // with no independently pinned runtime, and the merge must keep the
    // operator's settings.
    for (extra, lean, hooks) in [
        (json!({"command_guard": true}), false, 1),
        (
            json!({"coordinator_lean": {"lanes": ["worker-hands"]}}),
            true,
            1,
        ),
        (
            json!({"coordinator_lean": {"lanes": ["worker-hands"]}, "command_guard": true}),
            true,
            2,
        ),
    ] {
        let (fixture, old, _path) =
            profile_fixture_with(&["--settings", "{\"env\":{\"KEEP\":\"1\"}}"], extra);
        let manager = fixture.manager();
        let settings = if lean {
            crate::lean::settings_path(&manager.registry, "worker")
        } else {
            crate::command_guard::settings_path(&manager.registry, "worker")
        };
        assert!(
            old.arguments
                .windows(2)
                .any(|pair| pair[0] == "--settings" && pair[1] == settings.display().to_string()),
            "start: {:?}",
            old.arguments
        );
        manager.revive("worker", false, None, TIMEOUT).unwrap();
        let new = manager.load("worker").unwrap();
        assert!(
            new.arguments
                .windows(2)
                .any(|pair| pair[0] == "--settings" && pair[1] == settings.display().to_string()),
            "revive: {:?}",
            new.arguments
        );
        let rendered: Value =
            serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(rendered["env"]["KEEP"], "1", "{rendered}");
        assert_eq!(
            rendered["hooks"]["PreToolUse"].as_array().unwrap().len(),
            hooks,
            "{rendered}"
        );
    }
}

// --- Headless revive (#3328 headless-slot-box) -------------------------------------------
//
// A headless lane has no pane to prove dead and no generation to mint:
// revive judges the wrapper, then relaunches it against the same
// record. The wrapper launch itself is the test seam in `headless.rs`,
// because a real one starts a systemd unit or this binary; everything
// around it — the slot proof through a fake slot manager, the control
// socket, the lock, the stop marker — is the production path.

const HEADLESS_OLD_BOOT: &str = "11111111-2222-3333-4444-555555555555";
const HEADLESS_NEW_BOOT: &str = "22222222-3333-4444-5555-666666666666";

fn headless_identity(boot: &str, pid: u64) -> CustomProcessIdentity {
    CustomProcessIdentity {
        version: 1,
        boot_id: boot.to_owned(),
        pid,
        starttime_ticks: pid + 10,
        executable_device: 5,
        executable_inode: 6,
    }
}

/// A fake `wrkslots` at the team folder's `bin/wrkslots`, where the
/// production resolution finds it: it logs every call, answers
/// `shell-command` for the one slot, and reads the slot's owner pid
/// from a file beside it when a test wants a live owner. Returns the
/// slot directory and the call log.
fn headless_slot_project(fixture: &Fixture) -> (PathBuf, PathBuf, PathBuf) {
    let project = fixture.root.join("project");
    let slot_path = project.join("worktrees/slots/lane1");
    fs::create_dir_all(&slot_path).unwrap();
    fs::write(project.join(".wrkslots.yml"), "schema: 2\n").unwrap();
    let calls = fixture.root.join("headless-wrkslots-calls");
    let owner = fixture.root.join("headless-slot-owner");
    let owner_state = fixture.root.join("headless-slot-owner-state");
    let hold = fixture.root.join("headless-slot-hold");
    let bin_directory = fixture.root.join("bin");
    fs::create_dir_all(&bin_directory).unwrap();
    write_executable(
        &bin_directory.join("wrkslots"),
        &format!(
            r#"#!/usr/bin/env python3
import json, os, shlex, sys
argv = sys.argv[1:]
with open({calls:?}, "a") as log:
    log.write(" ".join(argv) + "\n")
def value(flag, default=None):
    return argv[argv.index(flag) + 1] if flag in argv else default
if "shell-command" in argv:
    head = argv[:argv.index("--")] if "--" in argv else argv
    command = argv[argv.index("--") + 1:] if "--" in argv else ["/bin/bash", "-i"]
    rendered = [sys.executable, "-I", os.path.abspath(__file__),
                "--project-root", value("--project-root"), "run", "lane1",
                "--slot-type", "agent", "--cwd", {slot:?}]
    for flag in ("--checkout-alias", "--isolation"):
        if flag in head: rendered += [flag, head[head.index(flag) + 1]]
    if "--require-in-place" in head: rendered.append("--require-in-place")
    for at, word in enumerate(head):
        if word == "--read-write": rendered += [word, head[at + 1]]
    rendered += ["--", *command]
    print(json.dumps({{"command": "exec " + shlex.join(rendered), "argv": rendered,
                       "slot_path": {slot:?}, "slot_type": "agent", "cwd": {slot:?}, "isolation": value("--isolation", "cgroup")}}))
elif "status" in argv:
    owner = int(open({owner:?}).read()) if os.path.exists({owner:?}) else None
    state = open({owner_state:?}).read().strip() if os.path.exists({owner_state:?}) else ("live" if owner else "indeterminate")
    hold = open({hold:?}).read() if os.path.exists({hold:?}) else None
    print(json.dumps({{"active": [{{"slot": "lane1", "generation": 3, "agent": "lane1",
                                    "hold_reason": hold,
                                    "owner": {{"pid": owner}} if owner else None,
                                    "owner_state": state}}]}}))
elif "transfer-owner" in argv:
    print("transferred")
elif "unhold" in argv:
    os.unlink({hold:?}) if os.path.exists({hold:?}) else None
    print("unheld")
elif "run" in argv:
    command = argv[argv.index("--") + 1:]
    os.chdir(value("--cwd"))
    os.environ["WRKSLOTS_SLOT"] = "lane1"
    os.environ["WRKSLOTS_SANDBOX"] = value("--isolation", "cgroup")
    os.execvp(command[0], command)
else:
    print("unknown", file=sys.stderr); sys.exit(3)
"#,
            calls = calls.display().to_string(),
            slot = slot_path.display().to_string(),
            owner = owner.display().to_string(),
            owner_state = owner_state.display().to_string(),
            hold = hold.display().to_string(),
        ),
    );
    (project, slot_path, calls)
}

fn headless_start(slot: Option<SlotLaunch>) -> HeadlessStart {
    HeadlessStart {
        harness: "claude".to_owned(),
        arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
        reasoning_effort: Some("high".to_owned()),
        launch: false,
        brief: Some("do the thing".to_owned()),
        slot,
        ..HeadlessStart::default()
    }
}

/// One registered slotted headless lane whose wrapper never started,
/// pinning the previous boot's harness as a lane a reboot killed
/// would. Returns its slot directory and the wrkslots call log.
fn dead_slotted_headless(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let (project, slot_path, calls) = headless_slot_project(fixture);
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &project,
            headless_start(Some(SlotLaunch {
                slot: "lane1".to_owned(),
                project: Some(project.clone()),
                executable: Some(fixture.root.join("bin/wrkslots")),
                ..SlotLaunch::default()
            })),
        )
        .unwrap();
    let mut record = manager.load("lead").unwrap();
    record.harness_identity = Some(headless_identity(HEADLESS_OLD_BOOT, 111));
    manager.save(&record).unwrap();
    (slot_path, calls)
}

fn dead_headless(fixture: &Fixture) {
    fixture
        .manager()
        .start_headless("lead", &fixture.root, headless_start(None))
        .unwrap();
}

/// The launch a test pretends: a wrapper that spawned pid 222 and
/// pinned it, as the spawn hook would.
fn spawned_wrapper() -> super::headless::FakeWrapperLaunch {
    super::headless::FakeWrapperLaunch {
        status: json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
                       "running_turn": null}),
        harness_identity: Some(headless_identity(HEADLESS_NEW_BOOT, 222)),
        ..super::headless::FakeWrapperLaunch::default()
    }
}

#[test]
fn a_dead_slotted_headless_lane_revives_in_place_on_its_slot_and_session() {
    let fixture = Fixture::new();
    let (slot_path, calls) = dead_slotted_headless(&fixture);
    let manager = fixture.manager();
    let old = manager.load("lead").unwrap();
    let session = old.headless_session().unwrap();
    let directory = manager.directory("lead").unwrap();
    // A stop recorded while no wrapper listened, of the kind a boot
    // leaves behind.
    crate::headless::control::write_stop_marker(&directory, "stop-request").unwrap();
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    let wrkslots_before = fs::read_to_string(&calls).unwrap_or_default();

    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert_eq!(plan["slot"], "lane1", "{plan}");
    assert_eq!(plan["native_session"]["value"], session, "{plan}");
    // A dry run launches nothing and clears nothing, though it does
    // ask the slot manager whether the slot still stands where the
    // record names it.
    assert!(launches.calls().is_empty());
    assert!(crate::headless::control::stop_marker_present(&directory).unwrap());
    let wrkslots = fs::read_to_string(&calls).unwrap();
    assert!(
        wrkslots.len() > wrkslots_before.len() && wrkslots.contains("shell-command"),
        "{wrkslots}"
    );

    let result = manager.revive("lead", false, None, TIMEOUT).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(result["wrapper_launched_pid"], 4242, "{result}");
    assert!(result.get("archive").is_none(), "{result}");
    assert!(
        result["slot_owner"]["starting"]
            .as_str()
            .is_some_and(|reason| reason.contains("lane1")),
        "the launch can't call a bind transferred before a harness spawns: {result}"
    );
    assert_eq!(launches.calls(), ["lead"]);
    assert!(
        !crate::headless::control::stop_marker_present(&directory).unwrap(),
        "an explicit revive supersedes the recorded stop"
    );

    let new = manager.load("lead").unwrap();
    // The same generation throughout: no token was minted, so nothing
    // that names this lane has to be re-pointed at a successor.
    assert_eq!(new.token, old.token);
    assert_eq!(new.headless_session().unwrap(), session);
    assert_eq!(new.slot, old.slot);
    assert_eq!(new.slot_project, old.slot_project);
    assert_eq!(new.slot_isolation, old.slot_isolation);
    assert_eq!(new.slot_path, old.slot_path);
    assert_eq!(new.slot_checkout_alias, old.slot_checkout_alias);
    assert_eq!(new.cwd, slot_path.display().to_string());
    assert_eq!(new.arguments, old.arguments);
    assert_eq!(
        new.harness_identity.as_ref().map(|identity| identity.pid),
        Some(222)
    );
    // The queue never moved, so the brief is still the new wrapper's
    // to drain rather than an archive somebody carried across.
    assert_eq!(manager.status("lead").unwrap()["queue_state"]["pending"], 1);
    assert!(!fixture.root.join("registry/.revives").exists());
    assert!(!fixture.root.join("registry/archive").exists());
}

#[test]
fn a_wrapper_in_restart_backoff_is_alive_and_its_slot_owner_is_reported() {
    // The socket answers `unreachable` with no harness pid while the
    // wrapper waits to restart its harness. Judging the harness would
    // call this lane dead and launch a second wrapper beside the one
    // already doing the job.
    let fixture = Fixture::new();
    dead_slotted_headless(&fixture);
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.harness_identity = Some(headless_identity(HEADLESS_NEW_BOOT, 777));
    manager.save(&record).unwrap();
    fs::write(fixture.root.join("headless-slot-owner"), "777").unwrap();
    super::headless::serve_fake_wrapper(
        &manager.directory("lead").unwrap(),
        json!({"ok": true, "status": "unreachable", "busy": false, "harness_pid": null,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242}),
    );
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "skip", "{plan}");
    // Restore's resume proof and the watch pass match on this string.
    assert_eq!(
        plan["reason"], "recorded harness process is alive",
        "{plan}"
    );
    // The slot still names the pin, but only a spawn rewrites the pin
    // and this wrapper names no child at all, so ownership isn't
    // settled: pid 777 died into the backoff.
    assert!(
        plan["slot_owner"]["owed"]
            .as_str()
            .is_some_and(|reason| reason.contains("no harness child")),
        "{plan}"
    );

    let error = manager
        .revive("lead", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("recorded harness process is alive"),
        "{error}"
    );
    assert!(error.contains("unreachable"), "{error}");
    assert!(launches.calls().is_empty());
}

#[test]
fn a_silent_socket_under_a_held_lock_blocks_instead_of_reading_dead() {
    use fs2::FileExt as _;
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let directory = manager.directory("lead").unwrap();
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join(crate::headless::wrapper::LOCK_FILE))
        .unwrap();
    lock.try_lock_exclusive().unwrap();
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

    // Something holds the one lock a wrapper takes before it serves
    // anything: a wrapper still starting, one stuck in exit handling,
    // or a takeover holder. None of them wants a second wrapper.
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("headless.lock is held")),
        "{plan}"
    );
    assert!(manager.revive("lead", false, None, TIMEOUT).is_err());
    assert!(launches.calls().is_empty());

    // Once nothing holds it, the same silence is a dead lane. A child
    // another test thread forked can carry the open description until
    // it execs, so the check waits on the condition itself.
    drop(lock);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
        if plan["action"] == "revive" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the lock never came free: {plan}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_takeover_or_turnover_marker_blocks_rather_than_launching() {
    // `run-headless` exits 0 at once on a marker, so a launch here
    // would read as a revive that did nothing and a restore would
    // count the lane back.
    for (state, remedy) in [
        ("interactive", "agentctl handback lead"),
        ("turnover", "agentctl turnover lead"),
    ] {
        let fixture = Fixture::new();
        dead_headless(&fixture);
        let manager = fixture.manager();
        let mut record = manager.load("lead").unwrap();
        record.extra.get_mut("headless").unwrap()["takeover"] = json!({
            "schema": "agentctl-headless-takeover/v1", "state": state, "tab": "w1:t3",
        });
        manager.save(&record).unwrap();
        let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

        let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
        assert_eq!(plan["action"], "blocked", "{state}: {plan}");
        assert!(
            plan["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains(remedy)),
            "{state}: {plan}"
        );
        assert!(
            manager.revive("lead", false, None, TIMEOUT).is_err(),
            "{state}"
        );
        assert!(launches.calls().is_empty(), "{state}");
    }
}

#[test]
fn a_headless_revive_without_a_slot_makes_no_wrkslots_calls() {
    // The mirror of `revive_without_a_slot_makes_no_wrkslots_calls`:
    // the slot manager stands exactly where resolution would find it,
    // and a slotless lane never consults it on either run.
    let fixture = Fixture::new();
    let (_, _, calls) = headless_slot_project(&fixture);
    dead_headless(&fixture);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(fixture.root.join("bin/wrkslots"));
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

    assert_eq!(
        manager.revive("lead", true, None, TIMEOUT).unwrap()["action"],
        "revive"
    );
    let result = manager.revive("lead", false, None, TIMEOUT).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert!(result.get("slot_owner").is_none(), "{result}");
    assert_eq!(launches.calls(), ["lead"]);
    assert!(
        !calls.exists() || fs::read_to_string(&calls).unwrap().is_empty(),
        "a slotless headless revive never consults wrkslots"
    );
}

#[test]
fn revive_all_and_a_recorded_only_revive_come_through_the_headless_branch() {
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    let report = manager.revive_all(false, TIMEOUT).unwrap();
    assert_eq!(report["revived"], 1, "{report}");
    assert_eq!(report["blocked"], 0, "{report}");
    assert_eq!(launches.calls(), ["lead"]);

    // The wrapper session is the recorded conversation, so a
    // recorded-only revive has one to resume and discovers nothing.
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let session = manager.load("lead").unwrap().headless_session().unwrap();
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    let result = manager.revive_recorded_only("lead", TIMEOUT).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(
        manager.load("lead").unwrap().headless_session().unwrap(),
        session
    );
    assert_eq!(launches.calls(), ["lead"]);
}

#[test]
fn a_fresh_revive_never_marks_a_headless_record() {
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let error = manager
        .mark_fresh_revive("lead", "the operator asked for a fresh revive (--fresh)")
        .unwrap_err()
        .to_string();
    assert!(error.contains("agentctl turnover lead"), "{error}");
    assert!(
        crate::subagents::revive::fresh_revive(&manager.load("lead").unwrap()).is_none(),
        "the refusal lands before the mark exists"
    );
    assert_eq!(manager.revive_unresumable_reason("lead").unwrap(), None);
}

/// Move `lead`'s directory into the archive as a retire would, and
/// return where it sits.
fn archive_headless(fixture: &Fixture) -> PathBuf {
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.lifecycle = "stopped".to_owned();
    manager.save(&record).unwrap();
    let archive = fixture.root.join("registry/archive");
    fs::create_dir_all(&archive).unwrap();
    let archived = archive.join(format!("lead-{}", record.token));
    fs::rename(manager.directory("lead").unwrap(), &archived).unwrap();
    archived
}

#[test]
fn an_archived_headless_lane_revives_and_a_blocked_one_refuses_before_the_rename() {
    // This path used to rename the record back, mark it running, and
    // only then learn that no headless revive existed, which left a
    // dead running record behind the refusal.
    let fixture = Fixture::new();
    dead_slotted_headless(&fixture);
    let manager = fixture.manager();
    let old = manager.load("lead").unwrap();
    let session = old.headless_session().unwrap();
    let archived = archive_headless(&fixture);
    crate::headless::control::write_stop_marker(&archived, "stop-request").unwrap();
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

    let plan = manager
        .revive_archived("lead", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert_eq!(plan["slot"], "lane1", "{plan}");
    assert!(archived.exists() && launches.calls().is_empty(), "{plan}");

    let result = manager
        .revive_archived("lead", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let new = manager.load("lead").unwrap();
    assert_eq!(new.lifecycle, "running");
    assert_eq!(new.token, old.token);
    assert_eq!(new.headless_session().unwrap(), session);
    assert_eq!(new.slot.as_deref(), Some("lane1"));
    assert_eq!(launches.calls(), ["lead"]);
    assert!(
        !crate::headless::control::stop_marker_present(&manager.directory("lead").unwrap())
            .unwrap()
    );

    // A lane that can't come back stays archived, with no live record
    // standing in its name.
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.extra.get_mut("headless").unwrap()["takeover"] = json!({
        "schema": "agentctl-headless-takeover/v1", "state": "interactive", "tab": "w1:t3",
    });
    manager.save(&record).unwrap();
    let archived = archive_headless(&fixture);
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    assert_eq!(
        manager
            .revive_archived("lead", true, None, TIMEOUT)
            .unwrap()["action"],
        "blocked"
    );
    assert!(manager
        .revive_archived("lead", false, None, TIMEOUT)
        .is_err());
    assert!(archived.exists(), "the record wasn't renamed back");
    assert!(
        manager.record_absent("lead").unwrap()
            && agent::read_private_json(&archived.join("agent.json")).unwrap()["lifecycle"]
                == "stopped",
        "no dead running record stands, and the archive is untouched"
    );
    assert!(launches.calls().is_empty());
}

#[test]
fn a_shell_only_slot_manager_survives_in_the_record_and_a_configured_one_isnt_pinned() {
    // #3328 review: only the starting shell knew this manager, so a
    // revive from a timer or restore had nothing to prove the slot
    // with. The record carries it now, and the revive below runs with
    // no variable, no test seam and no team copy to fall back on.
    let fixture = Fixture::new();
    let (project, _, calls) = headless_slot_project(&fixture);
    let shell = fixture.root.join("shell-only");
    fs::create_dir_all(&shell).unwrap();
    let script = shell.join("wrkslots");
    fs::rename(fixture.root.join("bin/wrkslots"), &script).unwrap();
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &project,
            headless_start(Some(SlotLaunch {
                slot: "lane1".to_owned(),
                project: Some(project.clone()),
                executable: Some(script.clone()),
                ..SlotLaunch::default()
            })),
        )
        .unwrap();
    assert_eq!(
        manager.load("lead").unwrap().extra["headless"]["wrkslots_bin"],
        json!(script.display().to_string())
    );
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    let before = fs::read_to_string(&calls).unwrap();
    let result = manager.revive("lead", false, None, TIMEOUT).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(launches.calls(), ["lead"]);
    assert!(
        fs::read_to_string(&calls).unwrap().len() > before.len(),
        "the recorded manager answered the slot proof"
    );

    // The plan and the remedy reach that manager too (#3328 review).
    // Both resolved the project, so a shell-only lane's live plan read
    // ownership unverified and the `rebind-slot` a failed bind told
    // the operator to run couldn't find a manager at all. There's
    // still no variable, seam or team copy here, so only the pin can
    // answer either call.
    fs::write(fixture.root.join("headless-slot-owner"), "222").unwrap();
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "skip", "{plan}");
    assert_eq!(plan["slot_owner"], "already-owned", "{plan}");
    let bound = manager.rebind_slot("lead").unwrap();
    assert_eq!(bound["action"], "transferred", "{bound}");
    assert_eq!(bound["owner_pid"], 222, "{bound}");
    let logged = fs::read_to_string(&calls).unwrap();
    assert!(logged.contains("transfer-owner lane1"), "{logged}");

    // A hand-edited pin refuses by name rather than falling through to
    // a manager that might keep a different slot under this name.
    let mut record = manager.load("lead").unwrap();
    record.extra.get_mut("headless").unwrap()["wrkslots_bin"] = json!("relative/wrkslots");
    manager.save(&record).unwrap();
    // The fake wrapper the revive launched still serves, so judge the
    // proof itself: that's what every relaunch asks first.
    let error = manager
        .prove_recorded_headless_slot(&record)
        .unwrap_err()
        .to_string();
    assert!(error.contains("wrkslots_bin"), "{error}");
    assert!(error.contains("absolute"), "{error}");
    // The remedy refuses the same way, and the plan leaves ownership
    // unverified by name instead of asking somebody else.
    let error = manager.rebind_slot("lead").unwrap_err().to_string();
    assert!(error.contains("wrkslots_bin"), "{error}");
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert!(
        plan["slot_owner"]["owed"]
            .as_str()
            .is_some_and(|reason| reason.contains("wrkslots_bin")),
        "{plan}"
    );

    // A team manager isn't pinned, since the project's own choice
    // shouldn't freeze into every lane it started.
    let fixture = Fixture::new();
    let (project, _, _) = headless_slot_project(&fixture);
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &project,
            headless_start(Some(SlotLaunch {
                slot: "lane1".to_owned(),
                project: Some(project.clone()),
                ..SlotLaunch::default()
            })),
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert!(
        record.extra["headless"].get("wrkslots_bin").is_none(),
        "{record:?}"
    );
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    assert_eq!(
        manager.revive("lead", false, None, TIMEOUT).unwrap()["revived"],
        true
    );
    assert_eq!(launches.calls(), ["lead"]);
}

#[test]
fn slot_ownership_follows_the_child_the_wrapper_names_not_the_pin() {
    // The pin is pid 777 in every case, as it stays until a spawn
    // rewrites it; the wrapper names pid 999 as its child. Only the
    // slot's owner moves, and the answer has to move with it. The
    // third case is #3328's reused pid: the child holds the number a
    // dead owner generation still carries, which a pid comparison
    // called already-owned while no bind had ever landed.
    for (owner, state, settled) in [
        ("999", "live", true),
        ("777", "live", false),
        ("999", "dead", false),
        ("999", "indeterminate", false),
    ] {
        let fixture = Fixture::new();
        dead_slotted_headless(&fixture);
        let manager = fixture.manager();
        let mut record = manager.load("lead").unwrap();
        record.harness_identity = Some(headless_identity(HEADLESS_NEW_BOOT, 777));
        manager.save(&record).unwrap();
        fs::write(fixture.root.join("headless-slot-owner"), owner).unwrap();
        fs::write(fixture.root.join("headless-slot-owner-state"), state).unwrap();
        super::headless::serve_fake_wrapper(
            &manager.directory("lead").unwrap(),
            json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 999,
                   "session": record.headless_session().unwrap(), "wrapper_pid": 4242}),
        );
        let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
        if settled {
            assert_eq!(
                plan["slot_owner"], "already-owned",
                "{owner}/{state}: {plan}"
            );
        } else {
            assert!(
                plan["slot_owner"]["owed"].as_str().is_some_and(
                    |reason| reason.contains("999") && reason.contains("rebind-slot lead")
                ),
                "{owner}/{state}: {plan}"
            );
            if owner == "999" {
                assert!(
                    plan["slot_owner"]["owed"]
                        .as_str()
                        .is_some_and(|reason| reason.contains(&format!("owner_state {state}"))),
                    "{owner}/{state}: {plan}"
                );
            }
        }
    }
}

#[test]
fn a_wrapper_that_names_no_session_blocks_instead_of_reading_alive() {
    // Only one side names a session here, so nothing ties the socket's
    // answer to this record. A real wrapper always names its session;
    // an answer without one can't prove the lane came back.
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    super::headless::serve_fake_wrapper(
        &manager.directory("lead").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 999,
               "wrapper_pid": 4242}),
    );
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    let plan = manager.revive("lead", true, None, TIMEOUT).unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("session")),
        "{plan}"
    );
    assert!(manager.revive("lead", false, None, TIMEOUT).is_err());
    assert!(launches.calls().is_empty());
}

#[test]
fn a_revive_after_a_block_drops_the_reboot_hold_when_it_rebinds() {
    // Restore held this slot and then couldn't revive the lane at all,
    // so no transfer ever ran. The operator clears the block and
    // revives by hand; the bind that follows has to drop the hold,
    // because nothing else knows it's there. The fake launch spawns no
    // real harness, so the bind runs through `rebind_slot` — the
    // wrapper's spawn bind and this one share `bind_slot_owner`.
    let fixture = Fixture::new();
    let (_, calls) = dead_slotted_headless(&fixture);
    let manager = fixture.manager();
    let hold = fixture.root.join("headless-slot-hold");
    fs::write(&hold, "reboot: agent lead waits for agentctl restore").unwrap();
    let mut record = manager.load("lead").unwrap();
    record.extra.get_mut("headless").unwrap()["takeover"] = json!({
        "schema": "agentctl-headless-takeover/v1", "state": "interactive", "tab": "w1:t3",
    });
    manager.save(&record).unwrap();
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    assert_eq!(
        manager.revive("lead", true, None, TIMEOUT).unwrap()["action"],
        "blocked"
    );
    assert!(hold.exists(), "a blocked lane keeps its hold");

    let mut record = manager.load("lead").unwrap();
    record
        .extra
        .get_mut("headless")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("takeover");
    manager.save(&record).unwrap();
    assert_eq!(
        manager.revive("lead", false, None, TIMEOUT).unwrap()["revived"],
        true
    );
    assert_eq!(launches.calls(), ["lead"]);
    let bound = manager.rebind_slot("lead").unwrap();
    assert_eq!(bound["action"], "transferred", "{bound}");
    assert!(!hold.exists(), "the reboot hold is gone");
    let calls = fs::read_to_string(&calls).unwrap();
    assert!(calls.contains("unhold lane1"), "{calls}");
}

/// One pending pane revive journal for `name`, private as the journal
/// scan requires. No launch this build makes writes one beside a
/// headless record, which is exactly why it has to block.
pub(super) fn pane_journal(fixture: &Fixture, name: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = fixture.root.join("registry/.revives");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("oldtoken.json");
    fs::write(
        &path,
        json!({
            "schema": "agentctl-revive/v1", "name": name,
            "old_token": "oldtoken", "new_token": "newtoken",
            "phase": "launching", "started_at": 1.0,
            "old_directory_device": 1, "old_directory_inode": 2,
            "new_directory_device": 1, "new_directory_inode": 3,
            "old_record_sha256": "a".repeat(64),
            "stopped_record_sha256": "b".repeat(64),
            "ready_record_sha256": null,
            "proof": {"kind": "missing", "pane_id": "w1:p1", "tab_id": "w1:t1",
                      "workspace_id": "w1", "cwd": fixture.root,
                      "terminal_id": null, "reported_agent": null,
                      "reported_session_agent": null, "reported_session_value": null,
                      "shell": null, "shell_executable": null},
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn an_archived_headless_lane_with_a_pane_journal_refuses_before_the_rename() {
    // The journal check lived only in the live revive, so this path
    // renamed the record back, marked it running, and only then met
    // the refusal — the dead running record the archived judgement
    // exists to prevent.
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let archived = archive_headless(&fixture);
    pane_journal(&fixture, "lead");
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

    let plan = manager
        .revive_archived("lead", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("pane revive")),
        "{plan}"
    );
    let error = manager
        .revive_archived("lead", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("pane revive"), "{error}");
    assert!(archived.exists(), "the record wasn't renamed back");
    // Raw, not `load`: the journal this test staged refuses the
    // name whatever stands there, so a refused load would pass
    // beside exactly the dead running record being ruled out.
    assert!(
        manager.record_absent("lead").unwrap()
            && agent::read_private_json(&archived.join("agent.json")).unwrap()["lifecycle"]
                == "stopped",
        "no dead running record stands, and the archive is untouched"
    );
    assert!(launches.calls().is_empty());
}

#[test]
fn a_crash_on_either_side_of_an_archived_rename_retries_to_a_finished_revive() {
    // The judged running record lands in the archive before the
    // rename, so neither crash leaves the live `stopped` record a
    // save after the rename stranded. Both branches run both
    // checkpoints through their real routes: the headless one
    // launches its wrapper itself, and the interactive one hands a
    // restored record to the journalled revive.
    for point in ["archive-running", "archive-restored"] {
        let fixture = Fixture::new();
        dead_headless(&fixture);
        let manager = fixture.manager();
        let old = manager.load("lead").unwrap();
        let archived = archive_headless(&fixture);
        crate::headless::control::write_stop_marker(&archived, "stop-request").unwrap();
        let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

        super::super::revive::fail_once(point);
        let error = manager
            .revive_archived("lead", false, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(error.contains(point), "{error}");
        assert!(launches.calls().is_empty(), "nothing launched at {point}");
        if point == "archive-running" {
            assert!(
                manager.record_absent("lead").unwrap(),
                "no live directory stands yet"
            );
            let standing = agent::read_private_json(&archived.join("agent.json")).unwrap();
            assert_eq!(standing["lifecycle"], "running", "{standing}");
            assert_eq!(standing["token"], old.token, "{standing}");
        } else {
            assert!(!archived.exists(), "the archive became the live record");
            let standing = manager.read_record("lead").unwrap();
            assert_eq!(standing.lifecycle, "running");
            assert_eq!(standing.token, old.token);
            assert!(
                crate::headless::control::stop_marker_present(&manager.directory("lead").unwrap())
                    .unwrap(),
                "the crash fell before the recorded stop cleared"
            );
        }

        let result = manager
            .revive_archived("lead", false, None, TIMEOUT)
            .unwrap();
        assert_eq!(result["revived"], true, "the rerun finished it: {result}");
        assert_eq!(launches.calls(), ["lead"], "one launch, on the rerun");
        let new = manager.load("lead").unwrap();
        assert_eq!(
            (new.lifecycle.as_str(), &new.token),
            ("running", &old.token)
        );
        assert!(
            !crate::headless::control::stop_marker_present(&manager.directory("lead").unwrap())
                .unwrap(),
            "the live revive cleared the stop the crash left"
        );
    }

    for point in ["archive-running", "archive-restored"] {
        let fixture = Fixture::new();
        fixture
            .client
            .fresh_presentations
            .store(true, Ordering::Relaxed);
        fixture.client.report_session.store(true, Ordering::Relaxed);
        fixture
            .manager()
            .start(
                "worker",
                &fixture.root,
                StartOptions {
                    harness: "codex".to_owned(),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        let manager = fixture.manager();
        let old = manager.load("worker").unwrap();
        let stopped = manager.stop("worker").unwrap();
        let archived = PathBuf::from(stopped["archive"].as_str().unwrap());
        kill_owned(&fixture, &old);
        let launches = fixture.client.environments.lock().unwrap().len();

        super::super::revive::fail_once(point);
        let error = manager
            .revive_archived("worker", false, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(error.contains(point), "{error}");
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            launches,
            "nothing launched at {point}"
        );
        if point == "archive-running" {
            assert!(manager.record_absent("worker").unwrap());
            let standing = agent::read_private_json(&archived.join("agent.json")).unwrap();
            assert_eq!(standing["lifecycle"], "running", "{standing}");
            assert_eq!(standing["token"], old.token, "{standing}");
        } else {
            assert!(!archived.exists(), "the archive became the live record");
            let standing = manager.read_record("worker").unwrap();
            assert_eq!(
                (standing.lifecycle.as_str(), &standing.token),
                ("running", &old.token)
            );
        }

        let result = manager
            .revive_archived("worker", false, None, TIMEOUT)
            .unwrap();
        assert_eq!(result["revived"], true, "the rerun finished it: {result}");
        let new = manager.load("worker").unwrap();
        assert_eq!(new.lifecycle, "running");
        assert_ne!(new.token, old.token, "the revive minted its generation");
        // `revived_from`, not `former_tokens`: `succeed` keeps a
        // former token only while an edge or the designation names
        // it, or earlier ones were already kept, and this lane
        // stands alone in its registry. The lineage every revive
        // records is the one to assert here.
        assert_eq!(new.extra["revived_from"], old.token, "the old generation");
        assert!(
            new.former_tokens().is_empty(),
            "no edge named the old token, so none was kept"
        );
    }
}

#[test]
fn a_refused_archived_rename_puts_the_judged_bytes_back() {
    // A queue a delivery recreated at the destination holds no
    // record, so the archive still judges as the lane to restore —
    // and then blocks the rename itself. That failure is one this
    // process saw, unlike a crash, so the archive gets the exact
    // bytes the judgement read back rather than keeping a running
    // record nobody asked it to hold. The digest matters as much as
    // the lifecycle: a stale retirement may have pinned those bytes.
    let fixture = Fixture::new();
    dead_headless(&fixture);
    let manager = fixture.manager();
    let archived = archive_headless(&fixture);
    let judged = fs::read(archived.join("agent.json")).unwrap();
    let destination = manager.directory("lead").unwrap();
    agent::create_private_directory(&destination, "test orphan queue", false, false).unwrap();
    let queue = destination.join("queue");
    agent::create_private_directory(&queue, "test orphan queue", false, false).unwrap();
    fs::write(queue.join("pending.json"), b"{}\n").unwrap();
    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());

    let error = manager
        .revive_archived("lead", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("exact bytes this revive judged"), "{error}");
    assert_eq!(
        fs::read(archived.join("agent.json")).unwrap(),
        judged,
        "the archive is byte for byte what it was"
    );
    assert!(
        queue.join("pending.json").exists(),
        "the queue wasn't touched"
    );
    assert!(launches.calls().is_empty());

    // Clear the destination as an operator would, and the same
    // revive finishes, because the rollback left nothing to repair.
    fs::remove_dir_all(&destination).unwrap();
    let result = manager
        .revive_archived("lead", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(launches.calls(), ["lead"]);
}

#[test]
fn a_refused_wrapper_launch_errors_and_leaves_the_lane_reviving() {
    // The fake's error arm: a unit that won't start, a binary that
    // isn't there. The revive has to error rather than report a lane
    // back, and it must leave nothing behind that wedges the retry.
    let fixture = Fixture::new();
    dead_slotted_headless(&fixture);
    let manager = fixture.manager();
    let old = manager.load("lead").unwrap();
    let directory = manager.directory("lead").unwrap();
    {
        let launches =
            super::headless::pretend_wrapper_launch(super::headless::FakeWrapperLaunch {
                error: Some("the headless wrapper unit failed to start".to_owned()),
                ..super::headless::FakeWrapperLaunch::default()
            });
        let error = manager
            .revive("lead", false, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(error.contains("failed to start"), "{error}");
        assert_eq!(launches.calls(), ["lead"]);
    }
    let record = manager.load("lead").unwrap();
    assert_eq!(record.token, old.token);
    assert_eq!(record.lifecycle, "running");
    assert_eq!(record.harness_identity, old.harness_identity);
    assert!(
        !crate::headless::control::socket_path(&directory).exists(),
        "no wrapper came up"
    );
    assert!(!fixture.root.join("registry/.revives").exists());
    assert_eq!(
        manager.revive("lead", true, None, TIMEOUT).unwrap()["action"],
        "revive",
        "the retry still plans a revive"
    );

    let launches = super::headless::pretend_wrapper_launch(spawned_wrapper());
    assert_eq!(
        manager.revive("lead", false, None, TIMEOUT).unwrap()["revived"],
        true
    );
    assert_eq!(launches.calls(), ["lead"]);
}

fn standing_restart(fixture: &Fixture, file_token: &str, document: Value) -> PathBuf {
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test restart journals", false, false).unwrap();
    let path = restarts.join(format!("{file_token}.json"));
    agent::atomic_json(&path, &document).unwrap();
    path
}

fn ordinary_journal(old: &AgentRecord, phase: &str) -> Value {
    json!({"schema": "agentctl-restart/v1", "name": "worker", "old_token": old.token.clone(),
           "session": "sess-1", "phase": phase, "started_at": 0.0})
}

#[test]
fn a_plain_restart_refuses_a_departure_fresh_and_resumed() {
    use crate::subagents::coordination::write_departure;
    let (fixture, old) = live_muse_worker();
    write_departure(&fixture.root.join("registry"), "worker", &old.token).unwrap();
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("the restart refused") && error.contains("departing"),
        "{error}"
    );
    assert!(!fixture
        .root
        .join(format!("registry/.restarts/{}.json", old.token))
        .exists());

    let (fixture, old) = recoverable("muse", true);
    let journal = standing_restart(&fixture, &old.token, ordinary_journal(&old, "exited"));
    let journal_before = fs::read(&journal).unwrap();
    write_departure(&fixture.root.join("registry"), "worker", &old.token).unwrap();
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("departing"), "{error}");
    assert_eq!(fs::read(&journal).unwrap(), journal_before);
    assert_eq!(fixture.manager().load("worker").unwrap().token, old.token);
}

#[test]
fn the_stale_sweep_takes_ordinary_journals_and_leaves_a_switch() {
    let (fixture, old) = recoverable("muse", true);
    let stale = standing_restart(
        &fixture,
        "worker-stale",
        json!({
            "schema": "agentctl-restart/v1", "name": "worker", "old_token": "worker-stale",
            "session": "sess-0", "phase": "exited", "started_at": 0.0}),
    );
    let switch = standing_restart(
        &fixture,
        "worker-earlier",
        json!({
            "schema": "agentctl-restart/v1", "name": "worker", "token": "worker-earlier",
            "session": "fresh", "phase": "exited",
            "harness_switch": {"from": "muse", "harness": "codex", "profile": null, "session": "fresh"}}),
    );
    let switch_before = fs::read(&switch).unwrap();
    let stale_before = fs::read(&stale).unwrap();
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    // The switch fenced the restart, and a refusal sweeps nothing
    // (#3437 loser retirement): the strict reader already skips a
    // stale ordinary journal beside a live record, so deleting one
    // ahead of this fence would be a second mutation no field
    // reports. Both files stand byte for byte.
    assert!(error.contains("interrupted harness switch"), "{error}");
    assert_eq!(fs::read(&stale).unwrap(), stale_before);
    assert_eq!(fs::read(&switch).unwrap(), switch_before);
    assert_eq!(fixture.manager().load("worker").unwrap().token, old.token);

    // The claim's sweep is the one that takes it, once a restart
    // actually proceeds: with the switch gone the stale ordinary
    // journal neither fences the restart nor outlives it.
    fs::remove_file(&switch).unwrap();
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert!(
        !stale.exists(),
        "the claim left the stale journal: {result}"
    );
}

#[test]
fn a_departure_landing_during_the_idle_wait_refuses_before_exit() {
    use crate::subagents::coordination::write_departure;
    let (fixture, old) = live_muse_worker();
    let journal = fixture
        .root
        .join(format!("registry/.restarts/{}.json", old.token));
    let hook_journal = journal.clone();
    let registry = fixture.root.join("registry");
    let token = old.token.clone();
    let landed = Arc::new(AtomicBool::new(false));
    let hook_landed = Arc::clone(&landed);
    *fixture.client.on_read.lock().unwrap() = Some(Box::new(move || {
        // Gated on the planned journal: earlier reads belong to the
        // preflight, and a marker there would only prove the claim.
        if !hook_journal.exists() || hook_landed.swap(true, Ordering::SeqCst) {
            return;
        }
        write_departure(&registry, "worker", &token).unwrap();
    }));
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(landed.load(Ordering::SeqCst), "the screen read never ran");
    assert!(
        error.contains("the restart refused") && error.contains("departing"),
        "{error}"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap()["phase"],
        "planned"
    );
    assert!(!fixture
        .client
        .runs
        .lock()
        .unwrap()
        .iter()
        .any(|run| run.contains("/exit")));
}

#[test]
fn bare_revive_refuses_what_the_loose_reader_let_through_and_supersedes_a_departure() {
    use crate::subagents::coordination::{read_departures, write_departure};
    for (kind, needle) in [
        (
            "exiting",
            "agent 'worker' has an interrupted restart in its exiting phase",
        ),
        (
            "handoff",
            "agent 'worker' has an interrupted harness switch in its handoff phase",
        ),
        // The retirement judgement reads this lane's scope strictly
        // before the stranger fence, so its richer refusal answers
        // instead of main's bare `invalid restart journal`: the
        // masked path, why it can't be used, and how a person clears
        // it, with the custody damage beside it. It fails closed on
        // exactly the same file, and the switch-damage tests assert
        // this same wording.
        ("malformed", "can't be used (it isn't JSON"),
    ] {
        let (fixture, old) = recoverable("muse", true);
        match kind {
            "exiting" => {
                standing_restart(&fixture, &old.token, ordinary_journal(&old, "exiting"));
            }
            // Same harness on both sides: comparing harnesses waved
            // this past the loose reader.
            "handoff" => {
                standing_restart(
                    &fixture,
                    &old.token,
                    json!({
                        "schema": "agentctl-restart/v1", "name": "worker", "token": old.token.clone(),
                        "session": "fresh", "phase": "handoff",
                        "harness_switch": {"from": "muse", "harness": "muse",
                                           "profile": null, "session": "fresh"}}),
                );
            }
            _ => {
                let path = standing_restart(&fixture, &old.token, json!({}));
                fs::write(&path, "{no").unwrap();
            }
        }
        let manager = fixture.manager();
        let error = manager
            .revive("worker", false, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(error.contains(needle), "{kind}: {error}");
        assert!(
            !journal_path(&fixture, &old).exists(),
            "{kind}: a revive journal was minted"
        );
        assert_eq!(manager.load("worker").unwrap().token, old.token, "{kind}");
        if kind == "malformed" {
            assert!(
                error.contains(&crate::subagents::token_marker(&old.token))
                    && error.contains("move it aside")
                    && error.contains("may stand unnamed"),
                "{error}"
            );
            assert!(!error.contains(&old.token), "{error}");
            let plan = manager.revive("worker", true, None, TIMEOUT).unwrap();
            assert_eq!(plan["action"], "blocked", "{plan}");
            assert!(plan["reason"].as_str().unwrap().contains(needle), "{plan}");
            assert!(
                plan["orphan_custody_damage"]
                    .to_string()
                    .contains("couldn't be read"),
                "{plan}"
            );
            assert_eq!(
                fs::read(
                    fixture
                        .root
                        .join(format!("registry/.restarts/{}.json", old.token))
                )
                .unwrap(),
                b"{no",
                "a refusal moved the malformed journal"
            );
        }
    }
    // A departure alone is superseded, deliberately, and the
    // amendment clears it.
    let (fixture, old) = recoverable("muse", true);
    write_departure(&fixture.root.join("registry"), "worker", &old.token).unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_ne!(fixture.manager().load("worker").unwrap().token, old.token);
    assert!(read_departures(&fixture.root.join("registry"))
        .markers
        .is_empty());
}

#[test]
fn bare_revive_leaves_a_pending_revive_beside_its_restart_to_the_rerun() {
    let (fixture, old) = live_muse_worker();
    fixture
        .client
        .fail_ready_once
        .store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .is_err());
    let restart = fixture
        .root
        .join(format!("registry/.restarts/{}.json", old.token));
    assert!(restart.exists() && journal_path(&fixture, &old).exists());
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("revive refused")
            && error.contains("interrupted restart in its exited phase"),
        "{error}"
    );
    assert!(
        restart.exists() && journal_path(&fixture, &old).exists(),
        "the bare revive finished or abandoned somebody else's journal"
    );
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert!(!restart.exists() && !journal_path(&fixture, &old).exists());
}

// Owner 358: a fresh revive is taught before its old queue reaches it.

fn orientation_text() -> String {
    crate::orientation::render(
        Some("worker"),
        None,
        &crate::orientation::default_markers(),
        false,
    )
}

fn queue_old_prompt(fixture: &Fixture, id: &str, text: &str) {
    let queue = fixture.root.join("registry/agents/worker/queue/inbox");
    agent::create_private_directory(&queue, "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join(format!("{id}.json")),
        &json!({"id": id, "text": text,
                "queued_at": agent_queue::queue::unix_seconds() - 10.0}),
    )
    .unwrap();
}

#[test]
fn a_fresh_revive_orients_alone_before_the_carried_queue() {
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(result["orientation"]["delivered"], true, "{result}");
    assert_eq!(result["queued_delivered"], json!(["m-1"]), "{result}");
    // Typed order is the point: the old work never reaches an
    // untaught conversation, although its queued_at is older.
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text(), "queued prompt m-1".to_owned()]
    );

    // The resumed revive beside it types its queue and nothing else.
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert!(result.get("orientation").is_none(), "{result}");
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["queued prompt m-1"]);
}

#[test]
fn an_interrupted_fresh_revive_still_orients_on_the_rerun() {
    // The journal carries the fresh start, so a crash after launch
    // doesn't lose the teaching. A journal an older build wrote has
    // no such field, and its stopped record's mark answers instead.
    for legacy_journal in [false, true] {
        let (fixture, old) = recoverable("claude", false);
        queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
        fixture
            .manager()
            .mark_fresh_revive("worker", "the operator asked for a fresh revive")
            .unwrap();
        super::super::revive::fail_once("launched");
        assert!(fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .is_err());
        let path = journal_path(&fixture, &old);
        let mut journal: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(
            journal["fresh"]["session"].as_str().is_some(),
            "the journal names no fresh start: {journal}"
        );
        if legacy_journal {
            journal.as_object_mut().unwrap().remove("fresh");
            agent::atomic_json(&path, &journal).unwrap();
        }
        let result = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(result["revived"], true, "legacy={legacy_journal}: {result}");
        assert_eq!(
            *fixture.client.runs.lock().unwrap(),
            [orientation_text(), "queued prompt m-1".to_owned()],
            "legacy={legacy_journal}"
        );
    }
}

#[test]
fn an_auto_fresh_muse_lane_is_oriented_and_told_it_started_fresh() {
    // The notice the old plan set as a brief nothing sent: this test
    // fails on the old code for the notice alone.
    let (fixture, mut old) = recoverable("muse", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    no_sessions(&mut old);
    old.launch_spec = None;
    fixture.manager().save(&old).unwrap();
    let typed = Arc::new(Mutex::new(Vec::<String>::new()));
    for hook in [&fixture.client.on_paste, &fixture.client.on_run] {
        let typed = Arc::clone(&typed);
        // One list for both transports, in the order they happened.
        // Concatenating the fake's two vectors would put every paste
        // ahead of every run whatever the drain actually did.
        *hook.lock().unwrap() = Some(Box::new(move |text: &str| {
            typed.lock().unwrap().push(text.to_owned());
        }));
    }
    let (_store, _store_guard) = pretend_muse_store(&fixture);
    *fixture.client.muse_editor.lock().unwrap() = Some(
        super::herdr_compatibility::MuseEditor::new("Launch overrides", false, None),
    );
    let result = match fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
    {
        Ok(result) => result,
        Err(error) => panic!(
            "{error}\ncandidate: {}\njournal: {}",
            fs::read_to_string(stage_path(&fixture, &old).join("agent.json")).unwrap_or_default(),
            fs::read_to_string(journal_path(&fixture, &old)).unwrap_or_default()
        ),
    };
    assert_eq!(result["revived"], true, "{result}");
    assert!(
        result["orientation"]["notice_message_id"]
            .as_str()
            .is_some(),
        "{result}"
    );
    let typed = typed.lock().unwrap().clone();
    let orientation_at = typed
        .iter()
        .position(|text| text.contains("Run agentctl orientation to read this again."))
        .unwrap_or_else(|| panic!("no orientation typed: {typed:?}"));
    let notice_at = typed
        .iter()
        .position(|text| text.contains("restarted fresh after an outage"))
        .unwrap_or_else(|| panic!("no auto-fresh notice typed: {typed:?}"));
    let carried_at = typed
        .iter()
        .position(|text| text.contains("queued prompt m-1"))
        .unwrap_or_else(|| panic!("no carried prompt typed: {typed:?}"));
    assert!(
        orientation_at < notice_at && notice_at < carried_at,
        "teaching, then notice, then the old queue: {typed:?}"
    );
    // Only the teaching is an orientation. The notice tells the lane
    // to continue its previous task, so it's a brief and real work,
    // as restore's fresh prompt and a switch brief are.
    for (key, kind) in [
        ("message_id", "orientation"),
        ("notice_message_id", "brief"),
    ] {
        let id = result["orientation"][key].as_str().unwrap();
        let stored = agent::read_private_json(
            &fixture
                .root
                .join(format!("registry/agents/worker/queue/processed/{id}.json")),
        )
        .unwrap();
        assert_eq!(stored["send_kind"], kind, "{key}: {stored}");
    }
}

fn queue_old_ordered(fixture: &Fixture, id: &str, text: &str, order: Value) {
    queue_old_prompt(fixture, id, text);
    let path = fixture
        .root
        .join(format!("registry/agents/worker/queue/inbox/{id}.json"));
    let mut document = agent::read_private_json(&path).unwrap();
    document["delivery_order"] = order;
    agent::atomic_json(&path, &document).unwrap();
}

#[test]
fn a_refusing_pane_leaves_the_teaching_barrier_and_the_carried_queue_whole() {
    // The failure MUST 1 names: the teaching used to go through a
    // send after the journal, so a pane that wouldn't take it lost it
    // for good while the carried queue drained untaught. The crash
    // checkpoint puts the pane in its refusing state for the rerun's
    // drain alone, as a dialog opening during the launch would.
    let (fixture, old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_ordered(
        &fixture,
        "old-teach",
        "the old conversation's teaching",
        json!({"kind": "barrier", "sequence": 0}),
    );
    fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    super::super::revive::fail_once("queue-carried");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    assert!(journal_path(&fixture, &old).exists(), "the journal stands");
    *fixture.client.status.lock().unwrap() = Some("blocked".to_owned());
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["orientation"]["state"], "pending", "{result}");
    assert_eq!(result["orientation"]["delivered"], false, "{result}");
    assert!(
        fixture.client.runs.lock().unwrap().is_empty(),
        "nothing typed past the barrier: {:?}",
        fixture.client.runs.lock().unwrap()
    );
    let queue = fixture.root.join("registry/agents/worker/queue");
    // The old teaching was set aside by name, so it can't hold this
    // conversation, and the carried work is held by the new barrier.
    assert!(queue.join("cancelled/old-teach.json").exists(), "{result}");
    assert_eq!(agent::receipt(&queue, "m-1").unwrap().0["state"], "held");
    // The pane frees, and one ordinary drain types teaching first.
    *fixture.client.status.lock().unwrap() = None;
    let drained = fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .unwrap();
    assert_eq!(drained.pending, Vec::<String>::new(), "{drained:?}");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text(), "queued prompt m-1".to_owned()]
    );
}

#[test]
fn a_paused_fresh_lane_gets_its_teaching_queued_and_drains_nothing() {
    let (fixture, mut old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    old.paused = true;
    fixture.manager().save(&old).unwrap();
    fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["orientation"]["state"], "pending", "{result}");
    assert_eq!(result["queued_drain"]["outcome"], "paused", "{result}");
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    let queue = fixture.root.join("registry/agents/worker/queue");
    let id = result["orientation"]["message_id"].as_str().unwrap();
    let stored = agent::read_private_json(&queue.join(format!("inbox/{id}.json"))).unwrap();
    assert_eq!(
        stored["delivery_order"],
        json!({"kind": "barrier", "sequence": 0})
    );
    assert!(stored.get("sender_agent").is_none(), "{stored}");
    // Resuming drains the teaching before the carried work.
    fixture.manager().pause("worker", false).unwrap();
    fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .unwrap();
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text(), "queued prompt m-1".to_owned()]
    );
}

#[test]
fn a_crash_after_the_teaching_queued_finishes_the_same_journal_once() {
    let (fixture, old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    super::super::revive::fail_once("orientation-queued");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    assert!(journal_path(&fixture, &old).exists(), "the journal stands");
    let queue = fixture.root.join("registry/agents/worker/queue");
    let queued = fs::read_dir(queue.join("inbox"))
        .unwrap()
        .filter_map(|entry| {
            entry
                .ok()
                .map(|e| e.file_name().to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        queued.len(),
        1,
        "the teaching alone, before the carry: {queued:?}"
    );
    assert!(queued[0].starts_with("orientation-"), "{queued:?}");
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["orientation"]["delivered"], true, "{result}");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text(), "queued prompt m-1".to_owned()],
        "taught once, carried once"
    );
}

#[test]
fn a_resumed_revive_carries_a_pending_teaching_instead_of_reminting_it() {
    // A barrier that never landed belongs to this same conversation,
    // which still hasn't been taught. The revive adds no second one.
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_ordered(
        &fixture,
        "orientation-standing",
        &orientation_text(),
        json!({"kind": "barrier", "sequence": 0}),
    );
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert!(result.get("orientation").is_none(), "{result}");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text(), "queued prompt m-1".to_owned()]
    );
    let queue = fixture.root.join("registry/agents/worker/queue");
    assert!(queue.join("processed/orientation-standing.json").exists());
}

#[test]
fn an_interrupted_auto_fresh_revive_keeps_its_notice_and_its_order() {
    // Only the journal knows this revive is auto-fresh, since the old
    // record carries no mark. A crash after launch mustn't lose the
    // notice, the teaching, or their order against the old queue.
    let (fixture, mut old) = recoverable("muse", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    no_sessions(&mut old);
    old.launch_spec = None;
    fixture.manager().save(&old).unwrap();
    let (_store, _store_guard) = pretend_muse_store(&fixture);
    *fixture.client.muse_editor.lock().unwrap() = Some(
        super::herdr_compatibility::MuseEditor::new("Launch overrides", false, None),
    );
    let typed = Arc::new(Mutex::new(Vec::<String>::new()));
    for hook in [&fixture.client.on_paste, &fixture.client.on_run] {
        let typed = Arc::clone(&typed);
        *hook.lock().unwrap() = Some(Box::new(move |text: &str| {
            typed.lock().unwrap().push(text.to_owned());
        }));
    }
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    let journal: Value =
        serde_json::from_slice(&fs::read(journal_path(&fixture, &old)).unwrap()).unwrap();
    assert!(journal["fresh"]["notice"].as_str().is_some(), "{journal}");
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["orientation"]["delivered"], true, "{result}");
    assert_eq!(result["orientation"]["notice_delivered"], true, "{result}");
    let typed = typed.lock().unwrap().clone();
    let at = |needle: &str| {
        typed
            .iter()
            .position(|text| text.contains(needle))
            .unwrap_or_else(|| panic!("nothing typed {needle:?}: {typed:?}"))
    };
    assert!(
        at("Run agentctl orientation") < at("restarted fresh after an outage")
            && at("restarted fresh after an outage") < at("queued prompt m-1"),
        "{typed:?}"
    );
}

#[test]
fn a_fresh_restart_whose_teaching_hasnt_landed_keeps_its_barrier() {
    // The fresh mark rides the record, and the lane is paused, so the
    // teaching queues as its barrier and nothing drains. The barrier
    // is the fence: the restart journal stood under the old token and
    // fenced nothing, so it goes, and the re-arm notice queues behind
    // the teaching instead of vanishing into a refused send.
    let (fixture, mut old) = live_muse_worker();
    old.paused = true;
    old.extra.insert(
        "fresh_revive".to_owned(),
        json!({"schema": "agentctl-fresh-revive/v1", "session": "sess-fresh-358",
               "reason": "the operator asked for a fresh conversation"}),
    );
    fixture.manager().save(&old).unwrap();
    // The restarted Muse sits at an idle composer, so the drain
    // after the resume can prove what it typed.
    *fixture.client.muse_editor.lock().unwrap() = Some(
        super::herdr_compatibility::MuseEditor::new("Launch overrides", false, None),
    );
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["orientation"]["state"], "pending", "{result}");
    assert_eq!(result["orientation"]["delivered"], false, "{result}");
    assert!(
        result["notes"].to_string().contains("not delivered"),
        "{result}"
    );
    assert!(
        !fixture
            .root
            .join("registry/.restarts")
            .join(format!("{}.json", old.token))
            .exists(),
        "the restart journal promised a fence it wasn't: {result}"
    );
    assert_eq!(result["notified"], true, "{result}");
    let queue = fixture.root.join("registry/agents/worker/queue");
    let notice = fs::read_dir(queue.join("inbox"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with("restart-"))
        .unwrap_or_else(|| panic!("no re-arm notice queued for the resume: {result}"));
    let notice = notice.trim_end_matches(".json");
    assert_eq!(
        agent::receipt(&queue, notice).unwrap().0["state"],
        "held",
        "the notice waits behind the teaching"
    );
    assert_eq!(result["drain"]["outcome"], "paused", "{result}");
    // Resuming drains the teaching first and the re-arm notice
    // behind it, each once: neither was lost to the journal's
    // removal and neither types twice.
    let typed = fixture.client.literal_pastes.lock().unwrap().len();
    fixture.manager().pause("worker", false).unwrap();
    let drained = fixture
        .manager()
        .drain(
            "worker",
            agent::DrainOptions {
                ready_timeout: Duration::from_secs(30),
                deliver_while_working: true,
                ..agent::DrainOptions::default()
            },
        )
        .unwrap();
    assert_eq!(drained.delivered.len(), 2, "{drained:?}");
    let runs: Vec<String> = fixture.client.literal_pastes.lock().unwrap()[typed..]
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    let at = |needle: &str| {
        runs.iter()
            .position(|text| text.contains(needle))
            .unwrap_or_else(|| panic!("nothing typed {needle:?}: {runs:?}"))
    };
    assert!(
        at("Run agentctl orientation") < at("You were restarted in place"),
        "{runs:?}"
    );
    assert_eq!(
        runs.iter()
            .filter(|text| text.contains("You were restarted in place"))
            .count(),
        1,
        "{runs:?}"
    );
}

#[test]
fn a_plain_restart_names_the_barrier_holding_its_queue() {
    // The blocked sentence reached the carried drains and both
    // bare-handoff drains, and missed this one. A plain restart
    // drops the wrapper's `queued_drain`, and its own report kept
    // only delivered, pending and an outcome that reads `pending`
    // either way, so work a failed barrier holds looked like
    // ordinary pending work with no cancel named. No race reaches
    // this: an ordinary restart keeps the old conversation's
    // order, barrier and all.
    let (fixture, mut old) = recoverable("muse", false);
    old.session_agent = Some("muse".to_owned());
    old.session_value = Some("sess-1".to_owned());
    fixture.manager().save(&old).unwrap();
    *fixture.client.muse_editor.lock().unwrap() = Some(
        super::herdr_compatibility::MuseEditor::new("Launch overrides", false, None),
    );
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    let queue = fixture.root.join("registry/agents/worker/queue");
    agent::create_private_directory(&queue.join("failed"), "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join("failed/teach-1.json"),
        &json!({"id": "teach-1", "text": "the teaching",
                "queued_at": agent_queue::queue::unix_seconds() - 3600.0,
                "delivery_attempts": 3,
                "delivery_error": "the paste may have been submitted",
                "delivery_order": {"kind": "barrier", "sequence": 0}}),
    )
    .unwrap();
    agent::atomic_json(
        &queue.join("failed/teach-1.json.error"),
        &json!({"error": "the paste may have been submitted"}),
    )
    .unwrap();

    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["drain"]["delivered"], json!([]), "{result}");
    assert_eq!(result["drain"]["pending"], json!(["m-1"]), "{result}");
    assert_eq!(result["drain"]["cancelled"], json!([]), "{result}");
    assert_eq!(result["drain"]["quarantined"], json!([]), "{result}");
    // The stable spelling both packages share, not the enum's
    // debug form: Python's drain has always read `pending` here.
    assert_eq!(result["drain"]["outcome"], "pending", "{result}");
    assert_eq!(result["queued_pending"], json!(["m-1"]), "{result}");
    let blocked = result["drain"]["blocked"].as_str().unwrap_or_default();
    assert!(
        blocked.contains("m-1 waits for barrier prompt teach-1")
            && blocked.contains("cancel verb always releases it"),
        "the restart didn't name the hold and its escape: {result}"
    );
    assert_eq!(agent::receipt(&queue, "m-1").unwrap().0["state"], "held");
    assert!(
        !fixture
            .root
            .join("registry/.restarts")
            .join(format!("{}.json", old.token))
            .exists(),
        "a blocked drain isn't damage a journal stands over: {result}"
    );

    // The escape the sentence names is the one that works: the
    // held prompt and the re-arm notice behind it drain in order.
    fixture
        .manager()
        .cancel_message("worker", "teach-1", "the operator set it aside")
        .unwrap();
    let drained = fixture
        .manager()
        .drain(
            "worker",
            agent::DrainOptions {
                ready_timeout: Duration::from_secs(30),
                deliver_while_working: true,
                ..agent::DrainOptions::default()
            },
        )
        .unwrap();
    assert_eq!(drained.blocked, None, "{drained:?}");
    assert!(
        drained.delivered.contains(&"m-1".to_owned()),
        "the cancel didn't release the held prompt: {drained:?}"
    );
    assert!(
        fixture
            .client
            .literal_pastes
            .lock()
            .unwrap()
            .iter()
            .any(|(_, text)| text.contains("queued prompt m-1")),
        "the held prompt never typed"
    );
}

#[test]
fn a_paused_queue_that_wont_read_keeps_the_restart_journal() {
    // A paused lane not draining isn't damage, but a queue nobody
    // can judge is. The wrapper answered `pending: []` for it and
    // the restart's own paused arm copied that swallow, so damage
    // landing between the two drains removed the journal and sent
    // the re-arm notice over a queue no read had judged. Both arms
    // name the error now: the wrapper as its drain error, and the
    // restart by keeping its journal for the rerun.
    let (fixture, mut old) = live_muse_worker();
    old.paused = true;
    fixture.manager().save(&old).unwrap();
    *fixture.client.muse_editor.lock().unwrap() = Some(
        super::herdr_compatibility::MuseEditor::new("Launch overrides", false, None),
    );
    let queue = fixture.root.join("registry/agents/worker/queue");
    let inflight = queue.join("inflight");
    let held = queue.join("inflight-held");
    super::super::revive::act_once("restart-before-drain", move || {
        fs::rename(&inflight, &held).unwrap();
        fs::write(&inflight, "not a directory").unwrap();
    });
    let error = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("paused queue couldn't be read") && error.contains("journal remains"),
        "{error}"
    );
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", old.token));
    assert!(journal.is_file(), "the unreadable queue took the journal");
    assert!(
        !fs::read_dir(queue.join("inbox"))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name().to_string_lossy().starts_with("restart-")),
        "the re-arm notice crossed a queue nobody judged"
    );

    // Clearing the damage by hand lets a restart run cleanly
    // again, re-arm notice and all; the stale journal the error
    // kept is swept by that run rather than fencing it.
    fs::remove_file(queue.join("inflight")).unwrap();
    fs::rename(queue.join("inflight-held"), queue.join("inflight")).unwrap();
    let result = fixture
        .manager()
        .restart("worker", false, Duration::from_secs(30), TIMEOUT)
        .unwrap_or_else(|error| panic!("the restart after the damage cleared: {error}"));
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["drain"]["outcome"], "paused", "{result}");
    assert_eq!(result["drain"]["pending"], json!([]), "{result}");
    assert!(!journal.exists(), "the finished restart kept its journal");
    assert_eq!(result["notified"], true, "{result}");
    assert!(
        fs::read_dir(queue.join("inbox"))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name().to_string_lossy().starts_with("restart-")),
        "the rerun didn't queue the re-arm notice: {result}"
    );

    // The wrapper's own arm, on a bare revive where no restart
    // tail follows it to catch the damage.
    let (fixture, mut old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    old.paused = true;
    fixture.manager().save(&old).unwrap();
    let queue = fixture.root.join("registry/agents/worker/queue");
    let inflight = queue.join("inflight");
    let held = queue.join("inflight-held");
    super::super::revive::act_once("revive-before-queue-carry", move || {
        fs::rename(&inflight, &held).unwrap();
        fs::write(&inflight, "not a directory").unwrap();
    });
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert!(
        result["queued_drain_error"].is_string(),
        "a bare revive reported a clean paused drain over damage: {result}"
    );
    assert!(result.get("queued_drain").is_none(), "{result}");
    fs::remove_file(queue.join("inflight")).unwrap();
    fs::rename(queue.join("inflight-held"), queue.join("inflight")).unwrap();
    fixture.manager().pause("worker", false).unwrap();
    let drained = fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .unwrap();
    assert_eq!(drained.delivered, ["m-1"], "{drained:?}");
}

const ACKED: &str = "failed-archive-2026-12-16";

/// One failure `failed ack` already moved to a dated archive, sidecar
/// and all, in the old generation's queue.
fn queue_old_acknowledged(fixture: &Fixture, id: &str, text: &str, order: Option<Value>) {
    let lane = fixture
        .root
        .join(format!("registry/agents/worker/queue/{ACKED}"));
    agent::create_private_directory(&lane, "test queue lane", true, false).unwrap();
    let mut document = json!({
        "id": id, "text": text,
        "queued_at": agent_queue::queue::unix_seconds() - 3600.0,
        "delivery_attempts": 3,
        "delivery_error": "the paste may have been submitted",
    });
    if let Some(order) = order {
        document["delivery_order"] = order;
    }
    agent::atomic_json(&lane.join(format!("{id}.json")), &document).unwrap();
    agent::atomic_json(
        &lane.join(format!("{id}.json.error")),
        &json!({"error": "the paste may have been submitted"}),
    )
    .unwrap();
}

/// Every copy of `id` a queue holds, whatever directory it's in.
fn queue_copies(queue: &Path, id: &str) -> Vec<PathBuf> {
    let mut copies: Vec<PathBuf> = fs::read_dir(queue)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .map(|lane| lane.join(format!("{id}.json")))
                .filter(|path| path.is_file())
                .collect()
        })
        .unwrap_or_default();
    copies.sort();
    copies
}

/// Cancel `ids` in the old queue while a drain holds its delivery
/// lock, so the tombstone is all the cancel can write. That's the
/// shape a carry actually meets: an uncontended cancel settles the
/// item itself and consumes its own tombstone.
fn cancel_old_contended(fixture: &Fixture, ids: &[&str]) {
    let queue = fixture.root.join("registry/agents/worker/queue");
    let held = agent_queue::queue::lock_delivery(
        &queue,
        agent_queue::queue::directory_identity(&queue).unwrap(),
        &agent_queue::fsio::Blocking,
    )
    .unwrap();
    for id in ids {
        agent_queue::queue::cancel(&queue, id, "the operator set it aside").unwrap();
        assert!(
            queue.join(format!("cancel/{id}.json")).exists(),
            "{id} took no tombstone"
        );
    }
    drop(held);
}

#[test]
fn a_carry_leaves_a_spent_tombstone_behind_and_keeps_the_waiting_ones() {
    // The carry set a tombstoned prompt aside cancelled, and an
    // inflight one failed, and then copied every tombstone over
    // anyway. No drain had an item left to clear that tombstone
    // with, so the Python edition refused the new queue's sends and
    // drains for good.
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_prompt(&fixture, "hold-1", "hold the release");
    let old_queue = fixture.root.join("registry/agents/worker/queue");
    let inflight = old_queue.join("inflight");
    agent::create_private_directory(&inflight, "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &inflight.join("fly-1.json"),
        &json!({"id": "fly-1", "text": "maybe typed", "queued_at": 100.0}),
    )
    .unwrap();
    cancel_old_contended(&fixture, &["hold-1", "fly-1"]);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    let queue = fixture.root.join("registry/agents/worker/queue");
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["queued prompt m-1"]);
    assert_eq!(
        queue_copies(&queue, "hold-1"),
        [queue.join("cancelled/hold-1.json")],
        "{result}"
    );
    assert_eq!(
        queue_copies(&queue, "fly-1"),
        [queue.join("failed/fly-1.json")],
        "{result}"
    );

    // A fresh carry supersedes the old teaching, tombstone and all:
    // the cancelled copy is the whole of what comes over.
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_acknowledged(
        &fixture,
        "old-teach",
        "the old conversation's teaching",
        Some(json!({"kind": "barrier", "sequence": 0})),
    );
    cancel_old_contended(&fixture, &["old-teach"]);
    fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    let queue = fixture.root.join("registry/agents/worker/queue");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text(), "queued prompt m-1".to_owned()],
        "{result}"
    );
    assert_eq!(
        queue_copies(&queue, "old-teach"),
        [queue.join("cancelled/old-teach.json")],
        "{result}"
    );

    // The waiting ones still come over, and the barrier's proves it
    // by what the drain could do: the tombstone is the operator's
    // only release record, so the revive's drain settles it onto
    // the filing and types the work behind it, where dropping the
    // tombstone would have left that work held for good. An unknown
    // id keeps its tombstone too, since a later arrival is set
    // aside by it.
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_acknowledged(
        &fixture,
        "teach-1",
        "the teaching",
        Some(json!({"kind": "barrier", "sequence": 0})),
    );
    cancel_old_contended(&fixture, &["teach-1", "future-1"]);
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    let queue = fixture.root.join("registry/agents/worker/queue");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        ["queued prompt m-1"],
        "{result}"
    );
    let filing = agent::read_private_json(&queue.join(format!("{ACKED}/teach-1.json"))).unwrap();
    assert!(
        filing["delivery_order_released_at"].is_number(),
        "the release never reached the filing: {filing}"
    );
    assert_eq!(
        queue_copies(&queue, "future-1"),
        [queue.join("cancel/future-1.json")],
        "{result}"
    );
}

/// The teaching a crash left pending in the new queue, filed failed
/// in `lane` as a drain at the attempt bound would leave it.
fn file_queued_teaching_failed(queue: &Path, lane: &str) -> String {
    let name = fs::read_dir(queue.join("inbox"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with("orientation-"))
        .expect("the teaching queued before the crash");
    let mut document = agent::read_private_json(&queue.join("inbox").join(&name)).unwrap();
    document["delivery_attempts"] = json!(3);
    document["delivery_error"] = json!("out_of_attempts: the pane never took it");
    agent::create_private_directory(&queue.join(lane), "test queue lane", true, false).unwrap();
    agent::atomic_json(&queue.join(lane).join(&name), &document).unwrap();
    fs::remove_file(queue.join("inbox").join(&name)).unwrap();
    name.trim_end_matches(".json").to_owned()
}

/// The fresh teaching's identifier, from the session the journal
/// chose, for a crash that fell before anything queued it.
fn journal_teaching_id(fixture: &Fixture, old: &AgentRecord) -> String {
    use sha2::Digest;
    let journal: Value =
        serde_json::from_slice(&fs::read(journal_path(fixture, old)).unwrap()).unwrap();
    let session = journal["fresh"]["session"]
        .as_str()
        .expect("a fresh journal");
    format!(
        "orientation-{}",
        &format!("{:x}", sha2::Sha256::digest(session.as_bytes()))[..16]
    )
}

fn plant_failed_teaching(queue: &Path, id: &str) {
    agent::create_private_directory(&queue.join("failed"), "test queue lane", true, false).unwrap();
    agent::atomic_json(
        &queue.join(format!("failed/{id}.json")),
        &json!({
            "id": id, "text": orientation_text(),
            "queued_at": agent_queue::queue::unix_seconds() - 60.0,
            "delivery_attempts": 3,
            "delivery_error": "out_of_attempts: the pane never took it",
            "delivery_order": {"kind": "barrier", "sequence": 0},
        }),
    )
    .unwrap();
}

#[test]
fn cancelling_a_failed_teaching_inside_its_revive_journal_lets_the_rerun_finish() {
    // The circle this closes: finishing the journal errors on the
    // failed teaching and names cancel as the escape, but cancel
    // loaded the record first, and load refuses the pending revive
    // by naming the rerun that just errored. A dated archive is the
    // same filing, since acknowledging it released nothing.
    for lane in ["failed", ACKED] {
        let (fixture, old) = recoverable("claude", false);
        queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
        fixture
            .manager()
            .mark_fresh_revive("worker", "the operator asked for a fresh revive")
            .unwrap();
        super::super::revive::fail_once("orientation-queued");
        assert!(fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .is_err());
        let queue = fixture.root.join("registry/agents/worker/queue");
        let id = file_queued_teaching_failed(&queue, lane);
        let error = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("cancel it with the Rust edition's cancel verb"),
            "{lane}: {error}"
        );
        assert!(journal_path(&fixture, &old).exists(), "{lane}");
        let cancelled = fixture
            .manager()
            .cancel_message("worker", &id, "the operator set it aside")
            .unwrap_or_else(|error| panic!("{lane}: the named escape refused: {error}"));
        assert_eq!(cancelled["outcome"], "set_aside", "{lane}: {cancelled}");
        let result = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(result["orientation"]["state"], "failed", "{lane}: {result}");
        assert_eq!(
            *fixture.client.runs.lock().unwrap(),
            ["queued prompt m-1"],
            "{lane}: the carried work types once the operator answered the teaching"
        );
        assert!(!journal_path(&fixture, &old).exists(), "{lane}");
        let filing =
            agent::read_private_json(&queue.join(lane).join(format!("{id}.json"))).unwrap();
        assert!(
            filing["delivery_order_released_at"].is_number(),
            "{lane}: {filing}"
        );
    }
}

#[test]
fn a_published_revive_cancels_while_its_rerun_holds_the_lifecycle_lock() {
    // Publication is the token, not the phase: this checkpoint sits
    // between the directory move and the phase write, so the journal
    // still says `ready` with the candidate live. That directory
    // can't move again, so cancel needs no lifecycle lock even while
    // a rerun holds it, and the delivery lock alone serialises the
    // queue — free, it stamps the filing; held, it tombstones it.
    for contended in [false, true] {
        let (fixture, old) = recoverable("claude", false);
        queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
        fixture
            .manager()
            .mark_fresh_revive("worker", "the operator asked for a fresh revive")
            .unwrap();
        super::super::revive::fail_once("published");
        assert!(fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .is_err());
        let journal: Value =
            serde_json::from_slice(&fs::read(journal_path(&fixture, &old)).unwrap()).unwrap();
        assert_eq!(journal["phase"], "ready", "{journal}");
        let queue = fixture.root.join("registry/agents/worker/queue");
        let id = journal_teaching_id(&fixture, &old);
        plant_failed_teaching(&queue, &id);
        let manager = fixture.manager();
        let _lifecycle = manager.lock("worker").unwrap();
        let delivery = contended.then(|| {
            agent_queue::queue::lock_delivery(
                &queue,
                agent_queue::queue::directory_identity(&queue).unwrap(),
                &agent_queue::fsio::Blocking,
            )
            .unwrap()
        });
        let cancelled = manager
            .cancel_message("worker", &id, "the operator set it aside")
            .unwrap_or_else(|error| panic!("contended={contended}: {error}"));
        assert_eq!(
            cancelled["outcome"],
            if contended { "pending" } else { "set_aside" },
            "contended={contended}: {cancelled}"
        );
        drop(delivery);
        drop(_lifecycle);
        let result = fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap();
        assert_eq!(
            *fixture.client.runs.lock().unwrap(),
            ["queued prompt m-1"],
            "contended={contended}: {result}"
        );
        assert!(!journal_path(&fixture, &old).exists());
    }
}

#[test]
fn cancel_before_publication_defers_to_a_running_revive_and_then_works() {
    // Before publication the old directory is still going to move,
    // and the queue primitive creates directories recursively, so a
    // cancel that resolved the path first could tombstone a stray
    // queue and call it success. It takes the lifecycle lock without
    // waiting instead: a revive that's actually running defers it by
    // name, and a crashed one doesn't block the escape at all.
    let (fixture, old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_acknowledged(
        &fixture,
        "teach-1",
        "the teaching",
        Some(json!({ "kind": "barrier", "sequence": 0 })),
    );
    super::super::revive::fail_once("ready");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    let queue = fixture.root.join("registry/agents/worker/queue");
    let manager = fixture.manager();
    {
        let _lifecycle = manager.lock("worker").unwrap();
        let error = manager
            .cancel_message("worker", "teach-1", "the operator set it aside")
            .unwrap_err()
            .to_string();
        assert!(error.contains("rerun this cancel"), "{error}");
        assert!(
            !queue.join("cancel/teach-1.json").exists(),
            "a deferred cancel wrote a tombstone anyway"
        );
    }
    let cancelled = manager
        .cancel_message("worker", "teach-1", "the operator set it aside")
        .unwrap();
    assert_eq!(cancelled["outcome"], "set_aside", "{cancelled}");
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        ["queued prompt m-1"],
        "{result}"
    );
    let filing = agent::read_private_json(&queue.join(format!("{ACKED}/teach-1.json"))).unwrap();
    assert!(
        filing["delivery_order_released_at"].is_number(),
        "the stamp didn't carry: {filing}"
    );
}

#[test]
fn cancel_between_archive_and_publication_creates_nothing() {
    // The old generation is archived and the candidate isn't live
    // yet, so there's no queue to cancel in. The refusal names that
    // state rather than an unknown agent, and it mustn't recreate
    // the directory the revive is about to publish into.
    let (fixture, old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    super::super::revive::fail_once("archived");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    assert!(!fixture.root.join("registry/agents/worker").exists());
    let error = fixture
        .manager()
        .cancel_message("worker", "m-1", "the operator set it aside")
        .unwrap_err()
        .to_string();
    assert!(error.contains("mid-publication"), "{error}");
    assert!(!fixture.root.join("registry/agents/worker").exists());
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
}

#[test]
fn a_receipt_between_archive_and_publication_names_the_journal() {
    // The missing directory used to short-circuit to the archive
    // before any journal check, so work the rerun was about to carry
    // forward answered "yes, if still wanted: the recipient was
    // archived and this copy was never typed by a live drain" — an
    // invitation to duplicate it. A held document would invent the
    // prompt's existence instead, since the queue isn't under this
    // name, so the receipt refuses and names the rerun.
    let (fixture, old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    super::super::revive::fail_once("archived");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    assert!(!fixture.root.join("registry/agents/worker").exists());
    for id in ["m-1", "nope-1"] {
        let error = fixture
            .manager()
            .receipt("worker", id)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("cannot receipt prompt {id} for worker"))
                && error.contains("revive of 'worker' is incomplete")
                && error.contains("an archived copy can't answer for it"),
            "{error}"
        );
    }
    // The rerun is what makes the archive the wrong answer: it
    // carries the queue forward, and the receipt answers live then.
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true, "{result}");
    let (receipt, _) = fixture.manager().receipt("worker", "m-1").unwrap();
    assert_ne!(receipt["archived"], true, "{receipt}");
    assert!(
        matches!(
            receipt["state"].as_str(),
            Some("pending" | "held" | "delivered" | "inflight")
        ),
        "{receipt}"
    );
}

#[test]
fn a_tombstone_for_not_yet_carried_work_survives_the_carry() {
    // Gap 4's sweep meets this cancel from the other side. The work
    // still stands only in the archive, so a contended cancel in the
    // new queue can write nothing but its tombstone and answers
    // unknown. The carry then copies the prompt in beside that
    // tombstone, which makes it live before the closing sweep reads
    // it, and the revive's drain sets the prompt aside instead of
    // typing work the operator already withdrew.
    let (fixture, old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    super::super::revive::fail_once("orientation-queued");
    assert!(fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .is_err());
    let queue = fixture.root.join("registry/agents/worker/queue");
    assert!(
        queue_copies(&queue, "m-1").is_empty(),
        "nothing carried yet"
    );
    let held = agent_queue::queue::lock_delivery(
        &queue,
        agent_queue::queue::directory_identity(&queue).unwrap(),
        &agent_queue::fsio::Blocking,
    )
    .unwrap();
    let cancelled = fixture
        .manager()
        .cancel_message("worker", "m-1", "the operator set it aside")
        .unwrap();
    assert_eq!(cancelled["outcome"], "unknown", "{cancelled}");
    assert!(queue.join("cancel/m-1.json").exists());
    drop(held);
    let result = fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text()],
        "the withdrawn work typed anyway: {result}"
    );
    assert_eq!(
        queue_copies(&queue, "m-1"),
        [queue.join("cancelled/m-1.json")],
        "{result}"
    );
}

#[test]
fn an_acknowledged_barrier_carries_its_hold_and_a_fresh_revive_supersedes_it() {
    // Acknowledging a failed digest is tidying, not an operator's
    // word about the teaching. The carry used to read `failed/`
    // alone, so a barrier the ack had moved to a dated archive lost
    // its hold at the revive and the old queue typed untaught.
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_acknowledged(
        &fixture,
        "teach-1",
        "the teaching",
        Some(json!({"kind": "barrier", "sequence": 0})),
    );
    queue_old_acknowledged(&fixture, "old-failed", "an ordinary failure", None);
    queue_old_acknowledged(
        &fixture,
        "after-1",
        "a teaching behind a slash",
        Some(json!({"kind": "after", "id": "m-1"})),
    );
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    let queue = fixture.root.join("registry/agents/worker/queue");
    // Same-named archive, sidecar and all, and still holding: the
    // revive's own drain typed nothing behind it.
    assert!(
        queue.join(format!("{ACKED}/teach-1.json")).exists(),
        "{result}"
    );
    assert!(
        queue.join(format!("{ACKED}/teach-1.json.error")).exists(),
        "{result}"
    );
    assert_eq!(result["queued_pending"], json!(["m-1"]), "{result}");
    assert!(
        fixture.client.runs.lock().unwrap().is_empty(),
        "the ack released the hold: {:?}",
        fixture.client.runs.lock().unwrap()
    );
    let held = agent::receipt(&queue, "m-1").unwrap().0;
    assert_eq!(held["state"], "held", "{held}");
    assert!(
        held["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("teach-1"),
        "{held}"
    );
    // Only the barrier had force left. An ordinary acknowledged
    // failure, and a failed dependency, stay forensic.
    assert!(queue_copies(&queue, "old-failed").is_empty(), "{result}");
    assert!(queue_copies(&queue, "after-1").is_empty(), "{result}");
    // The Rust cancel verb is the operator's word that ends it, on
    // the archived copy itself, and the work behind it then types.
    fixture
        .manager()
        .cancel_message("worker", "teach-1", "the operator set it aside")
        .unwrap();
    let drained = fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .unwrap();
    assert_eq!(drained.delivered, ["m-1"], "{drained:?}");
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["queued prompt m-1"]);

    // A fresh conversation supersedes the same filing instead: the
    // old teaching mustn't hold or teach it, wherever the ack put it.
    let (fixture, _old) = recoverable("claude", false);
    queue_old_prompt(&fixture, "m-1", "queued prompt m-1");
    queue_old_acknowledged(
        &fixture,
        "old-teach",
        "the old conversation's teaching",
        Some(json!({"kind": "barrier", "sequence": 0})),
    );
    queue_old_acknowledged(&fixture, "old-failed", "an ordinary failure", None);
    fixture
        .manager()
        .mark_fresh_revive("worker", "the operator asked for a fresh revive")
        .unwrap();
    let result = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap();
    assert_eq!(result["orientation"]["delivered"], true, "{result}");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [orientation_text(), "queued prompt m-1".to_owned()]
    );
    let queue = fixture.root.join("registry/agents/worker/queue");
    assert_eq!(
        queue_copies(&queue, "old-teach"),
        [queue.join("cancelled/old-teach.json")],
        "{result}"
    );
    let aside = agent::read_private_json(&queue.join("cancelled/old-teach.json")).unwrap();
    assert_eq!(aside["cancel_reason"], "superseded", "{aside}");
    assert_eq!(
        aside["superseded_by"], result["orientation"]["message_id"],
        "{aside}"
    );
    assert!(queue_copies(&queue, "old-failed").is_empty(), "{result}");
}

#[test]
fn a_plain_restart_reports_a_null_orientation() {
    // A plain restart carries the orientation field too, null when
    // the revive taught nobody, so a reader never has to guess
    // whether an absent key means untaught or unreported.
    let (fixture, _old) = live_muse_worker();
    *fixture.client.muse_editor.lock().unwrap() = Some(
        super::herdr_compatibility::MuseEditor::new("Launch overrides", false, None),
    );
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(30),
            TIMEOUT,
            false,
            false,
            false,
        )
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["orientation"], Value::Null, "{result}");
    assert_eq!(result["notes"], json!([]), "{result}");

    // The fresh case the paused test beside this one can't reach.
    // A teaching already failed at the revive finish errors there
    // and keeps that journal, so this one has to file during the
    // restart itself: the fake's Muse pane can't take literal
    // input, and the revive drain quarantines the barrier as
    // possibly submitted. The restart's own drain and its re-arm
    // send then run against the filing, which is the combined path.
    let (fixture, mut old) = live_muse_worker();
    old.extra.insert(
        "fresh_revive".to_owned(),
        json!({"schema": "agentctl-fresh-revive/v1", "session": "sess-fresh-358",
               "reason": "the operator asked for a fresh conversation"}),
    );
    fixture.manager().save(&old).unwrap();
    let result = fixture
        .manager()
        .restart_stopping(
            "worker",
            false,
            Duration::from_secs(30),
            TIMEOUT,
            false,
            false,
            false,
        )
        .unwrap();
    assert_eq!(result["action"], "restarted", "{result}");
    assert_eq!(result["orientation"]["state"], "failed", "{result}");
    assert_eq!(result["orientation"]["delivered"], false, "{result}");
    let notes = result["notes"].to_string();
    assert!(notes.contains("is failed, not delivered"), "{result}");
    assert!(
        notes.contains("its barrier keeps everything behind it from typing first"),
        "{result}"
    );
    // The note names the failure itself, from the queue as it
    // stands after every drain, not a stale pre-drain reason.
    let queue = fixture.root.join("registry/agents/worker/queue");
    let id = result["orientation"]["message_id"].as_str().unwrap();
    let filed = agent::read_private_json(&queue.join(format!("failed/{id}.json"))).unwrap();
    let error = filed["delivery_error"].as_str().unwrap_or_default();
    assert!(!error.is_empty(), "{filed}");
    assert_eq!(result["orientation"]["reason"], error, "{result}");
    // The re-arm notice queued behind the filing and stayed there:
    // no drain this restart made typed past the barrier.
    let notice = fs::read_dir(queue.join("inbox"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with("restart-"))
        .unwrap_or_else(|| panic!("no re-arm notice queued behind the barrier: {result}"));
    let notice = notice.trim_end_matches(".json");
    let held = agent::receipt(&queue, notice).unwrap().0;
    assert_eq!(held["state"], "held", "{held}");
    assert!(
        held["reason"].as_str().unwrap_or_default().contains(id),
        "{held}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("restarted in place")),
        "the notice typed past a failed barrier: {:?}",
        fixture.client.runs.lock().unwrap()
    );
}
