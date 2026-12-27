//! `#591 headless-takeover`: while a headless agent is taken over, nothing else may run its
//! session, and every command says why.

use super::*;
use crate::headless::{events, wrapper};
use crate::subagents::headless::stop_would_end_caller;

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

/// Mark the record taken over, as `takeover` does before it stops the wrapper.
fn mark_taken_over(manager: &ManagedAgents<'_, Fake>) {
    let mut record = manager.load("lead").unwrap();
    record.extra.get_mut("headless").unwrap()["takeover"] = json!({
        "schema": "agentctl-headless-takeover/v1", "token": "t-1", "state": "interactive",
        "tab": "w9:t9", "pane": "w9:p9",
    });
    manager.save(&record).unwrap();
}

#[test]
fn a_taken_over_agent_refuses_a_wrapper_a_stop_and_a_second_takeover() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    mark_taken_over(&manager);
    // A wrapper exits 0 at once (a supervisor must not loop), without starting a harness: the
    // executable named here does not exist, so starting one would fail.
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let code = manager
        .run_headless(
            "lead",
            Some(Path::new("/nonexistent/claude")),
            None,
            None,
            terminate,
        )
        .unwrap();
    assert_eq!(code, 0);
    let directory = manager.directory("lead").unwrap();
    assert!(
        !events::directory(&directory).exists(),
        "no wrapper generation was opened"
    );
    let status = manager.status("lead").unwrap();
    assert_eq!(status["agent_status"], "taken-over", "{status}");
    assert_eq!(status["takeover"]["tab"], "w9:t9");
    let error = manager.stop("lead").unwrap_err().to_string();
    assert!(
        error.contains("taken over") && error.contains("handback"),
        "{error}"
    );
    let options = TakeoverOptions {
        workspace: Some("w9".to_owned()),
        interrupt: false,
        wait: Duration::from_secs(1),
        claude_bin: None,
    };
    let error = manager
        .takeover_headless("lead", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already taken over"), "{error}");
}

#[test]
fn handback_waits_for_the_session_lock_and_leaves_the_mark_while_it_is_held() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    mark_taken_over(&manager);
    let directory = manager.directory("lead").unwrap();
    // The interactive session holds the lock (here this test process does).
    let held = wrapper::try_lock(&directory).unwrap().expect("lock");
    let error = manager
        .handback_headless("lead", Duration::from_secs(1))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("still running") && error.contains("held by its holder"),
        "{error}"
    );
    assert_eq!(
        manager.status("lead").unwrap()["agent_status"],
        "taken-over"
    );
    drop(held);
}

#[test]
fn takeover_refuses_before_touching_anything_without_a_workspace_or_a_transcript() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let mut options = TakeoverOptions {
        workspace: None,
        interrupt: false,
        wait: Duration::from_secs(1),
        claude_bin: None,
    };
    let error = manager
        .takeover_headless("lead", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("workspace"), "{error}");
    options.workspace = Some("w9".to_owned());
    let error = manager
        .takeover_headless("lead", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("nothing to resume"), "{error}");
    let status = manager.status("lead").unwrap();
    assert_ne!(status["agent_status"], "taken-over", "{status}");
    assert!(status["takeover"].is_null(), "{status}");
}

#[test]
fn session_processes_finds_a_writer_by_its_command_line_whatever_started_it() {
    let session = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    assert!(wrapper::session_processes(session).is_empty());
    // A process whose arguments run Claude Code on the session, as a launcher's native child
    // left behind would: `sh -c CMD $0 $1 $2` keeps the extra words in its command line.
    let mut child = std::process::Command::new("sh")
        .args(["-c", "sleep 30; :", "claude", "--resume", session])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while wrapper::session_processes(session).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(wrapper::session_processes(session), vec![child.id()]);
    assert!(wrapper::session_processes("0a1b2c3d-4e5f-4a6b-8c7d-000000000000").is_empty());
    wrapper::end_processes(&[child.id()], Duration::from_secs(2));
    child.wait().unwrap();
    assert!(wrapper::session_processes(session).is_empty());
}

#[test]
fn argv_names_session_needs_the_flag_and_the_exact_id() {
    let id = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    assert!(wrapper::argv_names_session(&["claude", "--resume", id], id));
    assert!(wrapper::argv_names_session(
        &["node", "cli.js", "--session-id", id, "-p"],
        id
    ));
    assert!(wrapper::argv_names_session(
        &["claude", &format!("--resume={id}")],
        id
    ));
    // Pi resumes with --session, which the headless preflight must see (#3194).
    assert!(wrapper::argv_names_session(&["pi", "--session", id], id));
    assert!(wrapper::argv_names_session(
        &["pi", &format!("--session={id}")],
        id
    ));
    // Antigravity's native conversation and Codex's positional
    // resume forms both count; a bare resume word elsewhere doesn't.
    assert!(wrapper::argv_names_session(
        &["agy", "--conversation", id],
        id
    ));
    assert!(wrapper::argv_names_session(
        &["agy", &format!("--conversation={id}")],
        id
    ));
    assert!(wrapper::argv_names_session(
        &["codex", "exec", "resume", id],
        id
    ));
    assert!(wrapper::argv_names_session(&["codex", "resume", id], id));
    assert!(!wrapper::argv_names_session(&["other", "resume", id], id));
    assert!(!wrapper::argv_names_session(&["grep", id, "log"], id));
    assert!(!wrapper::argv_names_session(
        &["claude", "--resume", &id[..30]],
        id
    ));
}

/// A process whose command line runs Claude Code on `session`, in a Linux session of its own
/// when `own_session` (as an interactive Claude in another terminal is), else in this one.
fn session_writer(session: &str, own_session: bool) -> std::process::Child {
    let mut command = std::process::Command::new("sh");
    // `read` is built into the shell. A `sleep` would be a second process that, until it has
    // started, still carries this command line and counts as one more writer.
    command
        .args(["-c", "read -r _; :", "claude", "--resume", session])
        .stdin(std::process::Stdio::piped());
    if own_session {
        // SAFETY: setsid is async-signal-safe and touches no memory of this process.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                libc::setsid();
                Ok(())
            });
        }
    }
    let child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !wrapper::process_runs_session(child.id(), session) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(wrapper::process_runs_session(child.id(), session));
    child
}

