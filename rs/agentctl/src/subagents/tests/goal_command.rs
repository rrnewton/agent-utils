//! A `/goal` command typed raw, as a chat request that is one asks for, is proved by the
//! harness's answer to it rather than by a user turn or a working state.
use super::herdr_compatibility::{Clock, MuseEditor};
use super::*;

fn quick() -> DrainOptions {
    DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_millis(50),
        ..DrainOptions::default()
    }
}

#[test]
fn a_muse_goal_command_is_pasted_whole_and_proved_by_muses_answer() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    *fixture.client.status.lock().unwrap() = Some("done".to_owned());
    *fixture.client.muse_editor.lock().unwrap() = Some(MuseEditor::new("YOLO", false, None));
    let command = "/goal ship the release and report back";
    let result = manager
        .send_identified_with_runtime("worker", command, quick(), "goal", &Clock::default())
        .unwrap();
    assert_eq!(result.delivered, ["goal"]);
    assert_eq!(
        *fixture.client.literal_pastes.lock().unwrap(),
        [(
            "owned".to_owned(),
            format!("{BRACKETED_PASTE_START}{command}{BRACKETED_PASTE_END}")
        )]
    );
    assert_eq!(
        *fixture.client.keys_sent.lock().unwrap(),
        [("owned".to_owned(), "Enter".to_owned())]
    );
    let screen = fixture
        .client
        .muse_editor
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .screen();
    assert!(screen.contains("◆ Goal set — ship the release and report back"));
}

#[test]
fn a_codex_goal_command_is_proved_by_its_goal_active_row() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    *fixture.client.screen_after_run.lock().unwrap() = Some(
        "• Goal active Objective: ship the release\n› Ask Codex to do anything\n  GPT · /work   \
         Pursuing goal (3s)\n"
            .to_owned(),
    );
    let manager = fixture.manager();
    let result = manager
        .send_identified_with_runtime(
            "worker",
            "/goal ship the release",
            quick(),
            "goal",
            &Clock::default(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["goal"]);
    assert_eq!(
        fixture
            .client
            .runs
            .lock()
            .unwrap()
            .last()
            .map(String::as_str),
        Some("/goal ship the release")
    );
}

/// The Codex Replace-goal picker as recorded (#1939), offering `objective`.
fn codex_picker(objective: &str) -> String {
    format!(
        "Replace goal?\nNew objective: {objective}\n› 1. Replace current goal  Set the new \
         objective and start it now\n2. Cancel  Keep the current goal\nPress enter to confirm \
         or esc to go back\n"
    )
}

#[test]
fn a_codex_goal_that_agentctl_sent_confirms_its_own_replacement_picker() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    *fixture.client.screen_after_run.lock().unwrap() = Some(codex_picker("ship the release"));
    *fixture.client.screen_after_enter.lock().unwrap() = Some(
        "• Goal active Objective: ship the release\n› Ask Codex to do anything\n  GPT · /work   \
         Pursuing goal (3s)\n"
            .to_owned(),
    );
    let manager = fixture.manager();
    let result = manager
        .send_identified_with_runtime(
            "worker",
            "/goal ship the release",
            quick(),
            "goal",
            &Clock::default(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["goal"]);
    // One Enter submits the command; the flow itself confirms the picker
    // it offered, because the offered goal is the one it sent.
    let keys: Vec<String> = fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, key)| key.clone())
        .collect();
    assert!(keys.contains(&"Enter".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"Escape".to_owned()), "{keys:?}");
}

#[test]
fn a_codex_picker_offering_another_goal_is_cancelled_never_confirmed() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    *fixture.client.screen_after_run.lock().unwrap() = Some(codex_picker("a different task"));
    let manager = fixture.manager();
    let error = manager
        .send_identified_with_runtime(
            "worker",
            "/goal ship the release",
            quick(),
            "goal",
            &Clock::default(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("not the one sent"), "{error}");
    let keys: Vec<String> = fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, key)| key.clone())
        .collect();
    assert!(keys.contains(&"Escape".to_owned()), "{keys:?}");
}

