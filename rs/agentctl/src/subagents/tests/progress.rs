use super::*;

// Captured Codex screens, redacted; see testdata/harness-turns/README.md.
const CODEX_LONG: &str = include_str!("../../../testdata/harness-turns/codex-long-turn-queued.txt");
const CODEX_INTERRUPTED: &str =
    include_str!("../../../testdata/harness-turns/codex-interrupted-composer.txt");
const CODEX_AFTER: &str = include_str!("../../../testdata/harness-turns/codex-after-interrupt.txt");
const CLAUDE_WORKING: &str =
    include_str!("../../../testdata/harness-turns/claude-working-queued.txt");

fn start<'f>(fixture: &'f Fixture, harness: &str) -> ManagedAgents<'f, Fake> {
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: harness.to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    manager
}

/// A fake monotonic clock: time passes only when code sleeps on it, so a
/// deadline test neither races the host nor really waits (#2683 d6 MUST 2).
#[derive(Default)]
struct FakeClock(Mutex<Duration>);

impl FakeClock {
    fn at(at: Duration) -> Self {
        Self(Mutex::new(at))
    }
}

impl agent::AgentRuntime for FakeClock {
    fn monotonic(&self) -> Duration {
        *self.0.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.0.lock().unwrap() += duration;
    }
}

fn show(fixture: &Fixture, status: &str, screen: &str) {
    *fixture.client.status.lock().unwrap() = Some(status.to_owned());
    *fixture.client.screen.lock().unwrap() = Some(screen.to_owned());
}

fn pane(manager: &ManagedAgents<'_, Fake>) -> String {
    manager.load("worker").unwrap().pane_id.unwrap()
}

#[test]
fn status_shows_a_46_hour_turn_and_the_inputs_queued_behind_it() {
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    show(&fixture, "working", CODEX_LONG);
    let status = manager.status("worker").unwrap();
    assert_eq!(status["agent_status"], "working");
    let turn = &status["turn"];
    assert_eq!(turn["age_seconds"], 168_854.0, "{status}");
    assert_eq!(turn["harness_queued"], 4);
    assert_eq!(turn["harness_queue"], "codex-end-of-turn");
    assert_eq!(turn["undelivered"], 4);
    assert!(turn["summary"]
        .as_str()
        .unwrap()
        .starts_with("inside one turn for 46 h 54 m; 4 inputs queued"));
    let listed = manager.list().unwrap();
    assert_eq!(listed[0]["turn"]["harness_queued"], 4, "list shows it too");

    // An idle agent with nothing waiting has no turn to show.
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    assert!(manager.status("worker").unwrap().get("turn").is_none());
}

#[test]
fn a_pane_herdr_relabels_is_still_the_agent_while_its_pinned_harness_runs_there() {
    let fixture = Fixture::new();
    let manager = start(&fixture, "claude");
    let pane = pane(&manager);
    // Herdr re-detected the Claude Code pane as a finished Muse agent and dropped its name.
    fixture
        .client
        .launches
        .lock()
        .unwrap()
        .entry(pane.clone())
        .and_modify(|launch| launch.0 = "muse".to_owned());
    fixture
        .client
        .agent_get_missing
        .store(true, Ordering::Relaxed);
    show(&fixture, "done", CLAUDE_WORKING);
    let status = manager.status("worker").unwrap();
    assert_eq!(status["probe_error"], Value::Null, "{status}");
    assert_eq!(status["agent"], "claude");
    assert_eq!(
        status["agent_status"], "working",
        "the screen, not the wrong detector"
    );
    assert_eq!(status["turn"]["tokens"], 8_400);

    // Once the screen shows no running turn, the agent reads idle.
    show(
        &fixture,
        "done",
        "● All done.\n────\n❯\u{a0}\n────\n  ⏵⏵ auto mode on\n",
    );
    assert_eq!(manager.status("worker").unwrap()["agent_status"], "idle");

    // Without the pinned harness in the pane, the relabelled pane is not trusted.
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert(pane, 999);
    let status = manager.status("worker").unwrap();
    assert_eq!(status["agent_status"], "unknown", "{status}");
    assert!(status["probe_error"].is_string());
}

#[test]
fn a_name_gone_elsewhere_with_the_right_kind_stays_an_uncertain_identity() {
    let fixture = Fixture::new();
    let manager = start(&fixture, "claude");
    // Herdr still reports Claude Code in the pane, but `agent get` no longer finds the name:
    // that is not a misdetection, so the pinned process alone does not vouch for it.
    fixture
        .client
        .agent_get_missing
        .store(true, Ordering::Relaxed);
    show(&fixture, "working", CLAUDE_WORKING);
    let status = manager.status("worker").unwrap();
    assert_eq!(status["agent_status"], "unknown", "{status}");
    assert!(status["probe_error"]
        .as_str()
        .unwrap()
        .contains("agent_not_found"));
}

#[test]
fn interrupt_and_submit_presses_escape_then_enter_on_the_restored_queue() {
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    show(&fixture, "working", CODEX_AFTER);
    fixture.client.screens.lock().unwrap().extend([
        CODEX_LONG.to_owned(),
        CODEX_INTERRUPTED.to_owned(),
        CODEX_AFTER.to_owned(),
    ]);
    fixture.client.keys_sent.lock().unwrap().clear();
    let report = manager.interrupt_and_submit("worker").unwrap();
    let keys: Vec<String> = fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, key)| key.clone())
        .collect();
    assert_eq!(keys, ["Escape", "Enter"]);
    assert_eq!(report["interrupted"], true, "{report}");
    assert_eq!(report["submitted"], true);
    assert_eq!(report["queued_before"], 4);
    assert_eq!(
        report["detail"],
        "interrupted the turn after 46 h 54 m and submitted the 4 queued input(s) it put back in the input box"
    );
}

#[test]
fn enter_is_withheld_when_a_question_appears_after_escape_on_a_returned_draft() {
    // #2683 d10 SHOULD 1: Escape stops the turn and the harness puts its
    // queued input back in the composer, but that same screen now shows
    // a collapsed blocking question. The Enter meant for the returned
    // draft would answer the question, so the report is pressed but
    // not submitted and no Enter is sent.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-enter-blocked-2683");
    let manager = start(&fixture, "codex");
    let blocked_draft = CODEX_INTERRUPTED.replace(
        "» coordinator: answered",
        "shift+← to answer\n\n» coordinator: answered",
    );
    assert!(agent::screen_blocks_typing(Some("codex"), &blocked_draft));
    assert!(crate::turn_state::composer_draft(&blocked_draft).is_some());
    assert!(!crate::turn_state::read_screen(&blocked_draft).running);
    show(&fixture, "working", CODEX_AFTER);
    fixture.client.screens.lock().unwrap().extend([
        CODEX_LONG.to_owned(),
        blocked_draft,
        CODEX_AFTER.to_owned(),
    ]);
    fixture.client.keys_sent.lock().unwrap().clear();
    let report = manager.interrupt_and_submit("worker").unwrap();
    let keys: Vec<String> = fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, key)| key.clone())
        .collect();
    assert_eq!(keys, ["Escape"], "Enter was pressed at the question");
    assert_eq!(report["interrupted"], true, "{report}");
    assert_eq!(report["pressed"], true, "{report}");
    assert_eq!(report["submitted"], false, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("Enter was not pressed"),
        "{report}"
    );
    assert!(
        report["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("blocking question"),
        "{report}"
    );
}

#[test]
fn an_approval_prompt_or_a_draft_refuses_the_interrupt_with_nothing_pressed() {
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    let approval = CODEX_LONG.replace(
        "» Ask Codex to do anything",
        "Would you like to run the following command?\n  $ rm -rf target\n› 1. Yes",
    );
    let draft = CODEX_LONG.replace("» Ask Codex to do anything", "» half-typed operator note");
    for (screen, why) in [(approval, "approval prompt"), (draft, "draft")] {
        show(&fixture, "working", &screen);
        fixture.client.keys_sent.lock().unwrap().clear();
        let error = manager
            .interrupt_and_submit("worker")
            .unwrap_err()
            .to_string();
        assert!(error.contains(why), "{error}");
        assert!(fixture.client.keys_sent.lock().unwrap().is_empty(), "{why}");
    }
    // A running turn with nothing queued in the harness is left alone.
    show(&fixture, "working", CODEX_AFTER);
    fixture.client.keys_sent.lock().unwrap().clear();
    assert_eq!(
        manager.interrupt_and_submit("worker").unwrap()["interrupted"],
        false
    );
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn nothing_is_pressed_when_no_turn_runs_and_nothing_is_queued() {
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    fixture.client.keys_sent.lock().unwrap().clear();
    let report = manager.interrupt_and_submit("worker").unwrap();
    assert_eq!(report["interrupted"], false);
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn an_urgent_send_the_harness_takes_at_once_interrupts_nothing() {
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    fixture.client.keys_sent.lock().unwrap().clear();
    let result = manager
        .send_urgent(
            "worker",
            "switch to the crash work",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                working_timeout: Duration::from_millis(50),
                ..DrainOptions::default()
            },
            Some("urgent-1"),
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(result["outcome"], "delivered", "{result}");
    assert_eq!(result["urgent"]["interrupted"], false);
    assert!(!fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, key)| key == "Escape"));
}