fn reap(mut children: Vec<std::process::Child>) {
    for child in &mut children {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn a_stopping_wrapper_ends_only_writers_of_its_own_session_that_no_other_record_pins() {
    // #778 agentctl-stop-kills-caller: an interactive Claude resumed on the headless session
    // in another terminal is not the wrapper's to end, nor is another live record's harness.
    let session = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c40";
    let registry = std::env::temp_dir().join(format!("agentctl-778-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&registry);
    let own = registry.join("agents").join("lead");
    std::fs::create_dir_all(&own).unwrap();
    let elsewhere = session_writer(session, true);
    let leftover = session_writer(session, false);
    let pinned = session_writer(session, false);
    let other = registry.join("agents").join("coordinator");
    std::fs::create_dir_all(&other).unwrap();
    let ticks = agent_queue::identity::read_process_stat(u64::from(pinned.id()))
        .unwrap()
        .unwrap()
        .starttime_ticks;
    std::fs::write(
        other.join("agent.json"),
        json!({"name": "coordinator", "lifecycle": "running",
               "harness_identity": {"pid": pinned.id(), "starttime_ticks": ticks}})
        .to_string(),
    )
    .unwrap();
    let writers = wrapper::own_session_writers(session, &own, "lead");
    assert_eq!(
        writers,
        vec![leftover.id()],
        "elsewhere {} pinned {}",
        elsewhere.id(),
        pinned.id()
    );
    // A pin from an earlier process generation does not protect a different process.
    std::fs::write(
        other.join("agent.json"),
        json!({"name": "coordinator", "lifecycle": "running",
               "harness_identity": {"pid": pinned.id(), "starttime_ticks": ticks + 1}})
        .to_string(),
    )
    .unwrap();
    let mut writers = wrapper::own_session_writers(session, &own, "lead");
    writers.sort_unstable();
    let mut expected = vec![leftover.id(), pinned.id()];
    expected.sort_unstable();
    assert_eq!(writers, expected);
    reap(vec![elsewhere, leftover, pinned]);
    let _ = std::fs::remove_dir_all(&registry);
}

#[test]
fn stop_refuses_when_the_wrapper_would_end_a_process_running_the_command() {
    let session = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c41";
    // The caller is a Claude Code resumed on the headless session in another terminal, as in
    // the incident; the stop command runs below it.
    let caller = session_writer(session, true);
    let chain = wrapper::process_chain(caller.id());
    let fixed = json!({"ok": true, "writer_sweep": wrapper::WRITER_SWEEP});
    assert_eq!(stop_would_end_caller(&fixed, session, &chain), None);
    // A wrapper built before #778 ends every writer of the session on the host.
    let old = json!({"ok": true});
    let reason = stop_would_end_caller(&old, session, &chain).unwrap();
    assert!(reason.contains("older build"), "{reason}");
    assert!(reason.contains(&caller.id().to_string()), "{reason}");
    // Not running the session itself: nothing of the caller is a writer.
    assert_eq!(
        stop_would_end_caller(&old, "0a1b2c3d-4e5f-4a6b-8c7d-000000000000", &chain),
        None
    );
    // A caller in the wrapper's own session (the harness stopping its own agent), or the
    // harness itself, is refused whatever the wrapper's build.
    let sibling = session_writer("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c42", false);
    let own_chain = wrapper::process_chain(std::process::id());
    let same =
        json!({"ok": true, "wrapper_pid": sibling.id(), "writer_sweep": wrapper::WRITER_SWEEP});
    let reason = stop_would_end_caller(&same, session, &own_chain).unwrap();
    assert!(reason.contains("wrapper's own session"), "{reason}");
    let harness =
        json!({"ok": true, "harness_pid": caller.id(), "writer_sweep": wrapper::WRITER_SWEEP});
    let reason = stop_would_end_caller(&harness, session, &chain).unwrap();
    assert!(reason.contains("own wrapper or harness"), "{reason}");
    reap(vec![caller, sibling]);
}

#[test]
fn stop_of_a_headless_agent_never_asks_the_wrapper_to_stop_when_that_would_end_the_caller() {
    use std::io::{BufRead, Write};
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let directory = manager.directory("lead").unwrap();
    // A wrapper stand-in in this test's own session: stopping it would end this process.
    let sibling = session_writer("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c43", false);
    let listener =
        std::os::unix::net::UnixListener::bind(crate::headless::control::socket_path(&directory))
            .unwrap();
    let wrapper_pid = sibling.id();
    let server = std::thread::spawn(move || {
        let mut ops = Vec::new();
        listener.set_nonblocking(false).unwrap();
        for stream in listener.incoming().take(1) {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&stream)
                .read_line(&mut line)
                .unwrap();
            let body: Value = serde_json::from_str(line.trim()).unwrap();
            ops.push(body["op"].as_str().unwrap().to_owned());
            let answer = json!({"ok": true, "wrapper_pid": wrapper_pid,
                                "writer_sweep": wrapper::WRITER_SWEEP});
            writeln!(stream, "{answer}").unwrap();
        }
        ops
    });
    let error = manager.stop("lead").unwrap_err().to_string();
    assert!(error.contains("refusing to stop \"lead\""), "{error}");
    assert!(error.contains("wrapper's own session"), "{error}");
    assert_eq!(
        server.join().unwrap(),
        vec!["status".to_owned()],
        "stop must not be sent"
    );
    assert_eq!(manager.load("lead").unwrap().lifecycle, "running");
    reap(vec![sibling]);
}

#[test]
fn run_headless_spawns_the_launcher_as_given_and_pins_the_post_exec_identity() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    // A fake harness that announces init, then reads input until EOF.
    let fake = fixture.root.join("fake_harness.py");
    fs::write(
        &fake,
        "import json, sys\n\
         sys.stdout.write(json.dumps({\"type\": \"system\", \"subtype\": \"init\", \"claude_code_version\": \"9.9.9\", \"model\": \"fake\", \"permissionMode\": \"dontAsk\", \"session_id\": \"s\", \"tools\": [\"Bash\"]}) + \"\\n\")\n\
         sys.stdout.flush()\n\
         for _line in sys.stdin:\n    pass\n",
    )
    .unwrap();
    // A launcher like the host's: an export, a brief sleep, then exec.
    let launcher = fixture.root.join("claude-launcher");
    fs::write(
        &launcher,
        format!(
            "#!/bin/sh\nexport MCP_TIMEOUT=60000\nsleep 0.3\nexec python3 {} \"$@\"\n",
            fake.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    // A previous run's identity must not survive this spawn.
    let mut stale_child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let stale = agent_queue::identity::observe(u64::from(stale_child.id()))
        .unwrap()
        .identity;
    stale_child.kill().unwrap();
    stale_child.wait().unwrap();
    let mut record = manager.load("lead").unwrap();
    record.harness_identity = Some(stale.clone());
    manager.save(&record).unwrap();

    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = terminate.clone();
    // No assertion inside the scope before the flag is set and the wrapper
    // thread joined: a panic there would leave the scope waiting on a
    // wrapper that runs forever, masking the real failure as a hang.
    // Liveness and environ are captured while the harness lives, inside
    // the scope but without asserting there.
    let (code, pinned, last, live, environ, harness_pid) = std::thread::scope(|scope| {
        let run = scope
            .spawn(|| manager.run_headless("lead", Some(&launcher), None, None, terminate.clone()));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut pinned = None;
        let mut last = None;
        let mut live = None;
        let mut environ = Vec::new();
        let mut harness_pid = None;
        while std::time::Instant::now() < deadline {
            let current = manager.load("lead").unwrap().harness_identity;
            if let Some(identity) = &current {
                if *identity != stale {
                    live = Some(agent_queue::identity::liveness(identity));
                    if live == Some(agent_queue::identity::ProcessLiveness::Alive) {
                        environ =
                            fs::read(format!("/proc/{}/environ", identity.pid)).unwrap_or_default();
                        if let Ok(directory) = manager.directory("lead") {
                            harness_pid = fs::read(directory.join("harness.json"))
                                .ok()
                                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                                .and_then(|doc| doc["identity"]["pid"].as_u64());
                        }
                        if harness_pid == Some(identity.pid) {
                            pinned = Some(identity.clone());
                            break;
                        }
                    }
                }
            }
            last = current;
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        (
            run.join().unwrap(),
            pinned,
            last,
            live,
            environ,
            harness_pid,
        )
    });
    let code = code.unwrap();
    assert_eq!(code, 0);
    let pinned = pinned.unwrap_or_else(|| {
        panic!("post-exec identity was not pinned live; last: {last:?}, last liveness: {live:?}")
    });
    assert_eq!(
        live,
        Some(agent_queue::identity::ProcessLiveness::Alive),
        "pinned identity {pinned:?} must be the live post-exec harness"
    );
    // The launcher's export reached the harness, and the pin names it.
    assert!(
        environ
            .split(|byte| *byte == 0)
            .any(|entry| entry == b"MCP_TIMEOUT=60000"),
        "launcher export must reach the harness"
    );
    // Captured while the harness lived: stopping the wrapper clears it.
    assert_eq!(harness_pid, Some(pinned.pid));
}

#[test]
fn a_deliver_while_working_send_is_now_but_not_urgent_and_receipt_precedes_wait() {
    // #2590: --deliver-while-working enqueues deliver "now" at normal
    // priority, and the receipt fires with the id once persisted, before
    // the delivery wait.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let queue = manager.queue("lead").unwrap();
    let receipts = std::sync::Mutex::new(Vec::new());
    let result = manager
        .send_headless_with_receipt(
            "lead",
            "while you work",
            Some("dww-1"),
            false,
            true,
            None,
            None,
            Duration::ZERO,
            &|id| {
                // Persisted already when the receipt fires, not merely
                // named: the item is on disk under the id it prints.
                let persisted = queue.join(format!("inbox.v2/{id}.json")).is_file();
                receipts.lock().unwrap().push((id.to_owned(), persisted));
            },
        )
        .unwrap();
    assert_eq!(
        receipts.lock().unwrap().as_slice(),
        [("dww-1".to_owned(), true)]
    );
    assert_eq!(result.message_id, "dww-1");
    let item = agent_queue::queue::load_message(&queue.join("inbox.v2/dww-1.json")).unwrap();
    assert_eq!(item["priority"], "normal", "{item:?}");
    assert_eq!(item["deliver"], "now", "{item:?}");
}

#[test]
fn a_managed_deliver_while_working_send_stays_urgent() {
    // #2590 MUST1/SHOULD4: internal senders (watch/restore notices, chat
    // owner requests) were urgent before; the flag must not downgrade them.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let record = manager.load("lead").unwrap();
    let options = DrainOptions {
        deliver_while_working: true,
        ready_timeout: Duration::ZERO,
        ..DrainOptions::default()
    };
    manager
        .send_headless_record(&record, "blocked prompt", Some("notice-1"), &options, None)
        .unwrap();
    let queue = manager.queue("lead").unwrap();
    let item = agent_queue::queue::load_message(&queue.join("inbox.v2/notice-1.json")).unwrap();
    assert_eq!(item["priority"], "urgent", "{item:?}");
    assert_eq!(item["deliver"], "now", "{item:?}");
}

#[test]
fn a_raw_bridge_send_to_a_headless_agent_keeps_its_raw_mark() {
    // #1223 bridge-raw-headless: the raw flag must survive the headless
    // enqueue, as the one shared raw-item definition the console uses.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let record = manager.load("lead").unwrap();
    let options = DrainOptions {
        raw_prompt: true,
        ready_timeout: Duration::ZERO,
        ..DrainOptions::default()
    };
    manager
        .send_headless_record(&record, "/help", Some("raw-1"), &options, None)
        .unwrap();
    let queue = manager.queue("lead").unwrap();
    let item = agent_queue::queue::load_message(&queue.join("inbox.v2/raw-1.json")).unwrap();
    assert_eq!(item["raw"], true, "{item:?}");
    assert_eq!(item["text"], "/help", "{item:?}");
    assert!(item.get("opening").is_none(), "{item:?}");
    let shared = crate::agent::enqueued_item("raw-1", "/help", true);
    assert_eq!(item["raw"], shared["raw"]);
    assert_eq!(item["text"], shared["text"]);
}

#[test]
fn a_stop_with_no_wrapper_running_is_recorded_and_definite() {
    // #2695 window (a): between wrapper generations there is no socket; the stop is
    // recorded as a marker the next wrapper start honors, and the caller gets a definite
    // answer instead of "not running".
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let directory = manager.directory("lead").unwrap();
    assert!(!crate::headless::control::stop_marker_present(&directory).unwrap());
    let answer = manager.headless_control("lead", "stop").unwrap();
    assert_eq!(answer["answer"]["ok"], true, "{answer}");
    assert_eq!(answer["answer"]["stopping"], true, "{answer}");
    assert_eq!(answer["answer"]["recorded"], true, "{answer}");
    assert!(
        crate::headless::control::stop_marker_present(&directory).unwrap(),
        "the stop is durable for the next wrapper start"
    );
    let status = manager.status("lead").unwrap();
    assert_eq!(status["stop_requested"], true, "{status}");
}

#[test]
fn a_stop_the_wrapper_does_not_answer_is_retried_within_its_deadline() {
    // #2695 window (b), client side: the first request is never answered (its reply
    // channel is dropped, as when the run loop is inside exit handling); the stop must be
    // asked again instead of reporting a refusal.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let directory = manager.directory("lead").unwrap();
    let (sender, receiver) = crate::headless::control::channel();
    crate::headless::control::serve(
        &crate::headless::control::socket_path(&directory),
        sender,
        |request| request,
    )
    .unwrap();
    let seen = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        for request in receiver {
            match counted.fetch_add(1, Ordering::SeqCst) {
                // An older wrapper's unanswered reply: no `retryable` field.
                0 => {
                    let _ = request
                        .reply
                        .send(json!({"ok": false, "error": "the wrapper did not answer in time"}));
                }
                // Never answered at all: the reply sender drops with the request and
                // the server synthesizes its retryable reply.
                1 => continue,
                _ => {
                    let _ = request.reply.send(json!({"ok": true, "stopping": true}));
                }
            }
        }
    });
    let answer = manager.headless_control("lead", "stop").unwrap();
    assert_eq!(answer["answer"]["ok"], true, "{answer}");
    assert!(
        seen.load(Ordering::SeqCst) >= 3,
        "the stop was asked again after each non-answer"
    );
}

/// Set in the child process a holder test starts, naming the test it is.
const HOLDER_CHILD: &str = "AGENTCTL_TAKEOVER_HOLDER_CHILD";

/// Run `test` in a child of this one, saying whether this process is that child.
///
/// A holder ignores the job signals and takes the terminal for its child, which is process
/// state no parallel test may share: children other tests spawn meanwhile would inherit an
/// ignored SIGTERM, and a foreground cargo run would lose its terminal for the session. The
/// child gets no terminal at all, and no `AGENTCTL_WRKSLOTS_BIN` either, so a slot manager
/// it finds is the registry's rather than the developer's shell's.
fn holder_child(test: &str) -> bool {
    if std::env::var(HOLDER_CHILD).as_deref() == Ok(test) {
        return true;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            &format!("subagents::tests::headless_takeover::{test}"),
            "--test-threads=1",
        ])
        .env(HOLDER_CHILD, test)
        .env_remove("AGENTCTL_WRKSLOTS_BIN")
        // Nor the box this test may itself be running in, or an unslotted
        // child would appear to hold the developer's slot.
        .env_remove("WRKSLOTS_SLOT")
        .env_remove("WRKSLOTS_SLOT_PATH")
        .env_remove("WRKSLOTS_SANDBOX")
        .env_remove("WRKSLOTS_BUILD_CACHE_ROOT")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run the holder in a child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

/// A project with one slot, and the fake slot manager at the team folder's `bin/wrkslots`.
///
/// Its `shell-command` renders the whole boxed argv, and its `run` records that argv
/// and then execs what follows `--` in the cwd it was given, with
/// the box environment a real run sets, so a test proves where the harness landed rather
/// than merely that agentctl asked for a box. Touching `slot-gone` makes `shell-command`
/// refuse the slot, as one that's been retired or hasn't mounted does.
struct TakeoverSlot {
    project: PathBuf,
    slot_path: PathBuf,
    script: PathBuf,
    calls: PathBuf,
    transferred: PathBuf,
}

impl TakeoverSlot {
    fn new(fixture: &Fixture) -> Self {
        let project = fixture.root.join("project");
        let slot_path = project.join("worktrees/slots/lane1");
        fs::create_dir_all(&slot_path).unwrap();
        fs::write(project.join(".wrkslots.yml"), "schema: 2\n").unwrap();
        let bin = fixture.root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("wrkslots");
        let calls = fixture.root.join("wrkslots-calls.jsonl");
        let transferred = fixture.root.join("transferred.json");
        // A shell script, not a Python one: this host's python3 is a launcher that forks,
        // and the pid the holder spawned has to be the pid that stands in the box.
        write_executable(
            &script,
            &format!(
                r#"#!/bin/sh
python3 -c 'import json,sys; open(sys.argv[1],"a").write(json.dumps(sys.argv[2:])+"\n")' {calls:?} "$0" "$@"
cmd=; cwd=; isolation=cgroup; slot=lane1; owner=; prev=
for a in "$@"; do
  case "$prev" in
    --cwd) cwd=$a ;; --isolation) isolation=$a ;;
    --slot) slot=$a ;; --owner-pid) owner=$a ;;
  esac
  case "$a" in shell-command|status|transfer-owner|run) [ -z "$cmd" ] && cmd=$a ;; esac
  prev=$a
done
case "$cmd" in
  shell-command)
    if [ -e {gone:?} ]; then echo "REFUSED: slot lane1 is not active" >&2; exit 3; fi
    python3 -c '
import json, shlex, sys
script, slot, argv = sys.argv[1], sys.argv[2], sys.argv[3:]
def value(flag, default=None):
    return argv[argv.index(flag) + 1] if flag in argv else default
head = argv[:argv.index("--")] if "--" in argv else argv
command = argv[argv.index("--") + 1:] if "--" in argv else ["/bin/bash", "-i"]
rendered = ["/bin/sh", script, "--project-root", value("--project-root"), "run", "lane1",
            "--slot-type", "agent", "--cwd", slot]
for flag in ("--checkout-alias", "--isolation"):
    if flag in head: rendered += [flag, head[head.index(flag) + 1]]
if "--require-in-place" in head: rendered.append("--require-in-place")
for at, word in enumerate(head):
    if word == "--read-write": rendered += [word, head[at + 1]]
rendered += ["--", *command]
print(json.dumps({{"command": "exec " + shlex.join(rendered), "argv": rendered,
                   "slot_path": slot, "slot_type": "agent", "cwd": slot,
                   "isolation": value("--isolation", "cgroup")}}))
' "$0" {slot:?} "$@" ;;
  status)
    printf '{{"active":[{{"slot":"%s","generation":7,"agent":"slot-lane"}}]}}\n' "$slot" ;;
  transfer-owner)
    if [ -e {slow:?} ]; then rm {slow:?}; touch {started:?}; sleep 4; fi
    kill -0 "$owner" || exit 3
    python3 -c 'import json,os,sys; pid=int(sys.argv[2]); json.dump({{"pid":pid,"cmdline":[w.decode() for w in open(f"/proc/{{pid}}/cmdline","rb").read().split(b"\0") if w],"cwd":os.readlink(f"/proc/{{pid}}/cwd")}},open(sys.argv[1],"w"))' {transferred:?} "$owner"
    echo transferred ;;
  run)
    while [ "$1" != -- ]; do shift; done; shift
    cd "$cwd" || exit 3
    WRKSLOTS_SLOT=lane1 WRKSLOTS_SLOT_PATH={slot:?} WRKSLOTS_SANDBOX=$isolation
    export WRKSLOTS_SLOT WRKSLOTS_SLOT_PATH WRKSLOTS_SANDBOX
    exec "$@" ;;
  *) echo unknown >&2; exit 3 ;;