#[test]
fn a_picker_already_open_is_never_typed_over_nor_cancelled() {
    // #1939 D1: a picker already open before typing is refused before
    // anything is staged — typing "/goal X" plus Enter over it would
    // confirm Replace for the other goal. Whether it offers the sent
    // goal or another one, nothing is typed and no key is sent.
    for offered in ["ship the release", "a different task"] {
        let fixture = Fixture::new();
        fixture.start(None);
        *fixture.client.screen.lock().unwrap() = Some(codex_picker(offered));
        *fixture.client.screen_after_run.lock().unwrap() = Some(codex_picker(offered));
        let manager = fixture.manager();
        let outcome = manager.send_identified_with_runtime(
            "worker",
            "/goal ship the release",
            quick(),
            "goal",
            &Clock::default(),
        );
        assert!(
            fixture.client.runs.lock().unwrap().is_empty(),
            "typed over an open picker offering {offered}"
        );
        assert!(
            fixture.client.keys_sent.lock().unwrap().is_empty(),
            "sent keys over an open picker offering {offered}"
        );
        if let Err(error) = outcome {
            assert!(error.to_string().contains("already open"), "{error}");
        }
    }
}

#[test]
fn a_registered_goal_never_types_over_an_open_picker() {
    // #1939 D4: the registered-goal delivery path refuses the same
    // way, before typing, and confirms nothing.
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() = Some(codex_picker("a different task"));
    let manager = fixture.manager();
    let outcome = manager.goal("worker", Some("ship the release"), quick(), None);
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    if let Err(error) = outcome {
        assert!(error.to_string().contains("already open"), "{error}");
    }
    // Not staged, never filed as possibly submitted: the goal is
    // still pending for a later drain (#1939 review).
    let pending = manager.pending_prompts("worker").unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
}

#[test]
fn a_registered_codex_goal_is_proved_by_its_picker_or_answer() {
    // #1596 readback-composer-raw-clients: Codex echoes no /goal as a
    // user turn (`print_after` never, here). It opens the Replace-goal
    // picker (no composer under it) or prints a Goal active row, so
    // transcript-only read-back alone quarantined every registered
    // goal it took. That picker or a new answer proves this exact
    // inflight goal; staged composer text, another goal's picker, and
    // an answer already showing before typing prove nothing.
    let answer = "• Goal active Objective: finish this task\n› Ask Codex to do anything\n  \
                  GPT · /work   Pursuing goal (3s)\n";
    let idle = "› Ask Codex to do anything\n  GPT · /work\n";
    let cases = [
        (
            "picker",
            idle.to_owned(),
            codex_picker("finish this task"),
            true,
        ),
        ("answer", idle.to_owned(), answer.to_owned(), true),
        (
            "staged",
            idle.to_owned(),
            "» /goal finish this task\n\n  GPT default · /work/project\n".to_owned(),
            false,
        ),
        (
            "wrong-picker",
            idle.to_owned(),
            codex_picker("a different task"),
            false,
        ),
        ("old-answer", answer.to_owned(), answer.to_owned(), false),
    ];
    for (case, before, after, delivered) in cases {
        TEST_READBACK.with(|limit| limit.set(Some(Duration::ZERO)));
        let fixture = Fixture::new();
        fixture.use_pane(&format!("owned-1596-goal-{case}"));
        fixture.start(None);
        *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
        *fixture.client.screen.lock().unwrap() = Some(before);
        *fixture.client.screen_after_run.lock().unwrap() = Some(after);
        *fixture.client.screen_after_enter.lock().unwrap() = Some(answer.to_owned());
        fixture
            .client
            .fail_first_wait
            .store(case == "picker", Ordering::SeqCst);
        let outcome = fixture
            .manager()
            .goal("worker", Some("finish this task"), quick(), None);
        if delivered {
            let result = outcome.unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(result["delivery"], "delivered", "{case}: {result}");
            let expected: Vec<String> = if case == "picker" {
                vec!["Enter".to_owned()]
            } else {
                Vec::new()
            };
            assert_eq!(keys(&fixture), expected, "{case}");
        } else {
            let error = outcome.expect_err("unproven");
            assert!(
                error.to_string().contains("delivery is unproven"),
                "{case}: {error}"
            );
            assert!(keys(&fixture).is_empty(), "{case}");
        }
        assert_eq!(
            *fixture.client.runs.lock().unwrap(),
            ["/goal finish this task"],
            "{case}"
        );
    }
}