#[test]
fn an_urgent_send_into_a_busy_pane_interrupts_and_stays_pending_with_its_reason() {
    // #2683 (addendum): a pane running a foreground shell command never reads as
    // ready. The urgent path interrupts the turn, retries once, and when the
    // pane still will not take the prompt the outcome is Pending (exit 75)
    // with the reason. Driven directly on a fake clock (#2683 d7): the
    // retry's own wait is deadline-capped and its outcome does not depend
    // on host speed.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-busy-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    *fixture.client.screen_after_escape.lock().unwrap() =
        Some("$ sleep 3600\nsome shell output\n".to_owned());
    fixture
        .client
        .escape_keeps_working
        .store(true, Ordering::SeqCst);
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: break the shell", Some("urgent-busy")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "pane did not become idle/done within 0s; last status=working".to_owned(),
        message_id: "urgent-busy".to_owned(),
        artifact: queue.join("inbox/urgent-busy.json"),
        still_queued: true,
        blocked_id: None,
    };
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            Duration::from_millis(2100),
            &FakeClock::default(),
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(
        error.to_string().contains("urgent interrupted=true"),
        "{error}"
    );
    assert!(error.to_string().contains("the retry returned"), "{error}");
    assert_eq!(
        agent::message_state(&queue, "urgent-busy").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
    assert!(
        fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "no interrupt was pressed"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("break the shell")),
        "the prompt was typed into a pane that never took it"
    );
}

#[test]
fn an_urgent_send_delivers_after_interrupting_a_busy_pane() {
    // #2683: Escape stops the foreground shell command, the composer comes
    // back, and the urgent prompt is typed into it — delivered, with the
    // interrupt reported, exactly once however the watcher raced it.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-escape-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    *fixture.client.screen_after_escape.lock().unwrap() =
        Some("• done\n\n» Ask Codex to do anything\n".to_owned());
    fixture.client.keys_sent.lock().unwrap().clear();
    let result = manager
        .send_urgent(
            "worker",
            "urgent: break the shell",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(30)),
                ..DrainOptions::default()
            },
            Some("urgent-escape"),
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(result["outcome"], "delivered", "{result}");
    assert_eq!(result["delivered"], json!(["urgent-escape"]), "{result}");
    assert_eq!(result["urgent"]["interrupted"], true, "{result}");
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert_eq!(
        runs.iter()
            .filter(|run| run.contains("break the shell"))
            .count(),
        1,
        "{runs:?}"
    );
}

#[test]
fn an_idle_only_urgent_retry_types_nothing_into_the_working_pane_the_interrupt_left() {
    // #2683 d10 NIT: the post-interrupt retry keeps the caller's
    // `idle_only`. Escape empties the harness queue and the harness
    // starts its next turn at once, so the pane the retry meets is
    // working with a ready composer: an idle-only caller waits for
    // idle instead of typing a follow-up into that turn.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-retry-idle-only-2683");
    let manager = start(&fixture, "codex");
    show(&fixture, "working", CODEX_LONG);
    // The captured post-interrupt screen: a new turn already running
    // on a ready Codex composer, which a working follow-up may type
    // into — only `idle_only` holds the retry back.
    assert!(crate::turn_state::read_screen(CODEX_AFTER).running);
    assert_eq!(crate::turn_state::read_screen(CODEX_AFTER).queued, 0);
    assert!(crate::turn_state::composer_draft(CODEX_AFTER).is_none());
    *fixture.client.screen_after_escape.lock().unwrap() = Some(CODEX_AFTER.to_owned());
    fixture
        .client
        .escape_keeps_working
        .store(true, Ordering::SeqCst);
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: idle only retry", Some("urgent-idleonly")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "pane did not become idle/done within 0s; last status=working".to_owned(),
        message_id: "urgent-idleonly".to_owned(),
        artifact: queue.join("inbox/urgent-idleonly.json"),
        still_queued: true,
        blocked_id: None,
    };
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions {
                idle_only: true,
                ..DrainOptions::default()
            },
            Duration::ZERO,
            Duration::from_millis(2100),
            &FakeClock::default(),
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(
        fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "the interrupt itself never pressed Escape"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("idle only retry")),
        "the idle-only retry typed into a working pane: {:?}",
        fixture.client.runs.lock().unwrap()
    );
    assert_eq!(
        agent::message_state(&queue, "urgent-idleonly").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn an_urgent_retry_keeps_the_callers_lock_timeout_on_a_held_target_lock() {
    // #2683 d10 NIT: the post-interrupt retry keeps the caller's
    // `lock_timeout`. Another sender takes the pane's target lock on
    // the interrupt's post-Escape read, so the retry's lock wait is
    // the first thing it meets: with the caller's 50 ms bound it
    // reports the lock stayed held for the drain's bound, instead of
    // waiting out the whole retry deadline as a cancelled wait.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-retry-lock-timeout-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    *fixture.client.screen_after_escape.lock().unwrap() =
        Some("• done\n\n» Ask Codex to do anything\n".to_owned());
    let pane_id = pane(&manager);
    // The holder is another thread: a lock this thread already holds
    // reads as held, never contended, to this thread's own drains.
    let (take_tx, take_rx) = std::sync::mpsc::channel::<()>();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let held_rx = Mutex::new(held_rx);
    let reads = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&reads);
    *fixture.client.on_read.lock().unwrap() = Some(Box::new(move || {
        // Reads: the pre-lock check, the interrupt's re-read under its
        // lock, then the post-Escape read. The holder takes the target
        // lock during that third read, so only the retry can meet it.
        if counted.fetch_add(1, Ordering::SeqCst) + 1 == 3 {
            take_tx.send(()).expect("holder waits");
            held_rx
                .lock()
                .unwrap()
                .recv()
                .expect("holder took the lock");
        }
    }));
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(
        &queue,
        "urgent: bounded retry lock",
        Some("urgent-retrylock"),
    )
    .unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "pane did not become idle/done within 0s; last status=working".to_owned(),
        message_id: "urgent-retrylock".to_owned(),
        artifact: queue.join("inbox/urgent-retrylock.json"),
        still_queued: true,
        blocked_id: None,
    };
    let error = std::thread::scope(|scope| {
        // Dropped when this closure ends, so the holder lets go and
        // the scope can join it; the timeout backstop keeps a
        // regression (a retry that types once the lock frees) red
        // instead of hung.
        let release = release_tx;
        scope.spawn(move || {
            take_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the retry is next");
            let _holder =
                agent::lock_target(&pane_id, "another sender").expect("the holder takes the lock");
            held_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
        });
        let error = manager
            .interrupt_then_deliver(
                "worker",
                &pending,
                DrainOptions {
                    lock_timeout: Some(Duration::from_millis(50)),
                    ..DrainOptions::default()
                },
                Duration::ZERO,
                Duration::from_millis(2100),
                &FakeClock::default(),
            )
            .unwrap_err();
        drop(release);
        error
    });
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(
        error
            .to_string()
            .contains("stayed held for the drain's 0.05s lock bound"),
        "the retry kept the caller's 50 ms lock bound, not its whole \
         remaining deadline: {error}"
    );
    assert!(
        fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "the interrupt itself never pressed Escape"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("bounded retry lock")),
        "the prompt was typed behind the held lock: {:?}",
        fixture.client.runs.lock().unwrap()
    );
    assert_eq!(
        agent::message_state(&queue, "urgent-retrylock").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn an_urgent_send_that_never_queued_stays_a_pending_error() {
    // #2683 review MUST: with no --message-id and the lock held past the send
    // deadline, nothing was queued or typed; the send stays Err(Pending),
    // exit 75, safe to retry — never an Ok "pending" with an empty id.
    // Driven directly: the empty identifier returns the original error.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-never-queued-2683");
    let manager = start(&fixture, "codex");
    let pending = agent::UndeliveredMessage {
        message: format!(
            "agent \"worker\" {} 0.3s send deadline; nothing was queued or \
             typed, so the send is safe to retry",
            agent::LOCKED_BY_ANOTHER_OPERATION
        ),
        message_id: String::new(),
        artifact: fixture.root.join("registry"),
        still_queued: false,
        blocked_id: None,
    };
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            Duration::from_millis(300),
            &FakeClock::default(),
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(error.to_string().contains("nothing was queued"), "{error}");
    let queue = manager.queue("worker").unwrap();
    assert!(agent::queued_prompts(&queue).unwrap().is_empty());
}

#[test]
fn two_contenders_typing_into_one_ready_pane_each_type_exactly_once() {
    // #2683: two senders racing one ready pane (the watcher's re-take loop is
    // the other contender's shape) never type two prompts at once and never
    // lose one: the locks serialise them, each text lands exactly once.
    let fixture = Fixture::new();
    fixture.use_pane("two-contenders-2683");
    let manager = start(&fixture, "codex");
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            manager.send_identified(
                "worker",
                "first contender",
                DrainOptions {
                    ready_timeout: Duration::from_secs(60),
                    working_timeout: Duration::from_millis(50),
                    deadline: Some(Duration::from_secs(60)),
                    ..DrainOptions::default()
                },
                Some("contender-1"),
                None,
            )
        });
        let second = scope.spawn(|| {
            manager.send_identified(
                "worker",
                "second contender",
                DrainOptions {
                    ready_timeout: Duration::from_secs(60),
                    working_timeout: Duration::from_millis(50),
                    deadline: Some(Duration::from_secs(60)),
                    ..DrainOptions::default()
                },
                Some("contender-2"),
                None,
            )
        });
        let first = first.join().unwrap().unwrap();
        let second = second.join().unwrap().unwrap();
        assert_eq!(first.delivered, ["contender-1"], "{first:?}");
        assert_eq!(second.delivered, ["contender-2"], "{second:?}");
    });
    let runs = fixture.client.runs.lock().unwrap().clone();
    for text in ["first contender", "second contender"] {
        assert_eq!(
            runs.iter().filter(|run| run.contains(text)).count(),
            1,
            "{runs:?}"
        );
    }
}