esac
"#,
                calls = calls.display().to_string(),
                gone = fixture.root.join("slot-gone").display().to_string(),
                slot = slot_path.display().to_string(),
                transferred = transferred.display().to_string(),
                slow = fixture.root.join("transfer-slow").display().to_string(),
                started = fixture.root.join("transfer-started").display().to_string(),
            ),
        );
        Self {
            project,
            slot_path,
            script,
            calls,
            transferred,
        }
    }

    fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn calls_named(&self, name: &str) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|call| call.iter().any(|word| word == name))
            .collect()
    }
}

/// A slotted Claude Code lane, started the way a real one is, with no wrapper launched.
fn slotted_lane<'f>(fixture: &'f Fixture, slot: &TakeoverSlot) -> ManagedAgents<'f, Fake> {
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &slot.project,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                slot: Some(SlotLaunch {
                    slot: "lane1".to_owned(),
                    project: Some(slot.project.clone()),
                    executable: Some(slot.script.clone()),
                    ..SlotLaunch::default()
                }),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    manager
}

/// A fake interactive Claude Code that records where and how it ran, then exits 7, waiting
/// for `wait_for` first when it's named.
fn fake_interactive(fixture: &Fixture, wait_for: Option<&Path>) -> (PathBuf, PathBuf) {
    let fake = fixture.root.join("fake-interactive-claude");
    let log = fixture.root.join("interactive.json");
    write_executable(
        &fake,
        &format!(
            r#"#!/bin/sh
python3 -c 'import json,os,sys; pid=int(sys.argv[2]); json.dump({{"pid":pid,"pgid":os.getpgid(pid),"cwd":os.getcwd(),"argv":sys.argv[3:],"agent":os.environ.get("AGENTCTL_AGENT"),"slot":os.environ.get("WRKSLOTS_SLOT"),"sandbox":os.environ.get("WRKSLOTS_SANDBOX")}},open(sys.argv[1],"w"))' {log:?} $$ "$@"
wait_for={wait_for:?}
if [ -n "$wait_for" ]; then
  i=0
  while [ ! -e "$wait_for" ]; do
    i=$((i+1)); [ $i -gt 1200 ] && exit 9; sleep 0.05
  done
fi
exit 7
"#,
            log = log.display().to_string(),
            wait_for = wait_for.map_or_else(String::new, |path| path.display().to_string()),
        ),
    );
    (fake, log)
}