#[test]
fn a_pending_goal_codex_already_holds_is_done_never_retyped() {
    // #3180: the drain asks Codex before it types a pending registered
    // goal again. An exact native objective files it delivered with
    // nothing typed, whatever its status; every doubt types as before.
    let command = vec!["goal-transport".to_owned()];
    for (case, native) in [
        (
            "equal",
            Some(json!({"status": "active", "objective": "finish this task"})),
        ),
        (
            "paused",
            Some(json!({"status": "paused", "objective": "finish this task"})),
        ),
        (
            "different",
            Some(json!({"status": "active", "objective": "another task"})),
        ),
        ("absent", None),
    ] {
        let fixture = Fixture::new();
        fixture.use_pane(&format!("owned-3180-goal-{case}"));
        fixture.start(None);
        *fixture.client.screen.lock().unwrap() =
            Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
        *fixture.client.status.lock().unwrap() = Some("working".to_owned());
        let manager = fixture.manager();
        let _ = manager.goal("worker", Some("finish this task"), quick(), Some(&command));
        assert_eq!(
            manager.pending_prompts("worker").unwrap().len(),
            1,
            "{case}: the working pane must leave the goal pending"
        );
        let identifier = manager
            .load("worker")
            .unwrap()
            .goal_message_id
            .expect("registered goal id");
        *fixture.client.native_goal.lock().unwrap() = native;
        *fixture.client.status.lock().unwrap() = None;
        let drained = manager.drain("worker", quick()).unwrap();
        assert_eq!(
            drained.delivered,
            std::slice::from_ref(&identifier),
            "{case}"
        );
        // The transport that queued the goal is the one the drain asked.
        assert_eq!(
            *fixture.client.native_goal_commands.lock().unwrap(),
            std::slice::from_ref(&command),
            "{case}"
        );
        if matches!(case, "equal" | "paused") {
            assert!(fixture.client.runs.lock().unwrap().is_empty(), "{case}");
            assert!(keys(&fixture).is_empty(), "{case}");
            let document = queue_document(&manager, "processed", &identifier);
            assert_eq!(
                document["delivery_proof"], "native_goal",
                "{case}: {document}"
            );
            assert_eq!(
                document["delivery_evidence"],
                if case == "paused" {
                    "goal unchanged (native paused)"
                } else {
                    "goal unchanged (native active)"
                },
                "{case}: {document}"
            );
        } else {
            assert_eq!(
                *fixture.client.runs.lock().unwrap(),
                ["/goal finish this task"],
                "{case}"
            );
        }
        assert_eq!(
            manager.status("worker").unwrap()["goal_delivery"],
            "delivered",
            "{case}"
        );
    }
}

#[test]
fn a_working_pane_still_gets_its_own_replace_picker_confirmed() {
    // #3180: a lane already pursuing a goal reports working with the
    // picker open, so the wait must look for its own picker even when
    // the first working wait succeeded at once (`fail_first_wait` stays
    // off, unlike the picker case above).
    let fixture = Fixture::new();
    fixture.use_pane("owned-3180-working-picker");
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    *fixture.client.screen_after_run.lock().unwrap() = Some(format!(
        "{}  Pursuing goal (2h 3m)\n",
        codex_picker("finish this task")
    ));
    *fixture.client.screen_after_enter.lock().unwrap() = Some(
        "• Goal active Objective: finish this task\n› Ask Codex to do anything\n  \
         GPT · /work   Pursuing goal (3s)\n"
            .to_owned(),
    );
    let command = vec!["goal-transport".to_owned()];
    let result = fixture
        .manager()
        .goal("worker", Some("finish this task"), quick(), Some(&command))
        .unwrap();
    assert_eq!(result["delivery"], "delivered", "{result}");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        ["/goal finish this task"]
    );
    assert_eq!(keys(&fixture), ["Enter"]);
}

#[test]
fn answer_takes_a_narrow_replace_goal_picker() {
    // #3180: prompts names the Replace picker a narrow pane draws, its
    // option descriptions wrapped and its status row on its own, and
    // answer chooses in it through the guarded input. Classify alone
    // was the only proof before.
    let fixture = Fixture::new();
    fixture.use_pane("owned-3180-answer-picker");
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() = Some(
        "Replace goal?\nNew objective: finish this task and\nreport back\n\n\
         › 1. Replace current goal  Set the new\n      objective and start it now\n  \
         2. Cancel  Keep the current\n      goal\n\
         Press enter to confirm or esc to go back\n  Pursuing goal (2h 3m)\n"
            .to_owned(),
    );
    *fixture.client.screen_after_enter.lock().unwrap() =
        Some("• Working (2s • esc to interrupt)\n»\n  GPT default · /work/project\n".to_owned());
    let manager = fixture.manager();
    let prompts = manager.prompts("worker", None, false).unwrap();
    assert_eq!(prompts["state"], "blocking_question", "{prompts}");
    assert!(
        prompts["question"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("finish this task and report back")),
        "{prompts}"
    );
    let answered = manager
        .prompts("worker", Some((Some(1), None)), false)
        .unwrap();
    assert_eq!(answered["answered"], true, "{answered}");
    assert_eq!(keys(&fixture), ["Enter"]);
}