#[test]
fn an_urgent_retry_that_types_but_cannot_confirm_is_possibly_submitted() {
    // #2683 delta MUST A: after the interrupt, the retry types the prompt but
    // confirmation fails, so it is quarantined. That outcome is "possibly
    // delivered; do NOT resend", never "pending, safe to send again" — and
    // the prompt exists exactly once, in failed/.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-quarantine-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    *fixture.client.screen_after_escape.lock().unwrap() =
        Some("• done\n\n» Ask Codex to do anything\n".to_owned());
    fixture.client.fail_first_wait.store(true, Ordering::SeqCst);
    fixture.client.keys_sent.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: type once only",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(30)),
                ..DrainOptions::default()
            },
            Some("urgent-quar"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::PossiblySubmitted(_)), "{error}");
    assert!(error.to_string().contains("do NOT resend"), "{error}");
    let queue = manager.queue("worker").unwrap();
    assert_eq!(
        agent::message_state(&queue, "urgent-quar").unwrap(),
        Some(agent::QueueMessageState::Failed)
    );
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert_eq!(
        runs.iter()
            .filter(|run| run.contains("type once only"))
            .count(),
        1,
        "{runs:?}"
    );
}

#[test]
fn an_urgent_send_with_no_running_turn_presses_no_escape() {
    // #2683 delta SHOULD 10: a busy-looking pane with no visible running
    // turn gets no key at all, and the reason says so.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-no-turn-2683");
    let manager = start(&fixture, "codex");
    show(&fixture, "working", "$ sleep 3600\nsome shell output\n");
    fixture.client.keys_sent.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: no turn to interrupt",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(10)),
                ..DrainOptions::default()
            },
            Some("urgent-noturn"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert!(
        error.to_string().contains("no running turn is visible"),
        "{error}"
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed without a running turn"
    );
}

#[test]
fn an_urgent_send_to_running_agy_recognizes_turn_and_presses_escape() {
    // Issue #719: a running agy screen (`esc to cancel` footer, empty `>` composer)
    // accepts a mid-turn follow-up into its queue (`▸ ... (alt+m to send immediately)`),
    // then `--urgent` recognizes the running + queued turn, does not mistake the empty `>`
    // frame for a draft, and presses Escape. If the screen stays busy after Escape,
    // settlement keeps recognizing it as running and never presses Enter on the empty `>`.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-agy-719");
    let manager = start(&fixture, "agy");
    let agy_running = "\
○ Running (sleep 6) (ctrl+o to expand)
⣾ Running command... 3s
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
esc to cancel                                      accept-edits · Gemini Hydrogen · low";
    let agy_queued_running = "\
○ Running (sleep 6) (ctrl+o to expand)
⣾ Running command... 3s
▸ urgent: change plan now (alt+m to send immediately)
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
esc to cancel · Press up to edit queued messages   accept-edits · Gemini Hydrogen · low";
    show(&fixture, "working", agy_running);
    *fixture.client.screen_after_run.lock().unwrap() = Some(agy_queued_running.to_owned());
    fixture.client.keys_sent.lock().unwrap().clear();
    let report = manager
        .send_urgent(
            "worker",
            "urgent: change plan now",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(10)),
                ..DrainOptions::default()
            },
            Some("urgent-agy"),
            Duration::ZERO,
        )
        .unwrap();
    let keys = fixture.client.keys_sent.lock().unwrap().clone();
    assert!(
        keys.iter().any(|(_, key)| key == "Escape"),
        "Escape was NOT pressed for a running agy turn; keys={keys:?}"
    );
    // Unchanged busy agy screen after Escape must stay running through settlement (never
    // treated as stopped, and never presses Enter on the empty `>` composer).
    assert!(
        !keys.iter().any(|(_, key)| key == "Enter"),
        "Enter was pressed on an empty agy composer during unchanged-screen settlement; keys={keys:?}"
    );
    assert_eq!(
        report["urgent"]["pressed"],
        serde_json::json!(true),
        "{report}"
    );
    assert_eq!(
        report["urgent"]["interrupted"],
        serde_json::json!(false),
        "{report}"
    );
    assert!(
        report["urgent"]["detail"]
            .as_str()
            .unwrap_or("")
            .contains("pressed Escape, but Escape did not stop"),
        "expected unchanged busy settlement detail, got: {report}"
    );
}

#[test]
fn an_urgent_send_to_idle_agy_with_trailing_quoted_queue_row_presses_no_escape() {
    let fixture = Fixture::new();
    fixture.use_pane("urgent-agy-quoted-queue-719");
    let manager = start(&fixture, "agy");
    let idle_trailing_quoted_queue = "\
Here is the exact queued row format:
▸ quoted follow-up (alt+m to send immediately)
────────────────────────────────────────────────────────────────────────────────
> \x1b[2mAccept-edits mode: file edits auto-approved (shift+tab to cycle)\x1b[22m
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Hydrogen · low";
    show(&fixture, "idle", idle_trailing_quoted_queue);
    fixture.client.keys_sent.lock().unwrap().clear();
    let report = manager
        .send_urgent(
            "worker",
            "urgent: do not press escape on idle quoted queue row",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(10)),
                ..DrainOptions::default()
            },
            Some("urgent-agy-quoted-queue"),
            Duration::ZERO,
        )
        .unwrap();
    let keys = fixture.client.keys_sent.lock().unwrap().clone();
    assert!(
        !keys.iter().any(|(_, key)| key == "Escape"),
        "Escape was pressed for a quoted queue row in an idle agy transcript; keys={keys:?}"
    );
    assert_eq!(
        report["urgent"]["pressed"],
        serde_json::json!(false),
        "{report}"
    );
}

