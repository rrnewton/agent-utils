//! #2640 agentctl-py-drain-relocks-delivery-under-pane-lock: a drain
//! never waits for queue delivery while it holds the pane. The
//! competitor here is the documented order itself: it takes the queue
//! delivery lock first and then waits for the same host-wide pane lock,
//! as rename, move, repair and revive paths do. No drain here has a
//! lock timeout or a deadline, so a pane-then-delivery wait would be
//! permanent rather than merely long; the competitor's own pane wait is
//! bounded, so a red run reports the wedge instead of hanging.

use super::*;
use fs2::FileExt as _;
use std::thread;

/// When the delivery-then-pane competitor arrives.
#[derive(Clone, Copy, PartialEq)]
enum Arrives {
    /// At the first visible-screen read: the readiness gate, with the
    /// pane held and delivery released.
    Readiness,
    /// As typing starts, with the item claimed and delivery released.
    Typing,
}

/// One fake pane whose status the test moves, beside one competitor in
/// the documented lock order.
struct Contended {
    inner: FakeAgent,
    root: PathBuf,
    pane: String,
    status: Arc<Mutex<String>>,
    /// A working pane becomes idle once two checks have seen it working,
    /// so a recheck and the wait it returns to both look at it.
    flip_working: bool,
    working_reads: AtomicU64,
    events: Arc<Mutex<Vec<String>>>,
    arrives: Arrives,
    under_pane: Arc<dyn Fn() + Send + Sync>,
    started: AtomicBool,
    competitor: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Contended {
    fn new(
        inner: FakeAgent,
        root: &Path,
        pane: &str,
        status: Arc<Mutex<String>>,
        flip_working: bool,
        arrives: Arrives,
        under_pane: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner,
            root: root.to_path_buf(),
            pane: pane.to_owned(),
            status,
            flip_working,
            working_reads: AtomicU64::new(0),
            events: Arc::new(Mutex::new(Vec::new())),
            arrives,
            under_pane: Arc::new(under_pane),
            started: AtomicBool::new(false),
            competitor: Mutex::new(None),
        }
    }

    fn start_competitor(&self) {
        if self.started.swap(true, AtomicOrdering::SeqCst) {
            return;
        }
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let root = self.root.clone();
        let pane = self.pane.clone();
        let events = Arc::clone(&self.events);
        let under_pane = Arc::clone(&self.under_pane);
        let handle = thread::spawn(move || {
            let delivery = open_private_lock(&root.join(".delivery.lock"), "held test lock")
                .expect("competitor opens delivery");
            delivery
                .lock_exclusive()
                .expect("competitor takes delivery");
            let _ = held_tx.send(());
            // Bounded only so a wedged drain is reported by the missing
            // event below, never by a hung suite.
            if let Ok(_pane) =
                lock_target_within(&pane, "host-wide target lock", Duration::from_secs(10))
            {
                events.lock().unwrap().push("competitor".to_owned());
                under_pane();
            }
        });
        *self.competitor.lock().unwrap() = Some(handle);
        held_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("competitor holds delivery");
    }

    fn finish(&self) -> Vec<String> {
        if let Some(handle) = self.competitor.lock().unwrap().take() {
            handle.join().expect("competitor finishes");
        }
        self.events.lock().unwrap().clone()
    }
}

impl AgentApi for Contended {
    fn panes(&self) -> crate::error::Result<Vec<Pane>> {
        self.inner.panes()
    }

    fn pane_info(&self, pane_id: &str) -> crate::error::Result<AgentPaneInfo> {
        let mut info = self.inner.pane_info(pane_id)?;
        let status = self.status.lock().unwrap().clone();
        if status == "working"
            && self.flip_working
            && self.working_reads.fetch_add(1, AtomicOrdering::SeqCst) + 1 >= 2
        {
            *self.status.lock().unwrap() = "idle".to_owned();
        }
        info.status = status;
        Ok(info)
    }

    fn workspace_label(&self, workspace_id: &str) -> crate::error::Result<String> {
        self.inner.workspace_label(workspace_id)
    }

    fn run(&self, pane_id: &str, text: &str) -> crate::error::Result<()> {
        self.inner.run(pane_id, text)
    }