#[test]
fn the_registered_run_path_also_refuses_over_an_open_picker() {
    // #1939 (a): the non-runtime registered path (`run`, as opposed
    // to `run_with_runtime` above) refuses the same way, not staged.
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() = Some(codex_picker("a different task"));
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    let pane = record.pane_id.clone().unwrap();
    // Claim the registered goal the way a drain does: its inflight
    // message names this objective, so this run may type it.
    record
        .goal_messages
        .insert("m-1".to_owned(), "ship the release".to_owned());
    let queue = manager.queue("worker").unwrap();
    let inflight = queue.join("inflight");
    fs::create_dir_all(&inflight).unwrap();
    agent::atomic_json(
        &inflight.join("m-1.json"),
        &json!({"id": "m-1", "text": "/goal ship the release"}),
    )
    .unwrap();
    let client = WorkspaceClient {
        client: &fixture.client,
        record: &record,
        goal_objective: Mutex::new(None),
        custom_submission: Mutex::new(None),
        queue: Some(&queue),
        registry: None,
        check_prompt: false,
        expected_workspace: None,
        readback: None,
    };
    let error =
        <WorkspaceClient<'_, Fake> as AgentApi>::run(&client, &pane, "/goal ship the release")
            .unwrap_err();
    assert!(error.to_string().contains("already open"), "{error}");
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn an_ordinary_send_of_a_registered_objective_also_refuses_over_an_open_picker() {
    // #1939 (coordb): even the ordinary-send shape whose text IS a
    // registered objective — the one that bypasses the raw goal flow
    // by design — refuses not-staged over an open picker, so no
    // delivery can type plus Enter into it.
    let fixture = Fixture::new();
    fixture.start(None);
    let mut record = fixture.manager().load("worker").unwrap();
    record
        .goal_messages
        .insert("m-1".to_owned(), "ship the release".to_owned());
    fixture.manager().save(&record).unwrap();
    *fixture.client.screen.lock().unwrap() = Some(codex_picker("a different task"));
    let manager = fixture.manager();
    let error = manager
        .send("worker", "/goal ship the release", quick())
        .unwrap_err();
    assert!(error.to_string().contains("already open"), "{error}");
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    // Still pending for a later drain, never filed as submitted.
    assert_eq!(manager.pending_prompts("worker").unwrap().len(), 1);
}

#[test]
fn a_goal_command_with_no_answer_is_possibly_submitted_and_never_typed_again() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    let manager = fixture.manager();
    let runs = fixture.client.runs.lock().unwrap().len();
    let error = manager
        .send_identified_with_runtime("worker", "/goal clear", quick(), "goal", &Clock::default())
        .unwrap_err();
    assert!(error.to_string().contains("no answer"), "{error}");
    assert!(!matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(fixture.client.runs.lock().unwrap().len(), runs + 1);
    manager
        .drain_with_runtime("worker", quick(), &Clock::default())
        .unwrap();
    assert_eq!(fixture.client.runs.lock().unwrap().len(), runs + 1);
}

/// A started Muse worker whose editor has `goal` set, idle.
fn muse_with_goal<'a>(fixture: &'a Fixture, goal: &str) -> ManagedAgents<'a, Fake> {
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    *fixture.client.status.lock().unwrap() = Some("done".to_owned());
    let mut editor = MuseEditor::new("YOLO", false, None);
    editor.goal = Some(goal.to_owned());
    *fixture.client.muse_editor.lock().unwrap() = Some(editor);
    manager
}

fn keys(fixture: &Fixture) -> Vec<String> {
    fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, key)| key.clone())
        .collect()
}

fn editor<T>(fixture: &Fixture, read: impl Fn(&MuseEditor) -> T) -> T {
    read(fixture.client.muse_editor.lock().unwrap().as_ref().unwrap())
}