#[test]
fn an_urgent_send_to_running_agy_with_solid_hint_prefixed_draft_presses_no_escape() {
    let fixture = Fixture::new();
    fixture.use_pane("urgent-agy-draft-719");
    let manager = start(&fixture, "agy");
    let agy_with_draft = "\
⣾ Running command... 3s
────────────────────────────────────────────────────────────────────────────────
> Press up to edit queued messages — my solid draft
────────────────────────────────────────────────────────────────────────────────
esc to cancel                                      accept-edits · Gemini Hydrogen · low";
    show(&fixture, "working", agy_with_draft);
    fixture.client.keys_sent.lock().unwrap().clear();
    let _ = manager.send_urgent(
        "worker",
        "urgent: do not clobber draft",
        DrainOptions {
            ready_timeout: Duration::from_secs(300),
            working_timeout: Duration::from_millis(50),
            deadline: Some(Duration::from_secs(10)),
            ..DrainOptions::default()
        },
        Some("urgent-agy-draft"),
        Duration::ZERO,
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed over a solid agy draft; keys={:?}",
        fixture.client.keys_sent.lock().unwrap()
    );
}

#[test]
fn an_urgent_send_to_running_pi_with_lone_gt_draft_presses_no_escape() {
    let fixture = Fixture::new();
    fixture.use_pane("urgent-pi-gt-719");
    let manager = start(&fixture, "pi");
    let pi_with_gt = "\
─── Working ────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────";
    show(&fixture, "working", pi_with_gt);
    fixture.client.keys_sent.lock().unwrap().clear();
    let _ = manager.send_urgent(
        "worker",
        "urgent: do not clobber pi draft",
        DrainOptions {
            ready_timeout: Duration::from_secs(300),
            working_timeout: Duration::from_millis(50),
            deadline: Some(Duration::from_secs(10)),
            ..DrainOptions::default()
        },
        Some("urgent-pi-gt"),
        Duration::ZERO,
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed over a lone '>' draft in Pi; keys={:?}",
        fixture.client.keys_sent.lock().unwrap()
    );
}

#[test]
fn an_urgent_send_with_no_time_left_presses_no_escape() {
    // #2683 delta MUST C: with no deadline left to interrupt AND type,
    // Escape would kill the turn and type nothing, so nothing is pressed.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-no-time-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    fixture.client.keys_sent.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: out of time",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::ZERO),
                ..DrainOptions::default()
            },
            Some("urgent-notime"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(error.to_string().contains("no time left"), "{error}");
    let queue = manager.queue("worker").unwrap();
    assert_eq!(
        agent::message_state(&queue, "urgent-notime").unwrap(),
        Some(agent::QueueMessageState::Pending),
        "the prompt must have queued and stayed pending"
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed with no time to type"
    );
}

/// Move `id`'s inbox file to `dest` on the first pane read after its failed
/// delivery attempt wrote `delivery_error`: a watcher drain landing in the
/// gap between the urgent send's first probe and its interrupt (#2683 d3).
fn move_on_delivery_error(fixture: &Fixture, queue: &Path, dest: &str, id: &str) {
    let inbox = queue.join("inbox").join(format!("{id}.json"));
    let target = queue.join(dest).join(format!("{id}.json"));
    let done = Arc::new(AtomicBool::new(false));
    let moved = done.clone();
    *fixture.client.on_read.lock().unwrap() = Some(Box::new(move || {
        if moved.load(Ordering::SeqCst) {
            return;
        }
        let Ok(text) = fs::read_to_string(&inbox) else {
            return;
        };
        if text.contains("delivery_error") {
            let _ = fs::create_dir_all(target.parent().expect("target parent"));
            if fs::rename(&inbox, &target).is_ok() {
                moved.store(true, Ordering::SeqCst);
            }
        }
    }));
}

#[test]
fn an_urgent_prompt_a_watcher_delivered_in_the_gap_is_delivered_not_pending() {
    // #2683 delta review 3 MUST: the watcher delivers the urgent prompt after
    // the first probe left it pending, before the interrupt. The exit judges
    // the state: Ok delivered, no Escape, never "safe to send again".
    let fixture = Fixture::new();
    fixture.use_pane("urgent-gap-processed-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let queue = manager.queue("worker").unwrap();
    move_on_delivery_error(&fixture, &queue, "processed", "urgent-gap");
    fixture.client.keys_sent.lock().unwrap().clear();
    let result = manager
        .send_urgent(
            "worker",
            "urgent: delivered by the watcher",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(30)),
                ..DrainOptions::default()
            },
            Some("urgent-gap"),
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(result["outcome"], "delivered", "{result}");
    assert_eq!(result["delivered"], json!(["urgent-gap"]), "{result}");
    assert_eq!(result["urgent"]["interrupted"], false, "{result}");
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed for a delivered prompt"
    );
}

#[test]
fn an_urgent_prompt_a_watcher_quarantined_in_the_gap_is_possibly_submitted() {
    // #2683 delta review 3 MUST, the failed/ twin: quarantined in the gap is
    // PossiblySubmitted, never exit-75 "safe to send again".
    let fixture = Fixture::new();
    fixture.use_pane("urgent-gap-failed-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let queue = manager.queue("worker").unwrap();
    move_on_delivery_error(&fixture, &queue, "failed", "urgent-gap-f");
    fixture.client.keys_sent.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: quarantined by the watcher",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(30)),
                ..DrainOptions::default()
            },
            Some("urgent-gap-f"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::PossiblySubmitted(_)), "{error}");
    assert!(error.to_string().contains("do NOT resend"), "{error}");
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed for a quarantined prompt"
    );
}

#[test]
fn the_urgent_exit_judge_maps_every_queue_state() {
    // #2683 delta review 4: the one judge, arm by arm. Only inbox-pending
    // may be called pending; everything else is terminal truth.
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    let queue = manager.queue("worker").unwrap();
    let file = |lane: &str| queue.join(lane).join("judge-p.json");
    agent::enqueue(&queue, "judge me", Some("judge-p")).unwrap();
    assert!(manager
        .judge_urgent_exit(&queue, "judge-p", false, false, "checking")
        .is_none());
    fs::create_dir_all(queue.join("processed")).unwrap();
    fs::rename(file("inbox"), file("processed")).unwrap();
    let delivered = manager
        .judge_urgent_exit(&queue, "judge-p", false, false, "checking")
        .unwrap()
        .unwrap();
    assert_eq!(delivered["outcome"], "delivered", "{delivered}");
    fs::create_dir_all(queue.join("failed")).unwrap();
    fs::rename(file("processed"), file("failed")).unwrap();
    let failed = manager
        .judge_urgent_exit(&queue, "judge-p", false, false, "checking")
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(failed, AgentError::PossiblySubmitted(_)),
        "{failed}"
    );
    assert!(
        failed
            .undelivered()
            .unwrap()
            .artifact
            .ends_with("failed/judge-p.json"),
        "{failed}"
    );
    fs::create_dir_all(queue.join("inflight")).unwrap();
    fs::rename(file("failed"), file("inflight")).unwrap();
    let inflight = manager
        .judge_urgent_exit(&queue, "judge-p", false, false, "checking")
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(inflight, AgentError::PossiblySubmitted(_)),
        "{inflight}"
    );
    assert!(
        inflight
            .undelivered()
            .unwrap()
            .artifact
            .ends_with("inflight/judge-p.json"),
        "{inflight}"
    );
    // The cancelled lane is created private, as the queue's own set-aside
    // creates it: a plain create_dir_all under a 022 umask makes a lane
    // every queue read then refuses as not private.
    agent_queue::queue::prepare_lane(&queue, &queue.join("cancelled")).unwrap();
    fs::rename(file("inflight"), file("cancelled")).unwrap();
    // Merge the cancel fields into the original document: message_state
    // needs its id and text, so a bare {cancel_reason} document reads as
    // no state at all.
    let mut cancelled_doc = agent::read_private_json(&file("cancelled")).unwrap();
    cancelled_doc["cancel_reason"] = json!("expired");
    cancelled_doc["cancel_detail"] = json!("ttl passed");
    agent::atomic_json(&file("cancelled"), &cancelled_doc).unwrap();
    let cancelled = manager
        .judge_urgent_exit(&queue, "judge-p", false, false, "checking")
        .unwrap()
        .unwrap_err();
    assert!(cancelled.to_string().contains("set aside"), "{cancelled}");
    fs::remove_file(file("cancelled")).unwrap();
    let gone = manager
        .judge_urgent_exit(&queue, "judge-p", false, false, "checking")
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(gone, AgentError::PossiblySubmitted(_)),
        "a disappeared prompt is never safe to resend: {gone}"
    );
}