    fn wait_agent_status(
        &self,
        pane_id: &str,
        status: &str,
        timeout_ms: u64,
    ) -> crate::error::Result<()> {
        self.inner.wait_agent_status(pane_id, status, timeout_ms)
    }

    fn read(
        &self,
        pane_id: &str,
        source: &str,
        lines: Option<usize>,
    ) -> crate::error::Result<String> {
        if self.arrives == Arrives::Readiness && source == "visible" {
            self.start_competitor();
        }
        self.inner.read(pane_id, source, lines)
    }

    fn submit_with_runtime(
        &self,
        pane_id: &str,
        text: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Submission> {
        if self.arrives == Arrives::Typing {
            self.start_competitor();
        }
        self.events
            .lock()
            .unwrap()
            .push(format!("prompt:{}", self.status.lock().unwrap()));
        self.inner.submit_with_runtime(pane_id, text, runtime)
    }

    fn recover_stale_draft_with_runtime(
        &self,
        pane_id: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Option<String>> {
        self.inner
            .recover_stale_draft_with_runtime(pane_id, runtime)
    }

    fn harness_identity(
        &self,
        pane_id: &str,
        kind: &str,
    ) -> crate::error::Result<Option<CustomProcessIdentity>> {
        self.inner.harness_identity(pane_id, kind)
    }

    fn verify_harness_identity(
        &self,
        pane_id: &str,
        expected: &CustomProcessIdentity,
    ) -> crate::error::Result<bool> {
        self.inner.verify_harness_identity(pane_id, expected)
    }
}

fn pane_only(pane: &str) -> Target {
    Target {
        pane_id: Some(pane.to_owned()),
        ..Target::default()
    }
}

fn unbounded() -> DrainOptions {
    DrainOptions {
        ready_timeout: Duration::from_secs(5),
        lock_timeout: None,
        deadline: None,
        ..DrainOptions::default()
    }
}

#[test]
fn readiness_yields_the_pane_then_rechecks_before_typing() {
    let pane = "w1:p-lock-order-readiness-2640";
    let directory = TestDirectory::new("lock-order-readiness");
    enqueue(directory.path(), "hello", Some("m1")).unwrap();
    let status = Arc::new(Mutex::new("idle".to_owned()));
    let moved = Arc::clone(&status);
    let fake = Contended::new(
        FakeAgent::with_pane(&["idle"], pane),
        directory.path(),
        pane,
        status,
        true,
        Arrives::Readiness,
        move || *moved.lock().unwrap() = "working".to_owned(),
    );
    let result = drain_with_runtime(
        &fake,
        &pane_only(pane),
        directory.path(),
        unbounded(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(fake.finish(), ["competitor", "prompt:idle"]);
    assert!(
        fake.working_reads.load(AtomicOrdering::SeqCst) >= 2,
        "readiness was not rechecked after the yield"
    );
    assert_eq!(result.delivered, ["m1"], "{result:?}");
    assert_eq!(fake.inner.runs(), ["hello"]);
}

#[test]
fn a_blocked_readiness_is_rechecked_after_the_competitor() {
    let pane = "w1:p-lock-order-blocked-2640";
    let directory = TestDirectory::new("lock-order-blocked");
    enqueue(directory.path(), "hello", Some("m1")).unwrap();
    let status = Arc::new(Mutex::new("blocked".to_owned()));
    let moved = Arc::clone(&status);
    let fake = Contended::new(
        FakeAgent::with_pane(&["blocked"], pane),
        directory.path(),
        pane,
        status,
        false,
        Arrives::Readiness,
        move || *moved.lock().unwrap() = "idle".to_owned(),
    );
    let result = drain_with_runtime(
        &fake,
        &pane_only(pane),
        directory.path(),
        unbounded(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(fake.finish(), ["competitor", "prompt:idle"]);
    assert_eq!(result.delivered, ["m1"], "{result:?}");
}

#[test]
fn an_item_retired_during_the_yield_is_never_typed() {
    let pane = "w1:p-lock-order-retired-2640";
    let directory = TestDirectory::new("lock-order-retired");
    let root = directory.path().to_path_buf();
    enqueue(&root, "hello", Some("m1")).unwrap();
    let retired = root.clone();
    let fake = Contended::new(
        FakeAgent::with_pane(&["idle"], pane),
        &root,
        pane,
        Arc::new(Mutex::new("idle".to_owned())),
        false,
        Arrives::Readiness,
        move || {
            fs::create_dir_all(retired.join("cancelled")).unwrap();
            fs::rename(
                retired.join("inbox/m1.json"),
                retired.join("cancelled/m1.json"),
            )
            .unwrap();
        },
    );
    let result = drain_with_runtime(
        &fake,
        &pane_only(pane),
        &root,
        unbounded(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(fake.finish(), ["competitor"]);
    assert!(fake.inner.runs().is_empty(), "{result:?}");
    assert!(result.delivered.is_empty(), "{result:?}");
}

#[test]
fn typing_yields_the_pane_before_the_commit_lock() {
    let pane = "w1:p-lock-order-typing-2640";
    let directory = TestDirectory::new("lock-order-typing");
    enqueue(directory.path(), "hello", Some("m1")).unwrap();
    let fake = Contended::new(
        FakeAgent::with_pane(&["idle"], pane),
        directory.path(),
        pane,
        Arc::new(Mutex::new("idle".to_owned())),
        false,
        Arrives::Typing,
        || {},
    );
    let result = drain_with_runtime(
        &fake,
        &pane_only(pane),
        directory.path(),
        unbounded(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(fake.finish(), ["prompt:idle", "competitor"]);
    assert_eq!(result.delivered, ["m1"], "{result:?}");
    assert_eq!(fake.inner.runs(), ["hello"]);
    assert!(directory.path().join("processed/m1.json").exists());
}

#[test]
fn a_batch_yields_the_pane_before_its_commit_lock() {
    let pane = "w1:p-lock-order-batch-2640";
    let directory = TestDirectory::new("lock-order-batch");
    let (inner, mut target) =
        working_claude(crate::submission::fake::FakeScreen::new("claude", true));
    target.pane_id = Some(pane.to_owned());
    enqueue(
        directory.path(),
        "[from a via agentctl] note a",
        Some("note-a"),
    )
    .unwrap();
    enqueue(
        directory.path(),
        "[from b via agentctl] note b",
        Some("note-b"),
    )
    .unwrap();
    let fake = Contended::new(
        inner.on_pane(pane),
        directory.path(),
        pane,
        Arc::new(Mutex::new("working".to_owned())),
        false,
        Arrives::Typing,
        || {},
    );
    let result = drain_with_runtime(
        &fake,
        &target,
        directory.path(),
        DrainOptions {
            lock_timeout: None,
            deadline: None,
            ..while_working_batched()
        },
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(fake.finish(), ["prompt:working", "competitor"]);
    assert_eq!(result.delivered, ["note-a", "note-b"], "{result:?}");
    assert_eq!(
        fake.inner.screen.as_ref().unwrap().state().pastes.len(),
        1,
        "the batch was typed as one prompt"
    );
}

#[test]
fn a_caller_holding_delivery_drains_without_yielding_it() {
    // The counted hold is the caller's (#1723): the drain takes the pane
    // after delivery and never unlocks a lock it does not own.
    let pane = "w1:p-lock-order-outer-2640";
    let directory = TestDirectory::new("lock-order-outer");
    enqueue(directory.path(), "hello", Some("m1")).unwrap();
    let delivery_path = directory.path().join(".delivery.lock");
    let _delivery = agent_queue::fsio::lock_exclusive_blocking(
        open_private_lock(&delivery_path, "queue delivery lock").unwrap(),
        &delivery_path,
        "queue delivery lock",
    )
    .unwrap();
    let fake = FakeAgent::with_pane(&["idle"], pane);
    let result = drain_with_runtime(
        &fake,
        &pane_only(pane),
        directory.path(),
        unbounded(),
        &FakeRuntime::default(),
    )
    .unwrap();
    assert_eq!(result.delivered, ["m1"], "{result:?}");
    assert_eq!(fake.runs(), ["hello"]);
}