/// The slot fields a record carries, with the directory they land the lane in.
fn slot_fields(record: &AgentRecord) -> Value {
    json!({
        "slot": record.slot, "slot_project": record.slot_project,
        "slot_isolation": record.slot_isolation, "slot_path": record.slot_path,
        "slot_checkout_alias": record.slot_checkout_alias, "cwd": record.cwd,
    })
}

#[test]
fn a_takeover_holder_boxes_its_interactive_child_and_binds_it_as_the_owner() {
    // #3328 headless-slot-box: the holder keeps the lock and the record, and the session a
    // human drives gets the slot's limits, slice and build cache instead of Herdr's cgroup.
    if !holder_child("a_takeover_holder_boxes_its_interactive_child_and_binds_it_as_the_owner") {
        return;
    }
    let fixture = Fixture::new();
    // Handback closes the takeover tab whole, which the Fake's tripwire
    // otherwise panics on.
    fixture
        .client
        .allow_close_tab
        .store(true, Ordering::Relaxed);
    let slot = TakeoverSlot::new(&fixture);
    let manager = slotted_lane(&fixture, &slot);
    let record = manager.load("lead").unwrap();
    let recorded = slot_fields(&record);
    assert_eq!(recorded["slot"], "lane1", "{recorded}");
    assert_eq!(recorded["slot_isolation"], "cgroup", "{recorded}");
    let session = record.headless_session().unwrap();
    // The child stands until the transfer has been asked and answered, so the bind it waits
    // for is the one that happens while a human works, not one racing its exit.
    let (claude, interactive_log) = fake_interactive(&fixture, Some(&slot.transferred));
    mark_taken_over(&manager);

    assert_eq!(
        manager
            .run_takeover_hold("lead", "t-1", Some(&claude))
            .unwrap(),
        7
    );

    // The registry's slot manager answered every call, in its own spelling: the holder
    // re-proved the recorded slot under its recorded isolation, asked it to render the
    // boxed child with --require-in-place, spawned exactly the argv it returned, then
    // read the row and transferred it.
    let calls = slot.calls();
    let words =
        |argv: &[&str]| -> Vec<String> { argv.iter().map(|word| (*word).to_owned()).collect() };
    let (script, project, slot_path, claude) = (
        slot.script.display().to_string(),
        slot.project.display().to_string(),
        slot.slot_path.display().to_string(),
        claude.display().to_string(),
    );
    assert_eq!(calls.len(), 7, "{calls:?}");
    assert_eq!(
        calls[1],
        words(&[
            &script,
            "--project-root",
            &project,
            "shell-command",
            "lane1",
            "--isolation",
            "cgroup",
            "--format",
            "json",
        ])
    );
    assert_eq!(
        calls[2],
        words(&[
            &script,
            "--project-root",
            &project,
            "shell-command",
            "lane1",
            "--isolation",
            "cgroup",
            "--require-in-place",
            "--format",
            "json",
            "--",
            &claude,
            "--resume",
            &session,
            "--permission-mode=bypassPermissions",
        ])
    );
    assert_eq!(
        calls[3],
        words(&[
            &script,
            "--project-root",
            &project,
            "run",
            "lane1",
            "--slot-type",
            "agent",
            "--cwd",
            &slot_path,
            "--isolation",
            "cgroup",
            "--require-in-place",
            "--",
            &claude,
            "--resume",
            &session,
            "--permission-mode=bypassPermissions",
        ])
    );
    assert_eq!(
        calls[4],
        words(&[
            &script,
            "--project-root",
            &project,
            "--wait-lock",
            "30",
            "status",
            "--slot",
            "lane1",
            "--format",
            "json",
        ])
    );
    let child: Value = serde_json::from_slice(&fs::read(&interactive_log).unwrap()).unwrap();
    assert_eq!(
        calls[5],
        words(&[
            &script,
            "--project-root",
            &project,
            "--wait-lock",
            "30",
            "transfer-owner",
            "lane1",
            "--agent",
            "slot-lane",
            "--owner-pid",
            &child["pid"].as_u64().unwrap().to_string(),
            "--expected-generation",
            "7",
        ])
    );
    // The bind judged the hold on a fresh row (#3328 review), which
    // is the same status again rather than a second transfer.
    assert_eq!(calls[6], calls[4]);
    // The child really stood in the box, in the group the holder made for it: the fake's
    // exec kept both, as a real run's does, and the transfer named that live process.
    assert_eq!(child["pgid"], child["pid"], "{child}");
    assert_eq!(child["cwd"], slot_path, "{child}");
    assert_eq!(child["slot"], "lane1", "{child}");
    assert_eq!(child["sandbox"], "cgroup", "{child}");
    assert_eq!(child["agent"], "lead", "{child}");
    assert_eq!(
        child["argv"],
        json!(["--resume", session, "--permission-mode=bypassPermissions"]),
        "{child}"
    );
    let transferred: Value = serde_json::from_slice(&fs::read(&slot.transferred).unwrap()).unwrap();
    assert_eq!(transferred["pid"], child["pid"], "{transferred}");
    assert_eq!(transferred["cwd"], slot_path, "{transferred}");
    assert!(
        transferred["cmdline"]
            .as_array()
            .unwrap()
            .iter()
            .any(|word| word == &json!(session)),
        "{transferred}"
    );

    let held = manager.load("lead").unwrap();
    assert_eq!(slot_fields(&held), recorded, "the takeover moved the slot");
    assert_eq!(held.slot_owner_owed(), None);
    assert_eq!(held.extra["headless"]["takeover"]["state"], "ended");
    assert_eq!(held.extra["headless"]["takeover"]["code"], 7);

    // Handback takes out the mark and nothing else, so the wrapper it launches reads the
    // same slot and rebinds it to the harness it spawns.
    let launches = crate::subagents::headless::pretend_wrapper_launch(
        crate::subagents::headless::FakeWrapperLaunch::default(),
    );
    let answer = manager
        .handback_headless("lead", Duration::from_secs(5))
        .unwrap();
    assert_eq!(answer["handed_back"], true, "{answer}");
    assert_eq!(answer["wrapper"]["pid"], 4242, "{answer}");
    assert_eq!(launches.calls(), ["lead"]);
    let back = manager.load("lead").unwrap();
    assert!(back.extra["headless"].get("takeover").is_none(), "{back:?}");
    assert_eq!(slot_fields(&back), recorded, "the handback moved the slot");
}