#[test]
fn the_urgent_exit_judge_names_a_state_it_cannot_read() {
    // #2683 d8 MUST 3: a queue state that cannot be read (here the id
    // sits in two phases at once) is possibly submitted and named as a
    // read failure — never a disappearance, which would read as safe
    // to resend exactly when nothing proves the prompt untyped.
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "judge me", Some("judge-r")).unwrap();
    fs::create_dir_all(queue.join("processed")).unwrap();
    fs::copy(
        queue.join("inbox/judge-r.json"),
        queue.join("processed/judge-r.json"),
    )
    .unwrap();
    assert!(
        agent::message_state(&queue, "judge-r").is_err(),
        "the duplicate-phase artifact must make the state unreadable"
    );
    let error = manager
        .judge_urgent_exit(&queue, "judge-r", false, false, "checking")
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, AgentError::PossiblySubmitted(_)), "{error}");
    assert!(error.to_string().contains("could not be read"), "{error}");
    assert!(
        !error.to_string().contains("disappeared"),
        "an unreadable state is not a disappearance: {error}"
    );
    assert!(error.to_string().contains("do NOT resend"), "{error}");
    assert_eq!(
        error.undelivered().unwrap().message_id,
        "judge-r",
        "{error}"
    );
}

#[test]
fn an_urgent_prompt_delivered_before_the_interrupt_is_judged_at_entry() {
    // #2683 delta review 5: called directly with the prompt already in
    // processed/ — no threads, no sleeps. Only the entry judge can return
    // delivered here, and its own detail text proves it ran: without it the
    // fail-closed document read reports a different reason.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-entry-judge-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: entry judged", Some("urgent-entry")).unwrap();
    fs::create_dir_all(queue.join("processed")).unwrap();
    fs::rename(
        queue.join("inbox/urgent-entry.json"),
        queue.join("processed/urgent-entry.json"),
    )
    .unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "message urgent-entry remains pending: pane did not become \
                  idle/done within 0s; last status=working"
            .to_owned(),
        message_id: "urgent-entry".to_owned(),
        artifact: queue.join("inbox/urgent-entry.json"),
        still_queued: true,
        blocked_id: None,
    };
    let result = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            Duration::from_secs(30),
            &FakeClock::default(),
        )
        .unwrap();
    assert_eq!(result["outcome"], "delivered", "{result}");
    assert_eq!(result["urgent"]["interrupted"], false, "{result}");
    assert!(
        result["urgent"]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("left the inbox before the interrupt"),
        "{result}"
    );
    assert!(!fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, key)| key == "Escape"));
}

