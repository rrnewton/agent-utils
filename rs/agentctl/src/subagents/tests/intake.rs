//! #699 queue-beside-typing: a queue-only send never waits for typing, and still never runs
//! beside an operation that moves or replaces its agent.

use super::herdr_compatibility::MuseEditor;
use super::*;
use std::sync::mpsc;

const SOON: Duration = Duration::from_secs(20);
/// Longest a held delivery waits for the test to let it go on.
const HELD_AT_MOST: Duration = Duration::from_secs(60);

fn busy_muse<'a>(fixture: &'a Fixture, pane: &str) -> ManagedAgents<'a, Fake> {
    fixture.use_pane(pane);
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
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let mut editor = MuseEditor::new("Launch overrides", false, None);
    editor.busy = true;
    *fixture.client.muse_editor.lock().unwrap() = Some(editor);
    manager
}

fn queue(manager: &ManagedAgents<'_, Fake>, text: &str, id: &str) -> Result<QueueResult> {
    manager.queue_identified("worker", text, None, None, Some(id))
}

#[test]
fn a_queue_only_send_is_stored_while_a_delivery_is_still_typing() {
    let fixture = Fixture::new();
    let manager = busy_muse(&fixture, "intake-beside");
    queue(&manager, "typed slowly", "first").unwrap();
    let (typing, started) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let held_for = Arc::new(Mutex::new(None));
    let held = Arc::clone(&held_for);
    *fixture.client.on_paste.lock().unwrap() = Some(Box::new(move |_| {
        // The paste is in the pane and the delivery holds every lock it types under. It
        // stays there until the test has its answer, or until the send has plainly waited.
        let _ = typing.send(());
        *held.lock().unwrap() = Some(released.recv_timeout(SOON).is_ok());
    }));
    std::thread::scope(|scope| {
        let delivery = scope.spawn(|| {
            manager.drain(
                "worker",
                DrainOptions {
                    ready_timeout: Duration::from_secs(5),
                    working_timeout: Duration::from_millis(50),
                    deliver_while_working: true,
                    max_items: Some(1),
                    ..DrainOptions::default()
                },
            )
        });
        started.recv_timeout(SOON).expect("the delivery types");
        let second = queue(&manager, "queued beside it", "second").unwrap();
        assert_eq!(second.outcome, agent::QueueOutcome::Pending);
        // The same id again is the same message, answered without waiting either.
        assert_eq!(
            queue(&manager, "queued beside it", "second")
                .unwrap()
                .pending,
            ["second"]
        );
        let _ = release.send(());
        assert_eq!(delivery.join().unwrap().unwrap().delivered, ["first"]);
    });
    assert_eq!(
        *held_for.lock().unwrap(),
        Some(true),
        "both sends were answered while the delivery was still typing"
    );
    assert!(manager
        .queue("worker")
        .unwrap()
        .join("inbox/second.json")
        .exists());
}

