//! `#3194 headless-session-writers`: converting an interactive Claude Code
//! lane to headless must not race the old process. Stop waits for the
//! session's writers and says what the kernel proved, and a headless start
//! on a resumed session refuses by name before it writes anything. Every
//! writer here is a real process naming the session, since a fake census
//! would prove nothing about the scan the wrapper itself applies.

use super::*;
use crate::headless::wrapper;

/// A process whose command line runs Claude Code on `session`, as a
/// launcher's native child left behind would: `sh -c CMD $0 $1 $2` keeps
/// the extra words in its command line. The sleep is a hang backstop, not
/// a budget any test measures against.
fn writer(session: &str) -> std::process::Child {
    let child = std::process::Command::new("sh")
        .args(["-c", "sleep 120; :", "claude", "--session-id", session])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !wrapper::process_runs_session(child.id(), session) {
        assert!(
            Instant::now() < deadline,
            "the writer never named {session}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

fn reap(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// A started interactive Claude Code lane and the session it is pinned to.
fn claude_lane(fixture: &Fixture) -> String {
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
    fixture
        .manager()
        .load("worker")
        .unwrap()
        .native_session
        .expect("a started Claude Code lane is pinned to its conversation")
        .value
}

fn headless_resume(harness: &str, session: &str) -> HeadlessStart {
    HeadlessStart {
        harness: harness.to_owned(),
        arguments: if harness == "claude" {
            vec!["--permission-mode=bypassPermissions".to_owned()]
        } else {
            Vec::new()
        },
        session: Some(session.to_owned()),
        launch: false,
        ..HeadlessStart::default()
    }
}

#[test]
fn stop_waits_for_a_lingering_claude_writer_and_reports_it_exited() {
    // The incident: the pane closed, the native process caught the hangup
    // in its own scope and held the session, and stop archived the record
    // anyway. Here the writer outlives the pane close and exits only when
    // the test ends it, well after the close, so a stop that merely looked
    // once would have archived before that and said nothing.
    let fixture = Fixture::new();
    let session = claude_lane(&fixture);
    let mut lingering = writer(&session);
    let directory = fixture.root.join("registry/agents/worker");
    let waited = std::sync::atomic::AtomicBool::new(false);
    let stopped = std::thread::scope(|scope| {
        let fixture = &fixture;
        let waited = &waited;
        let directory = &directory;
        let ending = scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            while fixture.client.closed.lock().unwrap().is_empty() {
                assert!(Instant::now() < deadline, "stop never closed the pane");
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(400));
            // Still unarchived long after the close: stop is in its wait.
            waited.store(directory.exists(), Ordering::Relaxed);
            reap(&mut lingering);
        });
        let stopped = fixture.manager().stop("worker").unwrap();
        ending.join().unwrap();
        stopped
    });
    assert!(
        waited.load(Ordering::Relaxed),
        "stop archived the lane while its session still had a writer"
    );
    assert_eq!(stopped["pane_closed"], true, "{stopped}");
    assert_eq!(stopped["harness_exited"], true, "{stopped}");
}

#[test]
fn stop_reports_a_claude_writer_that_never_exits_and_signals_nothing() {
    let fixture = Fixture::new();
    let session = claude_lane(&fixture);
    let mut lingering = writer(&session);
    let mut manager = fixture.manager();
    manager.writer_wait_override = Some(Duration::from_millis(1));
    let stopped = manager.stop("worker").unwrap();
    assert_eq!(stopped["harness_exited"], false, "{stopped}");
    assert!(
        lingering.try_wait().unwrap().is_none(),
        "stop signalled a writer that may belong to someone else"
    );
    assert!(
        fixture.client.ended.lock().unwrap().is_empty(),
        "Claude Code isn't asked to exit the way Muse is; the pane close asked"
    );
    reap(&mut lingering);
}

#[test]
fn stop_waits_for_the_pinned_harness_even_when_no_writer_names_the_session() {
    // A launcher can outlive its pane without naming the session in a form
    // the scan counts, so the pinned generation is half the proof.
    let fixture = Fixture::new();
    claude_lane(&fixture);
    let mut pinned = std::process::Command::new("sh")
        .args(["-c", "sleep 120; :"])
        .spawn()
        .unwrap();
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    let pane = record.pane_id.clone().unwrap();
    record.harness_identity = Some(
        agent_queue::identity::observe(u64::from(pinned.id()))
            .unwrap()
            .identity,
    );
    record.anchor_rule = Some(ANCHOR_RULE);
    manager.save(&record).unwrap();
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert(pane, u64::from(pinned.id()));
    let mut manager = fixture.manager();
    manager.writer_wait_override = Some(Duration::from_millis(1));
    let stopped = manager.stop("worker").unwrap();
    assert_eq!(stopped["harness_exited"], false, "{stopped}");
    reap(&mut pinned);
}

#[test]
fn a_session_only_the_arguments_name_still_counts_its_writers() {
    let fixture = Fixture::new();
    let session = claude_lane(&fixture);
    let mut record = fixture.manager().load("worker").unwrap();
    record.native_session = None;
    record.session_agent = None;
    record.session_value = None;
    record.resume = None;
    record.goal_session_id = None;
    record.launch_spec = None;
    assert!(record.recorded_session_values().is_empty());
    assert_eq!(record.sessions_with_writers(), [session]);
}

#[test]
fn a_headless_resume_refuses_a_held_session_before_writing_anything() {
    // Refusing cleanly beats writing a unit that burns its whole start
    // limit in 28 seconds. Both headless harnesses run under the wrapper
    // whose guard this mirrors, so both preflight.
    let session = crate::headless::claude::random_uuid().unwrap();
    let mut holding = writer(&session);
    for harness in ["claude", "muse"] {
        let fixture = Fixture::new();
        let mut manager = fixture.manager();
        manager.writer_wait_override = Some(Duration::from_millis(1));
        let error = manager
            .start_headless("lead", &fixture.root, headless_resume(harness, &session))
            .unwrap_err();
        let named = error.to_string();
        assert!(
            named.contains(&format!("{} (sh)", holding.id())),
            "{harness}: the refusal names the writer's pid and program: {named}"
        );
        assert!(named.contains(&session), "{harness}: {named}");
        assert_eq!(error.exit_code(), 1, "{harness}: a guard refusal, not busy");
        assert!(
            !fixture.root.join("registry/agents/lead").exists(),
            "{harness}: a record or directory was written for a held session"
        );
        assert!(
            holding.try_wait().unwrap().is_none(),
            "{harness}: the preflight signalled a legitimate session"
        );
    }
    reap(&mut holding);
}

#[test]
fn a_headless_resume_waits_for_the_writer_to_exit_then_registers() {
    let fixture = Fixture::new();
    let session = crate::headless::claude::random_uuid().unwrap();
    let mut lingering = writer(&session);
    // The writer exits during the preflight, as the old Claude Code would
    // have: a start that only looked once would have refused it.
    let ending = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        reap(&mut lingering);
    });
    let started = fixture
        .manager()
        .start_headless("lead", &fixture.root, headless_resume("claude", &session))
        .unwrap();
    ending.join().unwrap();
    assert_eq!(
        fixture.manager().load("lead").unwrap().extra["headless"]["session"],
        session,
        "{started}"
    );
}

#[test]
fn a_fresh_headless_session_asks_nothing_of_the_writer_scan() {
    // Nobody can be writing a UUID this call just minted, so a fresh start
    // beside an unrelated held session registers at once.
    let fixture = Fixture::new();
    let session = crate::headless::claude::random_uuid().unwrap();
    let mut holding = writer(&session);
    fixture
        .manager()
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
    reap(&mut holding);
}

#[test]
fn the_writer_wait_ends_on_the_event_and_bounds_a_writer_that_stays() {
    // The wait shape itself, counted in probes so the proof can't ride on
    // how fast a loaded host scans /proc: a writer standing for the first
    // probes is waited out, and one that never leaves answers the last
    // probe instead of parking the caller.
    let probes = std::cell::Cell::new(0);
    let standing = wrapper::poll_until(
        Duration::from_secs(60),
        || {
            probes.set(probes.get() + 1);
            probes.get() < 3
        },
        |holding| !*holding,
    );
    assert!(!standing);
    assert_eq!(probes.get(), 3, "the wait probed again after the event");
    let standing = wrapper::poll_until(Duration::ZERO, || true, |holding| !*holding);
    assert!(standing, "an exhausted wait answers what still stands");
}