#[test]
fn an_urgent_send_refuses_to_interrupt_for_a_lock_wait() {
    // #2683 delta review 5: the pending reason is a lock wait whose wait
    // consumed the whole deadline (started a full total ago, fake time —
    // no real waiting). Classification runs before the zero-time exit, so
    // the refusal names the lock wait; swapping that order goes red.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-lockwait-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: lock wait", Some("urgent-lockwait")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: format!(
            "agent \"worker\" {} 3.0s send deadline; the prompt stays pending, \
             safe to send again",
            agent::LOCKED_BY_ANOTHER_OPERATION
        ),
        message_id: "urgent-lockwait".to_owned(),
        artifact: queue.join("inbox/urgent-lockwait.json"),
        still_queued: true,
        blocked_id: None,
    };
    let total = Duration::from_secs(3);
    let clock = FakeClock::at(total);
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            total,
            &clock,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("not interrupting for a lock wait"),
        "{error}"
    );
    assert!(!fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, key)| key == "Escape"));
    assert_eq!(
        agent::message_state(&queue, "urgent-lockwait").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn an_urgent_send_refuses_to_interrupt_for_a_wrapped_held_lock() {
    // #2683 d8 MUST 1: the probe drain's deadline wrapper around a
    // held-lock error is a lock wait at the urgent level too, even with
    // no time left (classification runs before the zero-time exit, on
    // fake time). The wrapper alone would read as a busy pane.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-wrapped-lock-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: wrapped lock", Some("urgent-wrapped")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "message urgent-wrapped remains pending without consuming a retry \
                  attempt: the send deadline passed while waiting for the pane to \
                  become ready; the prompt stays pending, safe to send again: the \
                  pane's host-wide target lock stayed held for the drain's 1s lock \
                  bound; nothing was typed"
            .to_owned(),
        message_id: "urgent-wrapped".to_owned(),
        artifact: queue.join("inbox/urgent-wrapped.json"),
        still_queued: true,
        blocked_id: None,
    };
    let total = Duration::from_secs(3);
    let clock = FakeClock::at(total);
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            total,
            &clock,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("not interrupting for a lock wait"),
        "{error}"
    );
    assert!(!fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, key)| key == "Escape"));
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("wrapped lock")),
        "the prompt was typed for a lock wait"
    );
    assert_eq!(
        agent::message_state(&queue, "urgent-wrapped").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn a_wrapped_cancelled_target_lock_past_the_total_presses_no_escape() {
    // #2683 d10 SHOULD 2: the deadline wrapper around a cancelled
    // target-lock wait classifies `NotReady`, so classification alone
    // would let the interrupt proceed. At fake time past the caller's
    // total the deadline check after classification is what saves the
    // pane: Pending 75, no Escape, nothing typed. Deadline expiry,
    // not a readiness verdict, is the safety argument.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-wrapped-target-lock-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: wrapped lock wait", Some("urgent-wrapped")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "the send deadline passed while waiting for the pane to become ready; \
                  the prompt stays pending: cancelled while waiting for the pane's \
                  host-wide target lock; nothing was typed"
            .to_owned(),
        message_id: "urgent-wrapped".to_owned(),
        artifact: queue.join("inbox/urgent-wrapped.json"),
        still_queued: true,
        blocked_id: None,
    };
    assert_eq!(
        agent::classify_pending(&pending.message),
        agent::PendingReason::NotReady,
        "the wrapper outranks the cancelled lock wait"
    );
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            Duration::from_secs(10),
            &FakeClock::at(Duration::from_secs(11)),
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(
        error.to_string().contains("no time left"),
        "deadline expiry, not classification, refused: {error}"
    );
    assert!(
        fixture.client.keys_sent.lock().unwrap().is_empty(),
        "Escape was pressed past the total: {:?}",
        fixture.client.keys_sent.lock().unwrap()
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("wrapped lock wait")),
        "the prompt was typed past the total: {:?}",
        fixture.client.runs.lock().unwrap()
    );
    assert_eq!(
        agent::message_state(&queue, "urgent-wrapped").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn a_herdr_slower_than_the_lock_bound_is_asked_again() {
    // #700: the lock bound also ends the pane lookups around the target lock. A look cut short
    // there used to end the send at once, with most of its deadline left.
    let fixture = Fixture::new();
    fixture.use_pane("slow-lookup-700");
    let manager = start(&fixture, "codex");
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    let bound = Duration::from_millis(200);
    let slow = Arc::new(AtomicU64::new(3));
    let left = slow.clone();
    *fixture.client.on_panes.lock().unwrap() = Some(Box::new(move || {
        let slow_ones = left.load(Ordering::Relaxed);
        if slow_ones > 0 {
            left.store(slow_ones - 1, Ordering::Relaxed);
            std::thread::sleep(bound * 2);
        }
    }));
    let sent = manager.send(
        "worker",
        "after a slow lookup",
        DrainOptions {
            ready_timeout: Duration::from_secs(60),
            deadline: Some(Duration::from_secs(60)),
            lock_timeout: Some(bound),
            ..DrainOptions::default()
        },
    );
    *fixture.client.on_panes.lock().unwrap() = None;
    assert_eq!(slow.load(Ordering::Relaxed), 0, "every slow lookup was met");
    let sent = sent.expect("a later look found the pane");
    assert_eq!(sent.outcome, agent::QueueOutcome::Delivered);
}

#[test]
fn a_look_cut_short_never_replaces_a_known_held_lock() {
    // #700: the last look of a send often ends inside a Herdr call, and its words then hid the
    // held lock the looks before it had found.
    let held = "the pane's host-wide target lock stayed held for the drain's 0.05s lock bound";
    let cut = "looking up the pane took longer than the drain's lock bound of 0.05s";
    let busy = "worker did not become idle/done within 5s";
    assert!(agent::known_reason_stands(held, cut));
    for (known, next) in [
        (held, held),
        (held, busy),
        (busy, cut),
        (cut, cut),
        (cut, held),
    ] {
        assert!(!agent::known_reason_stands(known, next), "{known} / {next}");
    }
    // A cut look proves no busy pane: look again, press nothing.
    assert!(agent::pending_retryable(cut));
    assert_eq!(agent::classify_pending(cut), agent::PendingReason::LockWait);
}

#[test]
fn an_urgent_send_on_a_held_target_lock_past_the_registry_deadline_refuses_as_a_lock_wait() {
    // #2683 d8 MUST 1: another sender holds the pane's target lock while
    // the registry's 1 s send deadline bounds the urgent probe loop; each
    // probe's 50 ms lock bound expires on the held lock. That is a lock
    // wait, not a busy pane: no Escape, nothing typed, prompt pending.
    // The call sets no deadline of its own, so only the registry
    // deadline can bound it.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-target-lock-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let registry = fixture.root.join(fixture.registry_name);
    fs::write(
        registry.join("settings.json"),
        r#"{"send_deadline_seconds": 1}"#,
    )
    .unwrap();
    let pane_id = pane(&manager);
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let error = std::thread::scope(|scope| {
        // Dropped when this closure ends, so the holder lets go and the
        // scope can join it; the timeout backstop keeps a regression
        // (Escape, then a retry that types once the lock frees) red
        // instead of hung.
        let release = release_tx;
        scope.spawn(move || {
            let _holder =
                agent::lock_target(&pane_id, "another sender").expect("the holder takes the lock");
            held_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
        });
        held_rx.recv().expect("the holder holds the pane's lock");
        let error = manager
            .send_urgent(
                "worker",
                "urgent: behind a held lock",
                DrainOptions {
                    ready_timeout: Duration::from_secs(300),
                    working_timeout: Duration::from_millis(50),
                    deadline: None,
                    lock_timeout: Some(Duration::from_millis(50)),
                    ..DrainOptions::default()
                },
                Some("urgent-targetlock"),
                Duration::from_secs(5),
            )
            .unwrap_err();
        drop(release);
        error
    });
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(
        error.to_string().contains("stayed held for the drain's"),
        "the held lock is named: {error}"
    );
    assert!(
        error
            .to_string()
            .contains("not interrupting for a lock wait"),
        "{error}"
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed for a lock wait"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("behind a held lock")),
        "the prompt was typed behind a held lock"
    );
    let queue = manager.queue("worker").unwrap();
    assert_eq!(
        agent::message_state(&queue, "urgent-targetlock").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn an_urgent_send_budgets_its_interrupt_by_the_registry_deadline() {
    // #2683 d8 MUST 1: with no call deadline, the urgent total is the
    // registry's send deadline (1 s here), the same clock the probe
    // drain used — not a bare 600 s. One second cannot interrupt and
    // still type, so nothing is pressed although Escape would have
    // freed the composer.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-registry-total-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    *fixture.client.screen_after_escape.lock().unwrap() =
        Some("• done\n\n» Ask Codex to do anything\n".to_owned());
    let registry = fixture.root.join(fixture.registry_name);
    fs::write(
        registry.join("settings.json"),
        r#"{"send_deadline_seconds": 1}"#,
    )
    .unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: registry clock",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: None,
                ..DrainOptions::default()
            },
            Some("urgent-regtotal"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert!(
        error.to_string().contains("still type before interrupting"),
        "{error}"
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed on a 600 s budget the probe never had"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("registry clock")),
        "the prompt was typed past the registry deadline"
    );
    let queue = manager.queue("worker").unwrap();
    assert_eq!(
        agent::message_state(&queue, "urgent-regtotal").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn an_urgent_send_refuses_to_interrupt_a_blocked_pane() {
    // #2683 delta review 4: an approval prompt is a person's decision; the
    // urgent path names it and presses nothing.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-blocked-2683");
    let manager = start(&fixture, "codex");
    let approval = CODEX_LONG.replace(
        "» Ask Codex to do anything",
        "Would you like to run the following command?\n  $ rm -rf target\n› 1. Yes",
    );
    show(&fixture, "working", &approval);
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: at an approval",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(10)),
                ..DrainOptions::default()
            },
            Some("urgent-blocked"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("not interrupting a blocked pane"),
        "{error}"
    );
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    assert!(
        fixture.client.runs.lock().unwrap().is_empty(),
        "nothing was typed into the blocked pane: {:?}",
        fixture.client.runs.lock().unwrap()
    );
}

#[test]
fn an_urgent_send_types_nothing_when_the_pane_flips_to_an_approval_after_the_precheck() {
    // #2683 d8 MUST 2: the pre-lock sample reads an idle composer, then
    // the screen flips to an approval before typing. The typing gate
    // re-reads under the locks and refuses: nothing typed (the typing
    // record itself, not only the keys), no Escape, and the urgent
    // outcome names the blocked pane.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-flip-2683");
    let manager = start(&fixture, "codex");
    let approval = CODEX_LONG.replace(
        "» Ask Codex to do anything",
        "Would you like to run the following command?\n  $ rm -rf target\n› 1. Yes",
    );
    show(&fixture, "idle", &approval);
    // The first read (the pre-check) sees the idle composer; every read
    // after it sees the approval the pane flipped to.
    fixture.client.screens.lock().unwrap().extend([
        "• done\n\n» Ask Codex to do anything\n".to_owned(),
        approval.clone(),
        approval.clone(),
        approval.clone(),
        approval.clone(),
    ]);
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: flipped to approval",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(10)),
                ..DrainOptions::default()
            },
            Some("urgent-flip"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(
        error.to_string().contains("blocked"),
        "the outcome names the blocked pane: {error}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("flipped to approval")),
        "the prompt was typed after the flip: {:?}",
        fixture.client.runs.lock().unwrap()
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed at the approval"
    );
    let queue = manager.queue("worker").unwrap();
    assert_eq!(
        agent::message_state(&queue, "urgent-flip").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn an_urgent_send_presses_no_escape_when_the_pane_flips_to_a_question_under_the_lock() {
    // #2683 d10 MUST: the pre-lock check sees a working turn with an
    // empty placeholder composer, then the pane flips to a Codex
    // collapsed async question before the interrupt re-reads the
    // screen under the lifecycle lock. That screen is neither an
    // approval prompt nor a composer draft, so only the full
    // blocked-pane refusal under the lock keeps Escape off it.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-flip-question-2683");
    let manager = start(&fixture, "codex");
    let flipped = CODEX_LONG.replace(
        "» Ask Codex to do anything\n",
        "» Ask Codex to do anything\n\nshift+← to answer\n",
    );
    assert!(!agent::screen_blocks_typing(Some("codex"), CODEX_LONG));
    assert!(crate::turn_state::read_screen(CODEX_LONG).running);
    assert!(agent::screen_blocks_typing(Some("codex"), &flipped));
    assert!(crate::agent_watch::approval_prompt_line(&flipped, Some("codex")).is_none());
    assert!(crate::turn_state::composer_draft(&flipped).is_none());
    assert!(crate::turn_state::read_screen(&flipped).running);
    show(&fixture, "working", &flipped);
    fixture
        .client
        .screens
        .lock()
        .unwrap()
        .extend([CODEX_LONG.to_owned(), flipped]);
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(
        &queue,
        "urgent: flipped to a question",
        Some("urgent-flipq"),
    )
    .unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "pane did not become idle/done within 0s; last status=working".to_owned(),
        message_id: "urgent-flipq".to_owned(),
        artifact: queue.join("inbox/urgent-flipq.json"),
        still_queued: true,
        blocked_id: None,
    };
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            Duration::from_secs(10),
            &FakeClock::default(),
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(
        error
            .to_string()
            .contains("urgent interrupted=false pressed=false"),
        "{error}"
    );
    assert!(
        error.to_string().contains("blocking question"),
        "the under-lock refusal names the question: {error}"
    );
    assert!(error.to_string().contains("nothing was pressed"), "{error}");
    assert!(
        fixture.client.keys_sent.lock().unwrap().is_empty(),
        "a key was pressed at the flipped question: {:?}",
        fixture.client.keys_sent.lock().unwrap()
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("flipped to a question")),
        "the prompt was typed into the flipped pane: {:?}",
        fixture.client.runs.lock().unwrap()
    );
    assert_eq!(
        agent::message_state(&queue, "urgent-flipq").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
}

#[test]
fn an_urgent_send_queues_but_types_nothing_when_the_screen_cannot_be_read() {
    // #2683 d8 MUST 2: a pre-check screen read that fails must fail
    // closed for typing while still queueing the prompt. The probe
    // queues it idle-only and the typing gate refuses on the unreadable
    // screen; the queue document carries the gate's refusal.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-unreadable-2683");
    let manager = start(&fixture, "codex");
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    fixture.client.fail_read.store(true, Ordering::SeqCst);
    fixture.client.keys_sent.lock().unwrap().clear();
    fixture.client.runs.lock().unwrap().clear();
    let error = manager
        .send_urgent(
            "worker",
            "urgent: unreadable screen",
            DrainOptions {
                ready_timeout: Duration::from_secs(300),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(10)),
                ..DrainOptions::default()
            },
            Some("urgent-unreadable"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    let queue = manager.queue("worker").unwrap();
    assert_eq!(
        agent::message_state(&queue, "urgent-unreadable").unwrap(),
        Some(agent::QueueMessageState::Pending),
        "the prompt queued although its screen could not be read"
    );
    let document = agent::read_private_json(&queue.join("inbox/urgent-unreadable.json")).unwrap();
    assert!(
        document["delivery_error"]
            .as_str()
            .unwrap_or_default()
            .contains("screen could not be read before typing"),
        "the typing gate refused on unproven state: {document}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("unreadable screen")),
        "the prompt was typed on an unreadable screen"
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "Escape was pressed on an unreadable screen"
    );
}

#[test]
fn an_urgent_send_with_only_a_sliver_of_time_presses_no_escape() {
    // #2683 delta reviews 5-6: nonzero time, but not enough to interrupt
    // AND type (the typing budget). Driven on a fake clock directly, so
    // no probe sits inside the window and the host cannot race it. The
    // outer guard's own words are asserted: mutating it to a zero check
    // falls through to the under-lock guard, whose words differ.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-sliver-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: sliver", Some("urgent-sliver")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "pane did not become idle/done within 0s; last status=working".to_owned(),
        message_id: "urgent-sliver".to_owned(),
        artifact: queue.join("inbox/urgent-sliver.json"),
        still_queued: true,
        blocked_id: None,
    };
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            Duration::from_millis(1500),
            &FakeClock::default(),
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert!(
        error.to_string().contains("still type before interrupting"),
        "{error}"
    );
    assert!(!fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, key)| key == "Escape"));
}

#[test]
fn a_pressed_escape_that_stops_nothing_is_reported_as_pressed() {
    // #2683 delta reviews 4-6: Escape was pressed and the turn kept
    // running. On a fake clock the settle stops at deadline minus the
    // typing budget (500 ms of fake time), the report admits the press,
    // and reverting the settle bound to the whole remaining time runs
    // the clock to 2.5 s and goes red.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-pressed-2683");
    let manager = start(&fixture, "codex");
    show(
        &fixture,
        "working",
        "$ sleep 3600\nsome shell output\nesc to interrupt\n",
    );
    *fixture.client.screen_after_escape.lock().unwrap() =
        Some("$ sleep 3600\nsome shell output\nesc to interrupt\n".to_owned());
    fixture
        .client
        .escape_keeps_working
        .store(true, Ordering::SeqCst);
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "urgent: unstoppable", Some("urgent-pressed")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    let pending = agent::UndeliveredMessage {
        message: "pane did not become idle/done within 0s; last status=working".to_owned(),
        message_id: "urgent-pressed".to_owned(),
        artifact: queue.join("inbox/urgent-pressed.json"),
        still_queued: true,
        blocked_id: None,
    };
    let clock = FakeClock::default();
    let error = manager
        .interrupt_then_deliver(
            "worker",
            &pending,
            DrainOptions::default(),
            Duration::ZERO,
            Duration::from_millis(2500),
            &clock,
        )
        .unwrap_err();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("urgent interrupted=false pressed=true"),
        "{error}"
    );
    assert!(error.to_string().contains("pressed Escape"), "{error}");
    assert!(fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, key)| key == "Escape"));
    assert!(
        agent::AgentRuntime::monotonic(&clock) <= Duration::from_millis(750),
        "the settle ran past deadline minus the typing budget: {:?}",
        agent::AgentRuntime::monotonic(&clock)
    );
}