#[test]
fn the_goal_muse_already_has_is_kept_so_its_progress_is_not_reset() {
    let fixture = Fixture::new();
    let manager = muse_with_goal(&fixture, "ship the release");
    let result = manager
        .send_identified_with_runtime(
            "worker",
            "/goal ship the release",
            quick(),
            "goal",
            &Clock::default(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["goal"]);
    // Enter submits; Up selects Keep; Enter keeps; ctrl+u takes the command's text back out.
    assert_eq!(keys(&fixture), ["Enter", "Up", "Enter", "ctrl+u"]);
    assert!(editor(&fixture, |editor| editor.question.is_none()));
    assert_eq!(
        editor(&fixture, |editor| editor.staged().map(str::to_owned)),
        None
    );
    assert!(!editor(&fixture, MuseEditor::screen).contains("Goal set"));
    // The queue records the outcome for the chat bridge's reply.
    assert_eq!(
        manager.goal_outcome("worker", "goal"),
        (Some("goal unchanged (already active)".to_owned()), None)
    );
}

#[test]
fn a_different_goal_replaces_the_current_one_and_is_proved_by_goal_set() {
    let fixture = Fixture::new();
    let manager = muse_with_goal(&fixture, "an older objective");
    let result = manager
        .send_identified_with_runtime(
            "worker",
            "/goal ship the release",
            quick(),
            "goal",
            &Clock::default(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["goal"]);
    assert_eq!(keys(&fixture), ["Enter", "Enter"]);
    assert!(editor(&fixture, MuseEditor::screen).contains("◆ Goal set — ship the release"));
}

#[test]
fn a_question_that_names_another_objective_is_cancelled_never_left_open() {
    let fixture = Fixture::new();
    let manager = muse_with_goal(&fixture, "an older objective");
    fixture
        .client
        .muse_editor
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .question_shows = Some("something else entirely".to_owned());
    let error = manager
        .send_identified_with_runtime(
            "worker",
            "/goal ship the release",
            quick(),
            "goal",
            &Clock::default(),
        )
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("cancelled with Esc and the editor cleared"),
        "{message}"
    );
    assert!(message.contains("not the one sent"), "{message}");
    assert_eq!(keys(&fixture), ["Enter", "Escape", "ctrl+u"]);
    assert!(editor(&fixture, |editor| editor.question.is_none()));
    assert_eq!(
        editor(&fixture, |editor| editor.staged().map(str::to_owned)),
        None
    );
    assert_eq!(
        editor(&fixture, |editor| editor.goal.clone()).as_deref(),
        Some("an older objective")
    );
    let (answer, failure) = manager.goal_outcome("worker", "goal");
    assert_eq!(answer, None);
    assert!(failure.is_some_and(|failure| failure.contains("cancelled with Esc")));
    // Possibly submitted as far as the queue knows, so never typed again.
    manager
        .drain_with_runtime("worker", quick(), &Clock::default())
        .unwrap();
    assert_eq!(keys(&fixture).len(), 3);
}

/// The provenance a raw slash test queues under (#2838): a proved manager generation.
fn raw_provenance() -> RawSlashProvenance {
    RawSlashProvenance {
        sender: "coord".to_owned(),
        proof: "manager".to_owned(),
        sender_token: Some("tok".to_owned()),
    }
}

fn queue_document(manager: &ManagedAgents<'_, Fake>, phase: &str, id: &str) -> Value {
    agent::read_private_json(
        &manager
            .queue("worker")
            .unwrap()
            .join(phase)
            .join(format!("{id}.json")),
    )
    .unwrap()
}

#[test]
fn a_raw_codex_slash_is_typed_bare_once_and_proved_by_its_new_answer_row() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() =
        Some("• Earlier answer\n› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    *fixture.client.screen_after_run.lock().unwrap() = Some(
        "• Earlier answer\n› /compact\n• Context compacted\n› Ask Codex to do anything\n  \
         GPT · /work\n"
            .to_owned(),
    );
    let manager = fixture.manager();
    let result = manager
        .send_identified_raw_slash_with_runtime(
            "worker",
            "/compact",
            quick(),
            "raw-compact",
            &Clock::default(),
            &raw_provenance(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["raw-compact"]);
    // Bare, exactly once: no sender header reaches the composer.
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["/compact"]);
    assert_eq!(
        queue_document(&manager, "processed", "raw-compact")["slash_answer"],
        "Context compacted"
    );
}

