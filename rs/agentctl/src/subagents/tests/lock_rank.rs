//! #556 chat-delivery-latency and #2834 agentctl-delivery-lag: urgent work
//! takes an agent's lifecycle lock before watcher work, watcher work before
//! ordinary work, and every waiter is visible with its rank.

use super::*;
use std::sync::Mutex as StdMutex;

/// A runtime a test can park between polls and then pace, so registration is
/// proved by gate state, the waiter record, and the sleep count, never by
/// sleeping alone. The waiter record is written before the runtime sleeps.
#[derive(Clone)]
struct Paced {
    every_millis: Arc<AtomicU64>,
    sleeps: Arc<std::sync::atomic::AtomicUsize>,
}

impl Paced {
    fn parked() -> Self {
        Self {
            every_millis: Arc::new(AtomicU64::new(60_000)),
            sleeps: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
    fn pace(&self, every_millis: u64) {
        self.every_millis.store(every_millis, Ordering::SeqCst);
    }
    fn wait_sleeps(&self, count: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while self.sleeps.load(Ordering::SeqCst) < count {
            assert!(
                std::time::Instant::now() < deadline,
                "a waiter never polled"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl agent::AgentRuntime for Paced {
    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }
    fn sleep(&self, _duration: Duration) {
        self.sleeps.fetch_add(1, Ordering::SeqCst);
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(self.every_millis.load(Ordering::SeqCst)) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Whether a fresh description finds the file at `path` flocked.
fn flock_held(path: &Path) -> bool {
    let file = agent::open_private_lock(path, "test probe").unwrap();
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            fs2::FileExt::unlock(&file).unwrap();
            false
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => true,
        Err(error) => panic!("probe {}: {error}", path.display()),
    }
}

/// Wait until the file at `path` exists and a fresh description finds it flocked.
fn wait_flock_held(path: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !(path.exists() && flock_held(path)) {
        assert!(
            std::time::Instant::now() < deadline,
            "{} was never held",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Run `operation` behind `holder`, name the one waiter record it registers,
/// then let it finish.
fn observed_waiter_rank(
    registry: &Path,
    agent_name: &str,
    holder: LifecycleLock,
    operation: impl FnOnce() + Send,
) -> String {
    std::thread::scope(|scope| {
        let waiting = scope.spawn(operation);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let rank = loop {
            let report = crate::lock_wait::contention(registry, agent_name);
            if let Some(waiter) = report["waiters"].as_array().and_then(|list| list.first()) {
                assert_eq!(report["waiters"].as_array().unwrap().len(), 1, "{report}");
                break waiter["rank"].as_str().expect("waiter rank").to_owned();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the operation never registered as a waiter"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        drop(holder);
        waiting.join().unwrap();
        rank
    })
}

fn headless_lead(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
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

#[test]
fn urgent_then_watcher_then_ordinary_managers_and_waiters_are_visible() {
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let holder = fixture
        .manager()
        .lock("worker")
        .expect("first lock is free");

    let order = StdMutex::new(Vec::new());
    std::thread::scope(|scope| {
        // #2834, closing #2550's check-then-act window: a watcher registers
        // first, an ordinary waiter waits, and an urgent waiter registers
        // after both, each parked after one poll so its gate state is exact.
        // The lower waiters then poll far faster, so only rank can decide.
        let urgent_gate = registry.join("locks/worker.rank.lock");
        let watcher_gate = registry.join("locks/worker.watcher.lock");
        let mut paces = Vec::new();
        for (name, rank) in [
            ("watcher", LockRank::Watcher),
            ("ordinary", LockRank::Ordinary),
            ("urgent", LockRank::Urgent),
        ] {
            let pace = Paced::parked();
            paces.push(pace.clone());
            let (fixture, order) = (&fixture, &order);
            scope.spawn(move || {
                let _lock = fixture
                    .manager()
                    .with_lock_rank(rank)
                    .lock_with_runtime("worker", &pace)
                    .unwrap();
                order.lock().unwrap().push(name);
                std::thread::sleep(Duration::from_millis(30));
            });
            paces.last().unwrap().wait_sleeps(1);
            match name {
                "watcher" => {
                    assert!(flock_held(&watcher_gate), "the watcher registered");
                    assert!(!flock_held(&urgent_gate), "its attempt let go");
                }
                "ordinary" => assert!(
                    !flock_held(&urgent_gate),
                    "a failed ordinary attempt releases the gate it took"
                ),
                _ => {
                    assert!(flock_held(&urgent_gate), "the urgent waiter registered");
                    assert!(flock_held(&watcher_gate));
                }
            }
        }

        let report = crate::lock_wait::contention(&registry, "worker");
        let waiters = report["waiters"].as_array().expect("waiters");
        assert_eq!(waiters.len(), 3, "{report}");
        let mut ranks: Vec<&str> = waiters
            .iter()
            .map(|waiter| waiter["rank"].as_str().expect("waiter rank"))
            .collect();
        ranks.sort_unstable();
        assert_eq!(ranks, ["ordinary", "urgent", "watcher"], "{report}");
        assert_eq!(
            waiters
                .iter()
                .filter(|waiter| waiter["priority"] == true)
                .count(),
            1,
            "priority stays true only for urgent: {report}"
        );
        assert_eq!(report["holder"]["pid"], json!(std::process::id()));
        drop(holder);
        paces[1].pace(5);
        paces[0].pace(20);
        paces[2].pace(50);
    });
    assert_eq!(
        order.into_inner().unwrap(),
        ["urgent", "watcher", "ordinary"]
    );
    assert_eq!(
        crate::lock_wait::contention(&registry, "worker")["waiters"],
        json!([])
    );
}

#[test]
fn raising_a_manager_never_lowers_the_rank_it_holds() {
    let fixture = Fixture::new();
    let bridge = fixture
        .manager()
        .with_lock_rank(LockRank::Urgent)
        .with_lock_rank(LockRank::Watcher);
    assert_eq!(bridge.lock_rank(), LockRank::Urgent);
    let watcher = fixture.manager().with_lock_rank(LockRank::Watcher);
    {
        let _urgent = watcher.raised_lock_rank(LockRank::Urgent);
        assert_eq!(watcher.lock_rank(), LockRank::Urgent);
    }
    assert_eq!(watcher.lock_rank(), LockRank::Watcher, "the guard restores");
    {
        let _ordinary = watcher.raised_lock_rank(LockRank::Ordinary);
        assert_eq!(watcher.lock_rank(), LockRank::Watcher, "never lowered");
    }
}

#[test]
fn try_only_record_locks_defer_to_either_gate_in_both_layouts() {
    // #2834: a session follow or bind is ordinary try-only work, whatever
    // rank its manager holds, and a later scan retries it.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    drop(fixture.manager().lock("worker").unwrap());
    let manager = fixture.manager().with_lock_rank(LockRank::Urgent);
    for gate in ["locks/worker.rank.lock", "locks/worker.watcher.lock"] {
        let registered = agent::open_private_lock(&registry.join(gate), "lock").unwrap();
        fs2::FileExt::try_lock_shared(&registered).unwrap();
        let error = manager
            .try_record_locks("worker", "session bind")
            .unwrap_err();
        assert!(error.to_string().contains("lifecycle busy"), "{error}");
        fs2::FileExt::unlock(&registered).unwrap();
    }
    drop(manager.try_record_locks("worker", "session bind").unwrap());

    let old = registry.join("old");
    fs::create_dir(&old).unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o700)).unwrap();
    // Either layout's gate refuses the one attempt on both locks.
    for gate in [".old.watcher.lock", "locks/old.watcher.lock"] {
        let registered = agent::open_private_lock(&registry.join(gate), "lock").unwrap();
        fs2::FileExt::try_lock_shared(&registered).unwrap();
        let error = manager
            .try_record_locks("old", "session follow")
            .unwrap_err();
        assert!(error.to_string().contains("lifecycle busy"), "{error}");
        assert!(!flock_held(&registry.join(".old.lock")), "{gate}");
        fs2::FileExt::unlock(&registered).unwrap();
    }
    drop(manager.try_record_locks("old", "session follow").unwrap());
    assert!(registry.join(".old.rank.lock").exists());
    assert!(registry.join("locks/old.watcher.lock").exists());
}

#[test]
fn a_registered_urgent_waiter_is_passed_by_no_ordinary_try_or_sweep() {
    // #2834 with #2839/#2818 and #2791 in one interleaving. The
    // dead-binding sweep's plain try-locks are the registry
    // chat-binding lock and one bridge's state lock, never a
    // lifecycle lock, so it ends a dead row while the lifecycle
    // lock is held and an urgent waiter is registered on it. Once
    // the holder lets go, that registration alone refuses a
    // try-only record lock and defers an ordinary waiter on a free
    // lock; the urgent waiter then takes it first however fast the
    // ordinary one polls. Parked sleep counts and gate state are
    // the synchronization, as above.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let bridge = fixture.root.join("bridge");
    let state =
        crate::chat_runtime::BridgeState::initialize(&bridge, crate::chat_runtime::tests::config())
            .unwrap();
    state
        .save_thread_bindings(&[crate::chat_runtime::bang::ThreadBinding {
            channel_id: "spaces/example".to_owned(),
            thread_id: "spaces/example/threads/t1".to_owned(),
            agent_name: "worker".to_owned(),
            agent_token: "worker-generation".to_owned(),
            root_message_id: "spaces/example/messages/t1".to_owned(),
            opened_at_millis: 1_000,
            state: "active".to_owned(),
            ended_reason: None,
            parent_notice_id: crate::chat_runtime::bang::parent_notice_id(
                "spaces/example/threads/t1",
            ),
            parent_notified: false,
            replaced_by: None,
            replaced_notice_body: None,
            opened_by: Some("owner-bang".to_owned()),
            pending_notice: None,
            ended_at_millis: None,
            superseded_by_thread_id: None,
        }])
        .unwrap();
    let holder = fixture
        .manager()
        .lock("worker")
        .expect("first lock is free");
    let lifecycle = registry.join("locks/worker.lock");
    let urgent_gate = registry.join("locks/worker.rank.lock");
    let order = StdMutex::new(Vec::new());
    std::thread::scope(|scope| {
        let urgent_pace = Paced::parked();
        let (fixture_ref, order_ref, pace) = (&fixture, &order, urgent_pace.clone());
        scope.spawn(move || {
            let _lock = fixture_ref
                .manager()
                .with_lock_rank(LockRank::Urgent)
                .lock_with_runtime("worker", &pace)
                .unwrap();
            order_ref.lock().unwrap().push("urgent");
            std::thread::sleep(Duration::from_millis(30));
        });
        urgent_pace.wait_sleeps(1);
        assert!(flock_held(&urgent_gate), "the urgent waiter registered");
        assert!(flock_held(&lifecycle), "the holder still holds");

        // One real sweep from another thread, as an owner loop makes
        // it: it must end the dead row now, not when the lifecycle
        // holder or the urgent waiter is done.
        let (sender, receiver) = std::sync::mpsc::channel();
        let (sweeping, swept) = (state.clone(), registry.clone());
        let sweep = std::thread::spawn(move || {
            let result = sweeping
                .end_dead_bindings(&swept)
                .map(|sweep| (sweep.ended.len(), sweep.deferred))
                .map_err(|error| error.to_string());
            sender.send(result).unwrap();
        });
        assert_eq!(
            receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("the sweep answers while the lifecycle lock stands")
                .unwrap(),
            (1, None)
        );
        sweep.join().unwrap();
        assert!(!state.thread_bindings().unwrap()[0].is_active());
        assert!(flock_held(&lifecycle), "the sweep took no lifecycle lock");

        drop(holder);
        assert!(!flock_held(&lifecycle), "the lock is free, the gate is not");
        let error = fixture
            .manager()
            .with_lock_rank(LockRank::Urgent)
            .try_record_locks("worker", "session bind")
            .unwrap_err();
        assert!(error.to_string().contains("lifecycle busy"), "{error}");
        assert!(!flock_held(&lifecycle), "the try-only attempt took nothing");

        let ordinary_pace = Paced::parked();
        let (fixture_ref, order_ref, pace) = (&fixture, &order, ordinary_pace.clone());
        scope.spawn(move || {
            let _lock = fixture_ref
                .manager()
                .with_lock_rank(LockRank::Ordinary)
                .lock_with_runtime("worker", &pace)
                .unwrap();
            order_ref.lock().unwrap().push("ordinary");
        });
        ordinary_pace.wait_sleeps(1);
        assert!(order.lock().unwrap().is_empty(), "ordinary work deferred");
        assert!(!flock_held(&lifecycle));
        ordinary_pace.pace(5);
        urgent_pace.pace(50);
    });
    assert_eq!(order.into_inner().unwrap(), ["urgent", "ordinary"]);
    drop(
        fixture
            .manager()
            .try_record_locks("worker", "session bind")
            .unwrap(),
    );
    drop(fixture.manager().viewer_lock("worker").unwrap());
    // The real lock files this interleaving made: the fixed
    // chat-binding and identity locks, and the agent's lifecycle,
    // urgent and watcher gates, and viewer lock. No hyphenated
    // fixed lock, and the bridge state lock stays in the bridge.
    let mut locks = Vec::new();
    let locks_directory = registry.join("locks");
    for (prefix, directory) in [("", &registry), ("locks/", &locks_directory)] {
        for entry in fs::read_dir(directory).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if name.ends_with(".lock") {
                locks.push(format!("{prefix}{name}"));
            }
        }
    }
    locks.sort();
    assert_eq!(
        locks,
        [
            ".chat_binding.lock",
            ".identity.lock",
            "locks/worker.lock",
            "locks/worker.rank.lock",
            "locks/worker.viewer.lock",
            "locks/worker.watcher.lock",
        ]
    );
    assert!(bridge.join(".state.lock").exists());
}

#[test]
fn a_ranked_waiter_registered_during_migration_is_not_passed_after_the_move() {
    // #2834: the migration is parked on the identity lock after taking both
    // lifecycle locks, so the ranked waiter below provably resolves layout 1
    // and registers during the move. One acquisition registers it on both
    // layouts' gates, so ordinary work that resolves layout 2 after the
    // rename defers to a free lock instead of passing it, however fast it
    // then polls. Gate and lock state, with the parked sleep counts, is the
    // synchronization; no elapsed time decides anything.
    for (name, rank, gate) in [
        ("old", LockRank::Urgent, "rank"),
        ("late", LockRank::Watcher, "watcher"),
    ] {
        let fixture = Fixture::new();
        let registry = fixture.root.join("registry");
        fs::create_dir(&registry).unwrap();
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        let directory = registry.join(name);
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            directory.join("agent.json"),
            json!({"name": name}).to_string(),
        )
        .unwrap();
        for lock in [format!(".{name}.lock"), format!(".{name}.rank.lock")] {
            agent::open_private_lock(&registry.join(lock), "lock").unwrap();
        }
        let identity = agent::open_private_lock(&registry.join(".identity.lock"), "lock").unwrap();
        fs2::FileExt::try_lock_exclusive(&identity).unwrap();
        let current_lock = registry.join(format!("locks/{name}.lock"));
        let order = StdMutex::new(Vec::new());
        std::thread::scope(|scope| {
            let migration = {
                let registry = &registry;
                scope.spawn(move || {
                    crate::registry_layout::migrate(
                        registry,
                        crate::registry_layout::MigrateOptions {
                            apply: true,
                            wait: Duration::from_secs(30),
                        },
                    )
                    .unwrap()
                })
            };
            wait_flock_held(&registry.join(format!(".{name}.lock")));
            wait_flock_held(&current_lock);

            let ranked_pace = Paced::parked();
            {
                let (fixture, order, pace) = (&fixture, &order, ranked_pace.clone());
                scope.spawn(move || {
                    let _lock = fixture
                        .manager()
                        .with_lock_rank(rank)
                        .lock_with_runtime(name, &pace)
                        .unwrap();
                    order.lock().unwrap().push("ranked");
                    std::thread::sleep(Duration::from_millis(30));
                });
            }
            ranked_pace.wait_sleeps(1);
            assert!(
                flock_held(&registry.join(format!(".{name}.{gate}.lock"))),
                "{rank:?} registered on the layout-1 gate"
            );
            assert!(
                flock_held(&registry.join(format!("locks/{name}.{gate}.lock"))),
                "{rank:?} registered on the layout-2 gate in the same acquisition"
            );

            fs2::FileExt::unlock(&identity).unwrap();
            let report = migration.join().unwrap();
            assert_eq!(report["moved"], json!([name]), "{report:#}");
            assert!(registry.join("agents").join(name).is_dir());

            let ordinary_pace = Paced::parked();
            {
                let (fixture, order, pace) = (&fixture, &order, ordinary_pace.clone());
                scope.spawn(move || {
                    let _lock = fixture.manager().lock_with_runtime(name, &pace).unwrap();
                    order.lock().unwrap().push("ordinary");
                });
            }
            ordinary_pace.wait_sleeps(1);
            assert!(
                !flock_held(&current_lock),
                "ordinary work deferred to {rank:?} on a free layout-2 lock"
            );
            assert!(order.lock().unwrap().is_empty());
            ordinary_pace.pace(5);
            ranked_pace.pace(50);
        });
        assert_eq!(order.into_inner().unwrap(), ["ranked", "ordinary"]);
    }
}

#[test]
fn a_headless_urgent_flag_waits_urgent_and_deliver_while_working_does_not() {
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let manager = headless_lead(&fixture);
    let holder = manager.lock("lead").unwrap();
    let rank = observed_waiter_rank(&registry, "lead", holder, || {
        manager
            .send_headless(
                "lead",
                "stop now",
                Some("headless-urgent"),
                true,
                None,
                None,
                Duration::ZERO,
            )
            .unwrap();
    });
    assert_eq!(rank, "urgent");
    assert_eq!(
        manager.lock_rank(),
        LockRank::Ordinary,
        "the send restores it"
    );

    let holder = manager.lock("lead").unwrap();
    let rank = observed_waiter_rank(&registry, "lead", holder, || {
        manager
            .send_headless_with_receipt(
                "lead",
                "while you work",
                Some("headless-now"),
                false,
                true,
                None,
                None,
                Duration::ZERO,
                &|_| {},
            )
            .unwrap();
    });
    assert_eq!(rank, "ordinary", "deliver-now alone gets no lock rank");
    let queue = manager.queue("lead").unwrap();
    let urgent =
        agent_queue::queue::load_message(&queue.join("inbox.v2/headless-urgent.json")).unwrap();
    assert_eq!(urgent["priority"], "urgent", "{urgent:?}");
    let now = agent_queue::queue::load_message(&queue.join("inbox.v2/headless-now.json")).unwrap();
    assert_eq!(now["priority"], "normal", "{now:?}");
    assert_eq!(now["deliver"], "now", "{now:?}");
}

#[test]
fn only_urgent_watcher_notices_wait_at_watcher_rank() {
    // #2834: notify_urgent and notify_urgent_expiring are watcher work;
    // the ordinary routes child-done, batch, and status notices use stay
    // ordinary, however urgent the queue item they enqueue is.
    use crate::agent_watch::{ManagedNotifier, Notifier as _};
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let manager = headless_lead(&fixture);
    let mut observed = Vec::new();
    for route in ["urgent", "urgent-expiring", "plain", "expiring"] {
        let holder = manager.lock("lead").unwrap();
        let rank = observed_waiter_rank(&registry, "lead", holder, || {
            let mut notifier = ManagedNotifier::new(&fixture.client, &registry);
            let id = format!("notice-{route}");
            match route {
                "urgent" => notifier.notify_urgent("lead", "jammed", &id),
                "urgent-expiring" => notifier.notify_urgent_expiring(
                    "lead",
                    "jammed again",
                    &id,
                    Some(Duration::from_secs(3600)),
                    Some("jam:lead"),
                ),
                "plain" => notifier.notify("lead", "finished", &id),
                _ => notifier.notify_expiring(
                    "lead",
                    "status",
                    &id,
                    Some(Duration::from_secs(3600)),
                    Some("status:lead"),
                ),
            }
            .unwrap();
        });
        observed.push((route, rank));
    }
    assert_eq!(
        observed,
        [
            ("urgent", "watcher".to_owned()),
            ("urgent-expiring", "watcher".to_owned()),
            ("plain", "ordinary".to_owned()),
            ("expiring", "ordinary".to_owned()),
        ]
    );
}

#[test]
fn a_read_back_asks_a_pane_that_keeps_no_scrollback_for_its_visible_rows_only() {
    let scroll = |max_offset_from_bottom, viewport_rows| {
        Some(crate::client::PaneScroll {
            offset_from_bottom: 0,
            max_offset_from_bottom,
            viewport_rows,
        })
    };
    assert_eq!(scrollback_lines(scroll(0, 89)), 89);
    assert_eq!(scrollback_lines(scroll(0, 1_000)), SCROLLBACK_LINES);
    // Scrollback can grow between `pane get` and the read: the full window.
    assert_eq!(scrollback_lines(scroll(12, 89)), SCROLLBACK_LINES);
    assert_eq!(scrollback_lines(scroll(0, 0)), SCROLLBACK_LINES);
    assert_eq!(scrollback_lines(None), SCROLLBACK_LINES);
}

/// #702 send-hard-timeout: a send whose agent stays locked by another operation for its whole
/// deadline gives up with exit 75, queues nothing, and holds no lock afterwards.
#[test]
fn a_send_gives_up_at_its_deadline_while_the_agent_stays_locked_and_queues_nothing() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let queued_before = agent::queued_prompts(&manager.queue("worker").unwrap()).unwrap();
    let holder = manager.lock("worker").expect("first lock is free");
    let started = std::time::Instant::now();
    let error = manager
        .send_identified(
            "worker",
            "never typed",
            DrainOptions {
                deadline: Some(Duration::from_millis(300)),
                ..DrainOptions::default()
            },
            Some("hard-deadline-lock"),
            None,
        )
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    assert!(error.to_string().contains("nothing was queued"), "{error}");
    assert!(error.to_string().contains("send deadline"), "{error}");
    assert!(elapsed < Duration::from_secs(20), "{elapsed:?}");
    assert_eq!(
        agent::queued_prompts(&manager.queue("worker").unwrap()).unwrap(),
        queued_before
    );
    drop(holder);
    // The send that gave up holds nothing: the lock is free at once.
    let system = agent::SystemRuntime::default();
    let free = agent::UntilRuntime::after(&system, Duration::from_secs(5));
    let _free = manager
        .lock_with_runtime("worker", &free)
        .expect("lock free after the send gave up");
}

/// #702 send-hard-timeout: a send whose pane never becomes ready gives up at its deadline, not
/// at its much longer readiness timeout; the prompt stays pending, safe to send again, and every
/// lock is released, so the next send is not blocked.
#[test]
fn a_send_whose_pane_never_becomes_ready_gives_up_at_its_deadline_and_releases_every_lock() {
    let fixture = Fixture::new();
    // #2575 agentctl-lib-tests-parallel-flake: on the shared `owned` pane this send queued behind
    // other tests' holds of that pane's target lock, and its 400 ms ran out there.
    fixture.use_pane("never-ready-2575");
    fixture.start(None);
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let manager = fixture.manager();
    let ready_timeout = Duration::from_secs(900);
    let started = std::time::Instant::now();
    // A slash command waits for an idle pane, even for a Codex that takes follow-ups.
    let error = manager
        .send_identified(
            "worker",
            "/status",
            DrainOptions {
                ready_timeout,
                deadline: Some(Duration::from_millis(400)),
                ..DrainOptions::default()
            },
            Some("hard-deadline-ready"),
            None,
        )
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(matches!(error, AgentError::Pending(_)), "{error}");
    assert_eq!(error.exit_code(), 75);
    // The deadline ended it, in whichever wait it landed (#2575): the first probe, or the
    // lock-free wait between probes, which alone adds "holding no lock". The lock checks below
    // prove that nothing stays held.
    assert!(error.to_string().contains("the send deadline"), "{error}");
    // A hang backstop, never a speed budget: it only tells the deadline apart from the readiness
    // timeout this send must not wait out.
    assert!(elapsed < ready_timeout / 3, "{elapsed:?}");
    let queue = manager.queue("worker").unwrap();
    assert_eq!(
        agent::message_state(&queue, "hard-deadline-ready").unwrap(),
        Some(agent::QueueMessageState::Pending)
    );
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    let system = agent::SystemRuntime::default();
    let free = agent::UntilRuntime::after(&system, Duration::from_secs(5));
    let _free = manager
        .lock_with_runtime("worker", &free)
        .expect("agent lock free after the deadline");
    let queue_lock = agent::open_private_lock(&queue.join(".delivery.lock"), "queue lock").unwrap();
    assert!(
        fs2::FileExt::try_lock_exclusive(&queue_lock).is_ok(),
        "queue delivery lock free after the deadline"
    );
}

/// #702 send-hard-timeout: the deadline is the call's own when it sets one, else the registry's
/// settings.json `send_deadline_seconds`, else 10 minutes.
#[test]
fn the_send_deadline_is_the_calls_then_the_registrys_then_ten_minutes() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let registry = fixture.root.join("registry");
    assert_eq!(manager.send_deadline(), Duration::from_secs(600));
    assert_eq!(
        manager.with_send_deadline(DrainOptions::default()).deadline,
        Some(Duration::from_secs(600))
    );
    fs::create_dir_all(&registry).unwrap();
    fs::write(
        registry.join("settings.json"),
        r#"{"send_deadline_seconds": 300}"#,
    )
    .unwrap();
    assert_eq!(
        manager.with_send_deadline(DrainOptions::default()).deadline,
        Some(Duration::from_secs(300))
    );
    let call = DrainOptions {
        deadline: Some(Duration::from_secs(5)),
        ..DrainOptions::default()
    };
    assert_eq!(
        manager.with_send_deadline(call).deadline,
        Some(Duration::from_secs(5))
    );
}

/// #703 send-lock-free-wait: a send waiting for its pane to become ready holds no lock, so
/// another operation (here a plain lifecycle lock, as `stop` or the chat bridge takes) gets the
/// agent meanwhile; once the pane is idle the waiting send types its prompt.
#[test]
fn a_send_waiting_for_readiness_holds_no_lock_and_types_once_the_pane_is_idle() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let runs_before = fixture.client.runs.lock().unwrap().len();
    std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            fixture.manager().send_identified(
                "worker",
                "/status",
                DrainOptions {
                    // Generous hang guards only: the sender must
                    // outlive this test's own waits below, which it
                    // does only if its budgets are not the same size
                    // as theirs.
                    ready_timeout: Duration::from_secs(300),
                    working_timeout: Duration::from_millis(50),
                    deadline: Some(Duration::from_secs(300)),
                    ..DrainOptions::default()
                },
                Some("lock-free-wait"),
                None,
            )
        });
        // Wait until the prompt is queued and the first probe has found the pane busy.
        let queue = fixture.manager().queue("worker").unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(180);
        while agent::message_state(&queue, "lock-free-wait").unwrap()
            != Some(agent::QueueMessageState::Pending)
            && std::time::Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            agent::message_state(&queue, "lock-free-wait").unwrap(),
            Some(agent::QueueMessageState::Pending),
            "the waiting send never queued its prompt"
        );
        // The proof is a condition, not a duration: the lifecycle lock
        // is taken while the pane is still working and the send is
        // still waiting. A probe holds that lock during its drain
        // attempt — which itself queues behind other tests on the
        // shared target lock — so try briefly and retry until a gap
        // between probes, with the guard only reporting a hang.
        let system = agent::SystemRuntime::default();
        let until = std::time::Instant::now() + Duration::from_secs(180);
        let other = loop {
            let bounded = agent::UntilRuntime::after(&system, Duration::from_millis(200));
            match fixture.manager().lock_with_runtime("worker", &bounded) {
                Ok(lock) => break lock,
                Err(error) => {
                    assert!(
                        std::time::Instant::now() < until,
                        "the waiting send never left the lifecycle lock free: {error}"
                    );
                    assert!(!sender.is_finished(), "the waiting send gave up");
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        assert_eq!(
            *fixture.client.status.lock().unwrap(),
            Some("working".to_owned()),
            "the lock was taken only after the pane went idle"
        );
        drop(other);
        assert!(!sender.is_finished());
        *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
        let result = sender.join().unwrap().expect("typed once the pane is idle");
        assert_eq!(result.message_id, "lock-free-wait");
        assert!(result.delivered.contains(&"lock-free-wait".to_owned()));
    });
    assert!(fixture.client.runs.lock().unwrap().len() > runs_before);
}

/// The incident shape: a working pane whose frame has no composer kept a
/// plain drain's locked probes back to back, so the lifecycle lock was
/// held for nearly the whole drain. The drain now polls a readiness
/// signature lock-free. A competitor takes the lifecycle and delivery
/// locks, several polls pass with no locked attempt — an expired item
/// only housekeeping removes stays put — and the prompt types once when
/// the pane goes idle.
#[test]
fn a_drain_polls_a_working_pane_without_holding_its_locks() {
    let fixture = Fixture::new();
    fixture.use_pane("lock-free-drain-poll");
    fixture.start(None);
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    *fixture.client.screen.lock().unwrap() = Some("damaged frame, no composer".to_owned());
    let manager = fixture.manager();
    let _ = manager.send_identified(
        "worker",
        "/status",
        DrainOptions {
            ready_timeout: Duration::ZERO,
            ..DrainOptions::default()
        },
        Some("lock-free-drain"),
        None,
    );
    let queue = manager.queue("worker").unwrap();
    let queued_before = fs::read_to_string(queue.join("inbox/lock-free-drain.json")).unwrap();
    std::thread::scope(|scope| {
        let drainer = scope.spawn(|| {
            fixture.manager().drain(
                "worker",
                DrainOptions {
                    ready_timeout: Duration::from_secs(300),
                    working_timeout: Duration::from_millis(50),
                    deadline: Some(Duration::from_secs(300)),
                    ..DrainOptions::default()
                },
            )
        });
        // Plant an item only a locked attempt's housekeeping removes,
        // once the drain's first attempt has recorded the busy pane.
        let until = std::time::Instant::now() + Duration::from_secs(180);
        let inbox = queue.join("inbox");
        let queued = inbox.join("lock-free-drain.json");
        while fs::read_to_string(&queued).unwrap_or_default() == queued_before {
            assert!(std::time::Instant::now() < until, "the drain never probed");
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut expired: Value =
            serde_json::from_str(&fs::read_to_string(&queued).unwrap()).unwrap();
        expired["id"] = json!("expired-1");
        expired["queued_at"] = json!(1.0);
        if let Some(document) = expired.as_object_mut() {
            document.remove("delivery_error");
        }
        fs::write(
            inbox.join("expired-1.json"),
            serde_json::to_string(&expired).unwrap(),
        )
        .unwrap();
        let polls = fixture.client.pane_info_calls.load(Ordering::Relaxed);
        // The competitor takes both locks while the pane is still
        // working. Brief tries cover the first attempt's tail; the
        // condition that matters is holding them across several polls.
        let system = agent::SystemRuntime::default();
        let other = loop {
            let bounded = agent::UntilRuntime::after(&system, Duration::from_millis(200));
            match fixture.manager().lock_with_runtime("worker", &bounded) {
                Ok(lock) => break lock,
                Err(error) => {
                    assert!(
                        std::time::Instant::now() < until,
                        "the drain never left the lifecycle lock free: {error}"
                    );
                    assert!(!drainer.is_finished(), "the drain gave up");
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        let delivery =
            agent::open_private_lock(&queue.join(".delivery.lock"), "queue lock").unwrap();
        fs2::FileExt::try_lock_exclusive(&delivery)
            .expect("the delivery lock is free while the drain polls");
        while fixture.client.pane_info_calls.load(Ordering::Relaxed) < polls + 4 {
            assert!(
                std::time::Instant::now() < until,
                "the drain stopped polling"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            inbox.join("expired-1.json").exists(),
            "a locked attempt ran at poll frequency"
        );
        assert_eq!(
            *fixture.client.status.lock().unwrap(),
            Some("working".to_owned())
        );
        drop(other);
        drop(delivery);
        *fixture.client.screen.lock().unwrap() = None;
        *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
        let result = drainer
            .join()
            .unwrap()
            .expect("typed once the pane is idle");
        assert_eq!(result.delivered, vec!["lock-free-drain".to_owned()]);
        assert!(!inbox.join("expired-1.json").exists());
    });
    let runs = fixture.client.runs.lock().unwrap();
    assert_eq!(
        runs.iter().filter(|run| run.contains("/status")).count(),
        1,
        "the prompt typed exactly once: {runs:?}"
    );
}

/// #3412 review: `drain_one`'s zero-timeout probes kept probe wording, so
/// a staged foreign draft classified as busyness and held a serial watcher
/// pass for the whole budget. A probe serving a real budget names the
/// composer at once; a genuine zero budget keeps probe wording.
#[test]
fn drain_one_keeps_the_composer_occupied_ending_for_a_foreign_draft() {
    let fixture = Fixture::new();
    fixture.use_pane("drain-one-occupied");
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
    let rule = "─".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "Muse Code 1.4.0\n{rule}\n❯ a person's draft\n{rule}\n\
         kiki · xhigh · /work · Auto-review\n"
    ));
    assert_eq!(manager.status("worker").unwrap()["agent_status"], "staged");
    agent::enqueue(
        &manager.queue("worker").unwrap(),
        "queued",
        Some("queued-1"),
    )
    .unwrap();
    let result = manager
        .drain_one(
            "worker",
            "queued-1",
            DrainOptions {
                ready_timeout: Duration::from_secs(60),
                deadline: Some(Duration::from_secs(75)),
                ..DrainOptions::default()
            },
        )
        .unwrap();
    assert_eq!(result.pending, ["queued-1"], "{result:?}");
    assert!(
        result
            .blocked
            .as_deref()
            .is_some_and(|blocked| blocked.contains("composer occupied")),
        "{result:?}"
    );
    let probe = manager
        .drain_one(
            "worker",
            "queued-1",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                deadline: Some(Duration::from_secs(75)),
                ..DrainOptions::default()
            },
        )
        .unwrap();
    assert!(
        probe
            .blocked
            .as_deref()
            .is_some_and(|blocked| blocked.contains("last status=staged")),
        "{probe:?}"
    );
}

/// #3412 review, the smaller loop facts: locked attempts keep a lock-free
/// gap even when the gate looks ready at once, a replaced record earns an
/// attempt whatever its new pane looks like, and the composer-unreadable
/// backoff belongs to the blocked prompt rather than to the loop.
#[test]
fn the_probe_loop_spaces_attempts_notices_replacements_and_resets_per_prompt() {
    let fixture = Fixture::new();
    fixture.use_pane("probe-loop-facts");
    fixture.start(None);
    let manager = fixture.manager();
    let options = DrainOptions::default();
    let busy = Some("pane did not become idle/done within 0s; last status=working");
    // The pane looks ready on the first look, and the first look still
    // waits out the probe interval. The one exception is the final
    // attempt, when less than an interval of budget is left; Python's
    // fake clock pins that case without a wall-clock assertion.
    *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
    let mut probe = ProbeLoop::default();
    let started = Instant::now();
    assert!(manager.await_next_probe(
        &mut probe,
        "worker",
        &options,
        started,
        Duration::from_secs(60),
        None,
        busy,
    ));
    assert!(
        started.elapsed() >= READINESS_PROBE_INTERVAL,
        "the attempt followed the last one with no lock-free gap"
    );
    // A record replaced before the first gate sample earns an attempt
    // instead of waiting for housekeeping, however unready its new pane
    // looks. The attempt seeds the identity it answered for, which is
    // what the sample compares against; with empty memory the sample
    // just made the replacement its baseline.
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    *fixture.client.screen.lock().unwrap() = Some("damaged frame, no composer".to_owned());
    let mut probe = ProbeLoop::default();
    let mut record = manager.load("worker").unwrap();
    probe.note_attempt(&record);
    record.token = "replacement".to_owned();
    manager.save(&record).unwrap();
    let started = Instant::now();
    assert!(manager.await_next_probe(
        &mut probe,
        "worker",
        &options,
        started,
        Duration::from_secs(60),
        None,
        busy,
    ));
    assert!(
        started.elapsed() < PROBE_HOUSEKEEPING_INTERVAL,
        "the replacement waited for housekeeping"
    );
    // Two delays spent on one prompt exhaust the default attempt bound,
    // and the next unreadable prompt gets its own delays.
    let detail = "composer_unreadable: the pane shows no composer";
    let mut probe = ProbeLoop::default();
    let started = Instant::now();
    for expected in agent::COMPOSER_RETRY_DELAYS[..2].iter() {
        assert_eq!(
            probe.composer_delay(
                detail,
                Some("a"),
                &options,
                started,
                Duration::from_secs(600)
            ),
            Some(*expected)
        );
        probe.composer_retries += 1;
    }
    assert_eq!(
        probe.composer_delay(
            detail,
            Some("a"),
            &options,
            started,
            Duration::from_secs(600)
        ),
        None
    );
    assert_eq!(
        probe.composer_delay(
            detail,
            Some("b"),
            &options,
            started,
            Duration::from_secs(600)
        ),
        Some(agent::COMPOSER_RETRY_DELAYS[0])
    );
}