#[test]
fn a_steer_that_meets_an_approval_after_typing_stays_delivered() {
    // #2683 delta review 6 MUST 1: the prompt was typed and confirmed;
    // the steer tail then meets an approval prompt. The outcome stays
    // Delivered with an urgent object, never exit 75 "safe to retry".
    let fixture = Fixture::new();
    fixture.use_pane("urgent-steer-approval-2683");
    let manager = start(&fixture, "codex");
    let approval = CODEX_LONG.replace(
        "» Ask Codex to do anything",
        "Would you like to run the following command?\n  $ rm -rf target\n› 1. Yes",
    );
    // First read: the harness still queues the typed prompt. Second read
    // (inside the interrupt): the approval prompt.
    fixture
        .client
        .screens
        .lock()
        .unwrap()
        .extend([CODEX_LONG.to_owned(), approval]);
    show(&fixture, "working", CODEX_LONG);
    fixture.client.keys_sent.lock().unwrap().clear();
    let value = json!({
        "outcome": "delivered",
        "message_id": "steer-1",
        "delivered": ["steer-1"],
        "quarantined": [],
        "pending": [],
        "cancelled": [],
        "blocked": null,
    });
    let result = manager
        .steer_after_delivery(
            "worker",
            value,
            Duration::ZERO,
            Duration::from_secs(30),
            Duration::ZERO,
            &FakeClock::default(),
        )
        .unwrap();
    assert_eq!(result["outcome"], "delivered", "{result}");
    assert_eq!(result["urgent"]["interrupted"], false, "{result}");
    assert!(
        result["urgent"]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("approval"),
        "{result}"
    );
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn a_steer_behind_a_held_lock_returns_by_its_deadline() {
    // #2683 delta review 6 MUST 1: another holder keeps the lifecycle
    // lock; the steer interrupt's wait is bounded by the remaining
    // deadline on the fake clock, and the Delivered outcome stands.
    let fixture = Fixture::new();
    fixture.use_pane("urgent-steer-lock-2683");
    let manager = start(&fixture, "codex");
    show(&fixture, "working", CODEX_LONG);
    let holder = manager.lock("worker").expect("first lock is free");
    fixture.client.keys_sent.lock().unwrap().clear();
    let value = json!({
        "outcome": "delivered",
        "message_id": "steer-2",
        "delivered": ["steer-2"],
        "quarantined": [],
        "pending": [],
        "cancelled": [],
        "blocked": null,
    });
    let clock = FakeClock::default();
    let result = manager
        .steer_after_delivery(
            "worker",
            value,
            Duration::ZERO,
            Duration::from_secs(5),
            Duration::ZERO,
            &clock,
        )
        .unwrap();
    drop(holder);
    assert_eq!(result["outcome"], "delivered", "{result}");
    assert!(
        result["urgent"]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("did not proceed"),
        "{result}"
    );
    assert!(
        agent::AgentRuntime::monotonic(&clock) <= Duration::from_millis(5100),
        "the lock wait ran past the deadline: {:?}",
        agent::AgentRuntime::monotonic(&clock)
    );
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn an_urgent_send_refuses_to_interrupt_over_a_stranded_or_stalled_paste() {
    // #2683 delta review 5: the stranded/stalled refusals judge from the
    // queue document. Both shapes press nothing.
    for (id, stranded, stalled, words) in [
        ("urgent-stranded", true, false, "stranded paste"),
        ("urgent-stalled", false, true, "input is stalled"),
    ] {
        let fixture = Fixture::new();
        fixture.use_pane(&format!("{id}-2683"));
        let manager = start(&fixture, "codex");
        show(
            &fixture,
            "working",
            "$ sleep 3600\nsome shell output\nesc to interrupt\n",
        );
        let queue = manager.queue("worker").unwrap();
        agent::enqueue(&queue, "urgent: behind a paste", Some(id)).unwrap();
        let path = queue.join(format!("inbox/{id}.json"));
        let mut document = agent::read_private_json(&path).unwrap();
        if stranded {
            document["stranded_at"] = json!(1.0);
        }
        if stalled {
            document["delivery_error"] = json!("input_stalled: paste not drawn");
        }
        agent::atomic_json(&path, &document).unwrap();
        fixture.client.keys_sent.lock().unwrap().clear();
        let pending = agent::UndeliveredMessage {
            message: "pane did not become idle/done within 0s; last status=working".to_owned(),
            message_id: id.to_owned(),
            artifact: path.clone(),
            still_queued: true,
            blocked_id: None,
        };
        let error = manager
            .interrupt_then_deliver(
                "worker",
                &pending,
                DrainOptions::default(),
                Duration::ZERO,
                Duration::from_secs(30),
                &FakeClock::default(),
            )
            .unwrap_err();
        assert!(matches!(error, AgentError::Pending(_)), "{id}: {error}");
        assert!(error.to_string().contains(words), "{id}: {error}");
        assert!(
            fixture.client.keys_sent.lock().unwrap().is_empty(),
            "{id}: a key was pressed"
        );
    }
}

#[test]
fn a_watcher_drain_and_an_urgent_send_share_one_ready_pane() {
    // Smoke test (#2683 delta review 6): the watcher's drain and an
    // urgent send racing one ready pane land both prompts exactly once.
    // Lock exclusion itself is pinned by the yield test below; this only
    // proves the pair does not lose or duplicate a prompt end to end.
    let fixture = Fixture::new();
    fixture.use_pane("watcher-urgent-2683");
    let manager = start(&fixture, "codex");
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "watcher backdrop", Some("watch-backdrop")).unwrap();
    std::thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            manager.drain(
                "worker",
                DrainOptions {
                    ready_timeout: Duration::from_secs(30),
                    working_timeout: Duration::from_millis(50),
                    deadline: Some(Duration::from_secs(30)),
                    deliver_while_working: true,
                    ..DrainOptions::default()
                },
            )
        });
        let urgent = scope.spawn(|| {
            manager.send_urgent(
                "worker",
                "urgent: racing the watcher",
                DrainOptions {
                    ready_timeout: Duration::from_secs(30),
                    working_timeout: Duration::from_millis(50),
                    deadline: Some(Duration::from_secs(30)),
                    ..DrainOptions::default()
                },
                Some("urgent-race"),
                Duration::ZERO,
            )
        });
        watcher.join().unwrap().unwrap();
        let urgent = urgent.join().unwrap().unwrap();
        assert_eq!(urgent["outcome"], "delivered", "{urgent}");
    });
    let runs = fixture.client.runs.lock().unwrap().clone();
    for text in ["watcher backdrop", "racing the watcher"] {
        assert_eq!(
            runs.iter().filter(|run| run.contains(text)).count(),
            1,
            "{runs:?}"
        );
    }
}