#[test]
fn prompts_queued_beside_a_delivery_are_typed_once_each_and_in_order() {
    let fixture = Fixture::new();
    let manager = busy_muse(&fixture, "intake-order");
    queue(&manager, "prompt number 0", "p-0").unwrap();
    let (typing, started) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let first = AtomicBool::new(true);
    *fixture.client.on_paste.lock().unwrap() = Some(Box::new(move |_| {
        if first.swap(false, Ordering::SeqCst) {
            let _ = typing.send(());
            let _ = released.recv_timeout(HELD_AT_MOST);
        }
    }));
    let options = || DrainOptions {
        ready_timeout: Duration::from_secs(5),
        working_timeout: Duration::from_millis(50),
        deliver_while_working: true,
        ..DrainOptions::default()
    };
    let expected: Vec<String> = (0..6).map(|n| format!("p-{n}")).collect();
    let mut delivered = std::thread::scope(|scope| {
        let delivery = scope.spawn(|| manager.drain("worker", options()));
        started.recv_timeout(SOON).expect("the delivery types");
        for n in 1..6 {
            let asked = std::time::Instant::now();
            let sent = queue(&manager, &format!("prompt number {n}"), &format!("p-{n}")).unwrap();
            assert_eq!(sent.pending, [format!("p-{n}")]);
            println!("send {n} answered after {:?}", asked.elapsed());
        }
        let _ = release.send(());
        delivery.join().unwrap().unwrap().delivered
    });
    // What came too late for that delivery is the next one's.
    for _ in 0..expected.len() {
        if delivered.len() < expected.len() {
            delivered.extend(manager.drain("worker", options()).unwrap().delivered);
        }
    }
    assert_eq!(delivered, expected);
    let typed: Vec<String> = fixture
        .client
        .literal_pastes
        .lock()
        .unwrap()
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    let wanted: Vec<String> = (0..6)
        .map(|n| format!("{BRACKETED_PASTE_START}prompt number {n}{BRACKETED_PASTE_END}"))
        .collect();
    assert_eq!(typed, wanted);
}

#[test]
fn a_queue_only_send_waits_for_any_holder_that_is_not_a_delivery() {
    let fixture = Fixture::new();
    let manager = busy_muse(&fixture, "intake-mover");
    let mover = manager.lock("worker").unwrap();
    std::thread::scope(|scope| {
        let (done, answered) = mpsc::channel();
        let manager = &manager;
        scope.spawn(move || {
            let result = queue(manager, "after the move", "waits");
            let _ = done.send(result.map(|sent| sent.pending));
        });
        assert!(
            answered.recv_timeout(Duration::from_millis(500)).is_err(),
            "nothing may be queued while the agent can still move"
        );
        assert!(!manager
            .queue("worker")
            .unwrap()
            .join("inbox/waits.json")
            .exists());
        drop(mover);
        assert_eq!(answered.recv_timeout(SOON).unwrap().unwrap(), ["waits"]);
    });
}

#[test]
fn a_delivery_keeps_the_agent_in_place_until_a_sender_beside_it_is_done() {
    let fixture = Fixture::new();
    let manager = busy_muse(&fixture, "intake-exit");
    let locks = fixture.root.join("registry/locks");
    std::thread::scope(|scope| {
        let lifecycle = manager.lock("worker").unwrap();
        let mark = manager.mark_typing("worker").expect("marked");
        let sender =
            agent::open_private_lock(&locks.join("worker.intake.lock"), "test sender").unwrap();
        FileExt::try_lock_shared(&sender).unwrap();
        let (done, ended) = mpsc::channel();
        scope.spawn(move || {
            drop(mark);
            drop(lifecycle);
            let _ = done.send(());
        });
        assert!(ended.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(
            manager.try_lock("worker").is_err(),
            "nothing else can take the agent while a sender is writing"
        );
        FileExt::unlock(&sender).unwrap();
        ended.recv_timeout(SOON).unwrap();
        drop(manager.try_lock("worker").expect("free again"));
    });
}

#[test]
fn a_stopped_or_replaced_recipient_is_refused_beside_a_delivery_too() {
    let fixture = Fixture::new();
    let manager = busy_muse(&fixture, "intake-refuse");
    let _lifecycle = manager.lock("worker").unwrap();
    let _mark = manager.mark_typing("worker").expect("marked");
    let refused = manager.queue_identified_for_generation(
        "worker",
        "for the one before",
        Some("stale"),
        "another-token",
    );
    assert!(refused.is_err(), "{refused:?}");
    let mut record = manager.load("worker").unwrap();
    record.paused = true;
    manager.save(&record).unwrap();
    assert!(queue(&manager, "to a paused agent", "paused").is_err());
    let inbox = manager.queue("worker").unwrap().join("inbox");
    assert!(!inbox.join("stale.json").exists() && !inbox.join("paused.json").exists());
}