#[test]
fn an_unslotted_holder_still_runs_its_child_directly() {
    if !holder_child("an_unslotted_holder_still_runs_its_child_directly") {
        return;
    }
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let record = manager.load("lead").unwrap();
    let session = record.headless_session().unwrap();
    let (claude, log) = fake_interactive(&fixture, None);
    mark_taken_over(&manager);
    assert_eq!(
        manager
            .run_takeover_hold("lead", "t-1", Some(&claude))
            .unwrap(),
        7
    );
    let child: Value = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(child["pgid"], child["pid"], "{child}");
    assert_eq!(child["cwd"], record.cwd, "{child}");
    assert!(child["slot"].is_null(), "{child}");
    assert_eq!(
        child["argv"],
        json!(["--resume", session, "--permission-mode=bypassPermissions"]),
        "{child}"
    );
    assert_eq!(
        manager.load("lead").unwrap().extra["headless"]["takeover"]["state"],
        "ended"
    );
}

#[test]
fn an_unprovable_slot_refuses_the_takeover_and_the_holder_before_a_child_stands() {
    // #3328: there's no unboxed form of a slotted session to fall back to, at either step.
    // The holder refuses before it ignores a signal or opens the event log, so this one
    // needs no child process of its own.
    let fixture = Fixture::new();
    let slot = TakeoverSlot::new(&fixture);
    let mut manager = slotted_lane(&fixture, &slot);
    manager.revive_wrkslots_executable = Some(slot.script.clone());
    let recorded = slot_fields(&manager.load("lead").unwrap());
    let (claude, log) = fake_interactive(&fixture, None);
    fs::write(fixture.root.join("slot-gone"), "").unwrap();

    // Takeover asks before it marks or stops anything, so the wrapper keeps serving.
    let options = TakeoverOptions {
        workspace: Some("w9".to_owned()),
        interrupt: false,
        wait: Duration::from_secs(1),
        claude_bin: None,
    };
    let error = manager
        .takeover_headless("lead", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("slot lane1 is not active"), "{error}");
    let record = manager.load("lead").unwrap();
    assert!(
        record.extra["headless"].get("takeover").is_none(),
        "{record:?}"
    );
    assert_eq!(slot_fields(&record), recorded);

    mark_taken_over(&manager);
    let error = manager
        .run_takeover_hold("lead", "t-1", Some(&claude))
        .unwrap_err()
        .to_string();
    assert!(error.contains("slot lane1 is not active"), "{error}");
    assert!(
        error.contains("refusing to run the interactive session") && error.contains("unboxed"),
        "{error}"
    );
    assert!(!log.exists(), "an interactive child stood unboxed");
    assert_eq!(
        slot.calls_named("shell-command").len(),
        3,
        "{:?}",
        slot.calls()
    );
    for name in ["run", "status", "transfer-owner"] {
        assert!(
            slot.calls_named(name).is_empty(),
            "{name}: {:?}",
            slot.calls()
        );
    }
    let record = manager.load("lead").unwrap();
    assert_eq!(slot_fields(&record), recorded);
    assert_eq!(record.extra["headless"]["takeover"]["state"], "failed");
    assert!(
        record.extra["headless"]["takeover"]["cause"]
            .as_str()
            .unwrap()
            .contains("unboxed"),
        "{record:?}"
    );
    let directory = manager.directory("lead").unwrap();
    assert!(
        wrapper::try_lock(&directory).unwrap().is_some(),
        "the holder kept the lock it refused under"
    );
    assert!(!directory.join("harness.json").exists());
    assert!(
        !events::directory(&directory).exists(),
        "a refused holder opened a generation"
    );
}