#[test]
fn a_watcher_drain_yields_its_agents_lock_to_an_urgent_waiter() {
    // #2683, the test that matters most for the lock: the watcher's drain
    // re-takes the agent's lifecycle lock between probes while an urgent send
    // waits for it at urgent rank. The drain yields at its next release,
    // the urgent send is handed the lock, and no two holders ever type into
    // the pane: the busy pane takes nothing, and both leave the prompt pending.
    let fixture = Fixture::new();
    fixture.use_pane("watcher-yield-2683");
    let manager = start(&fixture, "codex");
    show(&fixture, "working", "$ sleep 3600\nsome shell output\n");
    // A backdrop prompt keeps the watcher's drain in its re-take loop: with an
    // empty queue it would (rightly) finish at the first probe.
    agent::enqueue(
        &manager.queue("worker").unwrap(),
        "backdrop while busy",
        Some("watch-backdrop"),
    )
    .unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    // The handover: behind a held lock the urgent send is visible as a
    // urgent waiter, and at the release it — not an ordinary re-take — goes
    // first. (The record a real ranked wait registers is transient, so the
    // second half holds one registered record steady, as a sender stuck
    // behind a long in-probe hold shows it.)
    let queue = manager.queue("worker").unwrap();
    std::thread::scope(|scope| {
        let holder = manager.lock("worker").expect("first lock is free");
        let urgent = scope.spawn(|| {
            manager.send_urgent(
                "worker",
                "urgent: break the shell",
                DrainOptions {
                    ready_timeout: Duration::from_secs(300),
                    working_timeout: Duration::from_millis(50),
                    deadline: Some(Duration::from_secs(30)),
                    ..DrainOptions::default()
                },
                Some("urgent-yield"),
                Duration::ZERO,
            )
        });
        let registry = fixture.root.join("registry");
        let until = std::time::Instant::now() + Duration::from_secs(30);
        let report = loop {
            let report = crate::lock_wait::contention(&registry, "worker");
            if report["waiters"]
                .as_array()
                .is_some_and(|list| !list.is_empty())
            {
                break report;
            }
            assert!(
                std::time::Instant::now() < until,
                "the urgent send never registered as a waiter"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(report["waiters"][0]["priority"], true, "{report}");
        assert_eq!(report["waiters"][0]["rank"], "urgent", "{report}");
        drop(holder);
        let error = urgent.join().unwrap().unwrap_err();
        assert!(matches!(error, AgentError::Pending(_)), "{error}");
        assert_eq!(error.exit_code(), 75);
        assert!(error.to_string().contains("urgent interrupted="), "{error}");
    });
    assert_eq!(
        agent::message_state(&queue, "urgent-yield").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
    // The yield: with that urgent waiter still waiting, the watcher's drain
    // stops at its first release instead of re-taking the lock for its next probe.
    let waiting =
        crate::lock_wait::register(&fixture.root.join("registry"), "worker", LockRank::Urgent)
            .expect("waiter record");
    let drained = manager
        .drain(
            "worker",
            DrainOptions {
                ready_timeout: Duration::from_secs(60),
                working_timeout: Duration::from_millis(50),
                deadline: Some(Duration::from_secs(60)),
                deliver_while_working: true,
                ..DrainOptions::default()
            },
        )
        .unwrap();
    drop(waiting);
    assert!(
        drained
            .blocked
            .as_deref()
            .unwrap_or_default()
            .contains("yielding the agent lock to a priority waiter"),
        "{drained:?}"
    );
    assert!(drained.delivered.is_empty(), "{drained:?}");
    assert!(
        fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .all(|run| !run.contains("break the shell")),
        "a holder typed into the busy pane"
    );
}

#[test]
fn an_urgent_send_jumps_the_backlog_and_leaves_it_pending() {
    // #697 send-muse-while-working: --urgent types its own prompt first; the queued
    // backlog stays for the normal paced path instead of flushing ahead of it.
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    show(&fixture, "idle", "• done\n\n» Ask Codex to do anything\n");
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "backlog one", Some("back-1")).unwrap();
    agent::enqueue(&queue, "backlog two", Some("back-2")).unwrap();
    fixture.client.keys_sent.lock().unwrap().clear();
    let result = manager
        .send_urgent(
            "worker",
            "urgent: switch now",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                working_timeout: Duration::from_millis(50),
                ..DrainOptions::default()
            },
            Some("urgent-9"),
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(result["outcome"], "delivered", "{result}");
    assert_eq!(result["delivered"], json!(["urgent-9"]), "{result}");
    assert_eq!(agent::queued_prompts(&queue).unwrap(), ["back-1", "back-2"]);
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].contains("urgent: switch now"), "{runs:?}");
}

#[test]
fn a_corrupt_only_queue_presses_nothing_and_status_names_it() {
    // #3046: the corrupt item used to be the deliverable input an auto-interrupt
    // pressed Escape for, and status called it a prompt waiting with no error.
    let fixture = Fixture::new();
    let manager = start(&fixture, "codex");
    let queue = manager.queue("worker").unwrap();
    agent_queue::queue::prepare(&queue).unwrap();
    std::fs::write(queue.join("inbox/a.json"), "{").unwrap();
    show(&fixture, "working", CODEX_AFTER);
    let status = manager.status("worker").unwrap();
    assert_eq!(status["turn"]["agentctl_waiting"], 0, "{status}");
    assert_eq!(status["turn"]["undelivered"], 0, "{status}");
    assert_eq!(
        status["turn"]["queue_errors"].as_array().unwrap().len(),
        1,
        "{status}"
    );
    assert!(
        status["turn"]["summary"]
            .as_str()
            .unwrap()
            .contains("queue scan incomplete:"),
        "{status}"
    );
    fixture.client.keys_sent.lock().unwrap().clear();
    let expected = crate::agent_watch::stable_hash(&crate::turn_state::quiet_rows(CODEX_AFTER));
    let report = manager.interrupt_and_deliver("worker", expected).unwrap();
    assert_eq!(report["interrupted"], false, "{report}");
    assert_eq!(report["pressed"], false, "{report}");
    assert_eq!(
        report["queue_errors"].as_array().unwrap().len(),
        1,
        "{report}"
    );
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("queue scan incomplete:"),
        "{report}"
    );
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}