#[test]
fn a_raw_slash_echoed_with_no_answer_is_possibly_submitted_and_never_typed_again() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    // The echo, a cleared composer and a moved footer clock: no new answer row.
    *fixture.client.screen_after_run.lock().unwrap() =
        Some("› /status\n› Ask Codex to do anything\n  GPT · /work   3s\n".to_owned());
    let manager = fixture.manager();
    let error = manager
        .send_identified_raw_slash_with_runtime(
            "worker",
            "/status",
            quick(),
            "raw-status",
            &Clock::default(),
            &raw_provenance(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("no answer"), "{error}");
    assert!(!matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["/status"]);
    assert_eq!(
        queue_document(&manager, "failed", "raw-status")["possibly_submitted"],
        true
    );
    // Neither a later drain nor a same-id resend types the command a second time.
    manager
        .drain_with_runtime("worker", quick(), &Clock::default())
        .unwrap();
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["/status"]);
    let resent = manager.send_identified_raw_slash_with_runtime(
        "worker",
        "/status",
        quick(),
        "raw-status",
        &Clock::default(),
        &raw_provenance(),
    );
    assert!(resent.is_err(), "{resent:?}");
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["/status"]);
}

#[test]
fn a_raw_goal_keeps_the_goal_proof_even_for_a_registered_objective() {
    let fixture = Fixture::new();
    fixture.start(None);
    // The objective `agentctl goal` registered for another message, whose native
    // path an unmarked send of this text would take with no goal proof.
    let mut record = fixture.manager().load("worker").unwrap();
    record
        .goal_messages
        .insert("m-1".to_owned(), "ship it".to_owned());
    fixture.manager().save(&record).unwrap();
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    *fixture.client.screen_after_run.lock().unwrap() = Some(
        "• Goal active Objective: ship it\n› Ask Codex to do anything\n  GPT · /work   \
         Pursuing goal (3s)\n"
            .to_owned(),
    );
    let manager = fixture.manager();
    let result = manager
        .send_identified_raw_slash_with_runtime(
            "worker",
            "/goal ship it",
            quick(),
            "raw-goal",
            &Clock::default(),
            &raw_provenance(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["raw-goal"]);
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["/goal ship it"]);
    assert_eq!(
        queue_document(&manager, "processed", "raw-goal")["goal_answer"],
        "Goal active Objective: ship it"
    );
}

#[test]
fn a_raw_slash_for_a_working_pane_holds_pending_untyped() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    *fixture.client.screen.lock().unwrap() =
        Some("› Ask Codex to do anything\n  GPT · /work\n".to_owned());
    let manager = fixture.manager();
    // Even a caller allowing delivery while working gets no typing: a raw slash
    // command is idle-gated in the queue.
    let outcome = manager.send_identified_raw_slash_with_runtime(
        "worker",
        "/compact",
        DrainOptions {
            deliver_while_working: true,
            ..quick()
        },
        "raw-working",
        &Clock::default(),
        &raw_provenance(),
    );
    if let Ok(result) = &outcome {
        assert!(result.delivered.is_empty(), "{outcome:?}");
    }
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    let pending = manager.pending_prompts("worker").unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "raw-working");
}

#[test]
fn a_raw_muse_slash_is_pasted_whole_and_proved_by_muses_answer_row() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    *fixture.client.status.lock().unwrap() = Some("done".to_owned());
    let mut editor = MuseEditor::new("YOLO", false, None);
    // Muse answers this command on a ◆ row of its own and prints no user turn.
    editor.model_unavailable = true;
    *fixture.client.muse_editor.lock().unwrap() = Some(editor);
    let result = manager
        .send_identified_raw_slash_with_runtime(
            "worker",
            "/model other-model",
            quick(),
            "raw-model",
            &Clock::default(),
            &raw_provenance(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["raw-model"]);
    assert_eq!(
        *fixture.client.literal_pastes.lock().unwrap(),
        [(
            "owned".to_owned(),
            format!("{BRACKETED_PASTE_START}/model other-model{BRACKETED_PASTE_END}")
        )]
    );
    assert_eq!(keys(&fixture), ["Enter"]);
    assert_eq!(
        queue_document(&manager, "processed", "raw-model")["slash_answer"],
        "model selection is not available for this session"
    );
}