#[test]
fn a_holder_releases_the_lock_before_it_joins_a_slow_bind() {
    // #3328 review: the scope joined the bind while the holder still
    // held headless.lock, so a transfer wrkslots took minutes to
    // answer made handback time out on a session that had already
    // ended cleanly. The end is recorded and the lock dropped first.
    if !holder_child("a_holder_releases_the_lock_before_it_joins_a_slow_bind") {
        return;
    }
    let fixture = Fixture::new();
    let slot = TakeoverSlot::new(&fixture);
    let manager = slotted_lane(&fixture, &slot);
    fs::write(fixture.root.join("transfer-slow"), "").unwrap();
    // The child stands until the transfer has been asked, then exits
    // while wrkslots is still answering it.
    let (claude, _log) = fake_interactive(&fixture, Some(&fixture.root.join("transfer-started")));
    mark_taken_over(&manager);
    let directory = manager.directory("lead").unwrap();
    let (code, lock_free_while_joining, state_while_joining) = std::thread::scope(|scope| {
        let hold = scope.spawn(|| manager.run_takeover_hold("lead", "t-1", Some(&claude)));
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut free = false;
        while Instant::now() < deadline {
            if fixture.root.join("transfer-started").exists()
                && wrapper::try_lock(&directory).unwrap().is_some()
            {
                free = !hold.is_finished();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let state = manager.load("lead").unwrap().extra["headless"]["takeover"]["state"].clone();
        (hold.join().unwrap(), free, state)
    });
    assert_eq!(code.unwrap(), 7);
    assert!(
        lock_free_while_joining,
        "the lock stood held through the bind join"
    );
    assert_eq!(state_while_joining, "ended");
}

#[test]
fn a_gone_slot_refuses_handback_before_the_interactive_session_ends() {
    // #3328 review: handback killed the writers, closed the tab and
    // cleared the mark on its way to a wrapper launch that was always
    // going to refuse the slot.
    let fixture = Fixture::new();
    let slot = TakeoverSlot::new(&fixture);
    let mut manager = slotted_lane(&fixture, &slot);
    manager.revive_wrkslots_executable = Some(slot.script.clone());
    mark_taken_over(&manager);
    // A live writer of the session: handback must not signal it.
    let session = manager.load("lead").unwrap().headless_session().unwrap();
    let mut writer = session_writer(&session, false);
    fs::write(fixture.root.join("slot-gone"), "").unwrap();

    let error = manager
        .handback_headless("lead", Duration::from_secs(1))
        .unwrap_err()
        .to_string();
    assert!(error.contains("slot lane1 is not active"), "{error}");
    assert!(
        writer.try_wait().unwrap().is_none(),
        "the interactive writer was ended anyway"
    );
    let record = manager.load("lead").unwrap();
    assert_eq!(record.extra["headless"]["takeover"]["state"], "interactive");
    reap(vec![writer]);
}

#[test]
fn a_holder_in_a_mount_view_refuses_before_it_asks_the_slot_manager() {
    // #3328 review: Herdr starts the tab outside a box in the ordinary
    // case, but a holder run by hand from inside one stands exactly
    // where a hand-run wrapper stands. A cgroup lane's human-driven
    // session would keep the caller's view, with every slot writable,
    // so the holder refuses after the lock and before the proof, and
    // the mark says why. Proving the slot from a coordinator box stays
    // allowed, which is why the guard isn't in the proof.
    let fixture = Fixture::new();
    let slot = TakeoverSlot::new(&fixture);
    let mut manager = slotted_lane(&fixture, &slot);
    manager.revive_wrkslots_executable = Some(slot.script.clone());
    let recorded = slot_fields(&manager.load("lead").unwrap());
    let (claude, log) = fake_interactive(&fixture, None);
    mark_taken_over(&manager);
    let calls = slot.calls().len();

    let error = manager
        .run_takeover_hold_from_box(
            "lead",
            "t-1",
            Some(&claude),
            Some(crate::relay::BoxKind::Coordinator),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("mount view"), "{error}");
    assert!(error.contains("handback lead"), "{error}");
    assert!(
        !log.exists(),
        "an interactive child stood in the caller's view"
    );
    assert_eq!(slot.calls().len(), calls, "the slot manager was asked");
    let record = manager.load("lead").unwrap();
    assert_eq!(slot_fields(&record), recorded);
    assert_eq!(record.extra["headless"]["takeover"]["state"], "failed");
    assert!(
        record.extra["headless"]["takeover"]["cause"]
            .as_str()
            .unwrap()
            .contains("mount view"),
        "{record:?}"
    );
    let directory = manager.directory("lead").unwrap();
    assert!(
        wrapper::try_lock(&directory).unwrap().is_some(),
        "the holder kept the lock it refused under"
    );
    assert!(
        !events::directory(&directory).exists(),
        "a refused holder opened a generation"
    );
}
#[test]
fn a_holder_finds_a_shell_only_slot_manager_in_the_record() {
    // #3328 review: the holder runs in a Herdr pane that shares
    // neither the starting shell's variable nor its directory. This
    // child has no `AGENTCTL_WRKSLOTS_BIN`, the team folder has no
    // copy, and the record's pin is the only way to the manager.
    if !holder_child("a_holder_finds_a_shell_only_slot_manager_in_the_record") {
        return;
    }
    let fixture = Fixture::new();
    let mut slot = TakeoverSlot::new(&fixture);
    let shell = fixture.root.join("shell-only");
    fs::create_dir_all(&shell).unwrap();
    let script = shell.join("wrkslots");
    fs::rename(&slot.script, &script).unwrap();
    slot.script = script.clone();
    let manager = slotted_lane(&fixture, &slot);
    assert_eq!(
        manager.load("lead").unwrap().extra["headless"]["wrkslots_bin"],
        json!(script.display().to_string())
    );
    let (claude, log) = fake_interactive(&fixture, None);
    mark_taken_over(&manager);
    assert_eq!(
        manager
            .run_takeover_hold("lead", "t-1", Some(&claude))
            .unwrap(),
        7
    );
    let child: Value = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(child["slot"], "lane1", "{child}");
    assert_eq!(child["sandbox"], "cgroup", "{child}");
}

#[test]
fn a_takeover_pane_gets_the_manager_that_proved_the_slot() {
    // #3328 review: takeover proved the slot in the caller and then
    // gave the pane only a name, so the holder had to resolve the
    // manager again after the lane was already dismantled. A
    // configured manager travels too, which is the case here: start
    // pinned nothing, and the proof's answer is what the pane gets.
    if !holder_child("a_takeover_pane_gets_the_manager_that_proved_the_slot") {
        return;
    }
    let fixture = Fixture::new();
    let slot = TakeoverSlot::new(&fixture);
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &slot.project,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                slot: Some(SlotLaunch {
                    slot: "lane1".to_owned(),
                    project: Some(slot.project.clone()),
                    ..SlotLaunch::default()
                }),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert!(
        record.extra["headless"].get("wrkslots_bin").is_none(),
        "{record:?}"
    );
    // A transcript in this child's own config directory, never the
    // developer's: the child is the only process this can touch.
    let config = fixture.root.join("claude-config");
    std::env::set_var("CLAUDE_CONFIG_DIR", &config);
    let transcript = crate::headless::claude::transcript_path(
        Path::new(&record.cwd),
        &record.headless_session().unwrap(),
        &config,
    );
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(&transcript, "{}\n").unwrap();

    let options = TakeoverOptions {
        workspace: Some("w9".to_owned()),
        interrupt: false,
        wait: Duration::from_secs(1),
        claude_bin: None,
    };
    // The Fake creates the tab and records its environment, and its
    // pane command is unavailable, so the takeover stops there with
    // the environment already proved.
    let error = manager
        .takeover_headless("lead", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("did not start its holder"), "{error}");
    let environments = fixture.client.environments.lock().unwrap();
    assert_eq!(environments.len(), 1, "{environments:?}");
    assert!(
        environments[0].contains(&format!("AGENTCTL_WRKSLOTS_BIN={}", slot.script.display())),
        "{environments:?}"
    );
    assert!(
        environments[0].contains(&"AGENTCTL_AGENT=lead".to_owned()),
        "{environments:?}"
    );
}
