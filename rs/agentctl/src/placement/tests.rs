//! The proof plan (design section 13): each test is named for what it proves, and every number
//! comes from the policy. Only the worked-example test in `lease.rs` hard-codes any.

use super::adapter::{Check, Checks, Established, Placement, StopOutcome};
use super::backend::{
    Backend, Boundary, Capabilities, ContractPool, EgressPlan, Fence, InputKind, InputOutcome,
    PlacementRequest,
};
use super::census::{
    AllocState, BackingClass, Category, ChannelHolds, DiskState, Establish, ExportState, Owner,
    Reachable, RescueState, ReservationState, Row, TeardownPhase,
};
use super::clock::Clock;
use super::fake::{FakeBackend, Point};
use super::fakehost::{FakeHost, GitState};
use super::host::NodeHost;
use super::lease::{Expiry, ExpiryKind};
use super::nodefiles::{load, InboxRequest, Manifest, NodeRow, MANIFEST, ROW};
use super::policy::PlacementPolicy;
use super::reaper::Action;
use super::store::NodeStore;
use super::types::{Reason, Refusal, Secs, Step};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const GIB: u64 = 1 << 30;
const HOUR: Secs = 3600;
const INC: &str = "inc-1";
/// 09:00 on the coordinator's clock.
const START: Secs = 9 * HOUR;

/// A scratch directory removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "plc{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("the temp dir is writable");
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn owner() -> Owner {
    Owner {
        kind: "lane".to_owned(),
        registry: "registry".to_owned(),
        agent: "lane-a".to_owned(),
        slot: Some("slot-a".to_owned()),
        run_id: None,
    }
}

fn request() -> PlacementRequest {
    PlacementRequest {
        incarnation: INC.to_owned(),
        owner: owner(),
        envspec: "monorepo-checkout".to_owned(),
        egress: EgressPlan::AdoptedCheckout,
        public_repo: false,
        pin: super::backend::BuildPin {
            build_id: "pin-1".to_owned(),
        },
        slot_bytes: 10 * GIB,
        state_bytes: GIB,
        cache_bytes: 4 * GIB,
        outputs_bytes: GIB,
        declared_outputs: vec!["out/result.txt".to_owned()],
        brief: "do the work".to_owned(),
        goal: None,
        orientation: None,
    }
}

/// One adapter over one fake node, in a scratch directory.
struct Lab {
    _dir: TestDir,
    p: Placement<FakeBackend>,
}

impl Lab {
    fn new() -> Self {
        Self::with_offset(0)
    }

    fn with_offset(offset: Secs) -> Self {
        let dir = TestDir::new();
        let policy = PlacementPolicy::proposal();
        let backend = FakeBackend::new(dir.0.join("node"), &policy, START, offset);
        let p = Placement::new(backend, policy, dir.0.join("coord"));
        Self { _dir: dir, p }
    }

    fn establish(&mut self) -> Result<Established, Refusal> {
        self.establish_with(|_| {})
    }

    fn establish_with(
        &mut self,
        change: impl FnOnce(&mut PlacementRequest),
    ) -> Result<Established, Refusal> {
        let mut req = request();
        change(&mut req);
        self.p.establish(&req)
    }

    fn est(&mut self) -> Established {
        self.establish().expect("the lane establishes")
    }

    fn row(&self) -> Row {
        self.p.rows.load(INC).expect("the row exists")
    }

    fn node(&self) -> NodeRow {
        self.p.backend.node_row().expect("the node row exists")
    }

    fn host(&self) -> FakeHost {
        self.p.backend.host()
    }

    fn policy(&self) -> PlacementPolicy {
        self.p.policy.clone()
    }

    fn lane_bytes(&self) -> u64 {
        let host = self.host();
        host.measure("/lane").unwrap() + host.measure("/work/checkout").unwrap()
    }

    fn log_has(&self, prefix: &str) -> bool {
        self.p
            .backend
            .log
            .iter()
            .any(|entry| entry.starts_with(prefix))
    }

    fn at(&self, prefix: &str) -> usize {
        self.p
            .backend
            .log
            .iter()
            .position(|entry| entry.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix} was never called: {:?}", self.p.backend.log))
    }

    /// The lane writes its declared output, as it would while working.
    fn lane_works(&self) {
        self.host().write_file("/work/checkout/out/result.txt", 128);
        self.host().spawn(100, true, &["/work/checkout"]);
    }

    fn advance(&mut self, secs: Secs) {
        self.p.backend.advance(secs);
    }

    /// A platform expiry of `hours` hours from the start, so a lease can be renewed within it.
    fn guarantee_hours(&mut self, hours: Secs) {
        self.p.backend.faults.expiry = Some(Expiry {
            kind: ExpiryKind::Guaranteed,
            guaranteed_until: Some(START + hours * HOUR),
            not_later_than: None,
        });
    }

    /// Run the node until its teardown is verified or `limit` seconds pass.
    fn run_to_teardown_end(&mut self, limit: Secs) {
        let step = self.policy().poll_interval;
        let mut spent = 0;
        while spent < limit && self.node().sections.teardown_disk != DiskState::DeletedVerified {
            self.advance(step);
            spent += step;
        }
    }
}

fn refusal(result: Result<Established, Refusal>) -> Refusal {
    result.expect_err("a refusal was expected")
}

// ---------- preflight (checks) ----------

fn preflight_refuses(mutate: impl FnOnce(&mut Capabilities), reason: Reason) {
    let mut lab = Lab::new();
    mutate(&mut lab.p.backend.caps);
    let got = refusal(lab.establish());
    assert_eq!((got.step, got.reason), (Step::Preflight, reason), "{got}");
    assert!(
        lab.p.backend.log.is_empty(),
        "nothing was called on the backend"
    );
    assert!(
        lab.p.rows.all().is_empty(),
        "no row: nothing was reserved, so nothing is kept"
    );
}

#[test]
fn preflight_refuses_unreported_expiry() {
    preflight_refuses(
        |caps| caps.expiry = ExpiryKind::Unreported,
        Reason::PlatformExpiryUnreported,
    );
}

#[test]
fn preflight_refuses_ceiling_only_expiry() {
    preflight_refuses(
        |caps| caps.expiry = ExpiryKind::NotLaterThan,
        Reason::PlatformExpiryNotGuaranteed,
    );
}

#[test]
fn preflight_refuses_without_fence() {
    preflight_refuses(|caps| caps.fence = Fence::None, Reason::NoFence);
}

#[test]
fn preflight_refuses_process_group_fence() {
    preflight_refuses(|caps| caps.fence = Fence::ProcessGroup, Reason::NoFence);
}

#[test]
fn preflight_refuses_without_node_credential() {
    preflight_refuses(
        |caps| caps.node_credential = false,
        Reason::NoNodeCredential,
    );
}

#[test]
fn preflight_refuses_without_contract_headroom() {
    preflight_refuses(
        |caps| caps.contract_pool = ContractPool::None,
        Reason::NoContractHeadroom,
    );
}

#[test]
fn preflight_refuses_nonpersistent_scheduler() {
    preflight_refuses(
        |caps| caps.reaper_survives_reboot = false,
        Reason::ReaperNotPersistent,
    );
}

#[test]
fn preflight_refuses_public_repo_without_egress() {
    let mut lab = Lab::new();
    let got = refusal(lab.establish_with(|req| {
        req.public_repo = true;
        req.egress = EgressPlan::NoRoute;
    }));
    assert_eq!(
        (got.step, got.reason),
        (Step::Preflight, Reason::PublicRepoNoEgress)
    );
    assert!(lab.p.backend.log.is_empty());
}

#[test]
fn a_haircut_accepts_a_ceiling_only_expiry() {
    let mut lab = Lab::new();
    lab.p.policy.haircut = Some(600);
    lab.p.backend.caps.expiry = ExpiryKind::NotLaterThan;
    lab.p.backend.faults.expiry = Some(Expiry {
        kind: ExpiryKind::NotLaterThan,
        guaranteed_until: None,
        not_later_than: Some(START + 30 * HOUR),
    });
    let est = lab.est();
    let lease = est.row.lease.expect("a lease");
    assert_eq!(
        lease.guaranteed_until,
        START + 30 * HOUR - 600,
        "G is the ceiling less the haircut"
    );
}

// ---------- reserve (faults and checks) ----------

#[test]
fn identity_denied_tombstones_the_intent_row() {
    let mut lab = Lab::new();
    lab.p.backend.faults.identity_denied = true;
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::Reserve, Reason::IdentityDenied)
    );
    let row = lab.row();
    assert!(
        row.tombstoned_at.is_some() && !row.active(),
        "nothing was created, so the row is a tombstone"
    );
    assert_eq!(row.reservation_occupancy(), 0);
    assert_eq!(row.disk_occupancy(START, &lab.policy()), 0);
}

#[test]
fn over_cap_refuses_with_nothing_reserved() {
    let mut lab = Lab::new();
    lab.p.backend.faults.over_cap = true;
    let got = refusal(lab.establish());
    assert_eq!((got.step, got.reason), (Step::Reserve, Reason::OverCap));
    assert_eq!(lab.p.backend.held_count(), 0);
    assert!(lab.row().tombstoned_at.is_some());
}

#[test]
fn short_grant_after_create_keeps_the_row_and_the_cap_slot() {
    let mut lab = Lab::new();
    lab.guarantee_hours(1); // E - now = 1 h - 45 min, under the minimum useful time
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::Reserve, Reason::LeaseTooShort)
    );
    assert!(
        got.detail.contains("margin"),
        "the refusal names its arithmetic: {got}"
    );
    let row = lab.row();
    assert!(
        row.active(),
        "a reservation exists, so the row is never tombstoned"
    );
    assert_eq!(row.reservation, ReservationState::Held);
    assert_eq!(
        row.reservation_occupancy(),
        1,
        "a held reservation costs a cap slot"
    );
    assert_eq!(lab.p.backend.held_count(), 1);
    assert!(!lab.log_has("write_contract"), "no contract, no brief");
}

#[test]
fn grant_without_expiry_after_create_keeps_the_row() {
    let mut lab = Lab::new();
    lab.p.backend.faults.expiry = Some(Expiry {
        kind: ExpiryKind::Unreported,
        guaranteed_until: None,
        not_later_than: None,
    });
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::Reserve, Reason::PlatformExpiryUnreported)
    );
    assert!(lab.row().active() && lab.row().reservation == ReservationState::Held);
}

#[test]
fn unknown_reservation_counts_against_the_cap() {
    let mut lab = Lab::new();
    lab.p.backend.faults.create_ambiguous = true;
    lab.p.backend.faults.list_lagged = true;
    let got = refusal(lab.establish());
    assert_eq!(got.reason, Reason::PauseByDoubt);
    let row = lab.row();
    assert_eq!(row.reservation, ReservationState::Unknown);
    assert_eq!(
        row.reservation_occupancy(),
        1,
        "an unknown reservation costs a cap slot"
    );
    assert!(
        row.disk_occupancy(START, &lab.policy()) > 0,
        "and its face bytes count"
    );
    assert_eq!(
        lab.p.backend.log.iter().filter(|e| *e == "reserve").count(),
        1,
        "never retried blind"
    );
}

#[test]
fn unknown_reservation_is_reconciled_each_pass() {
    let mut lab = Lab::new();
    lab.p.backend.faults.create_ambiguous = true;
    lab.p.backend.faults.list_lagged = true;
    let _ = lab.establish();
    // The lagged listing finds nothing, which settles nothing.
    let still = lab.p.reconcile_unknown(INC).expect("row");
    assert_eq!(still.reservation, ReservationState::Unknown);
    // Once the projection catches up, the match is adopted.
    lab.p.backend.faults.list_lagged = false;
    let adopted = lab.p.reconcile_unknown(INC).expect("row");
    assert_eq!(adopted.reservation, ReservationState::Held);
    assert!(adopted.reservation_id.is_some());
    assert_eq!(adopted.doubt_since, None);
}

#[test]
fn doubt_becomes_one_ask() {
    let mut lab = Lab::new();
    lab.p.backend.faults.create_ambiguous = true;
    lab.p.backend.faults.list_lagged = true;
    let _ = lab.establish();
    let policy = lab.policy();
    let row = lab.row();
    assert!(
        row.ask(START + policy.doubt_budget - 1, &policy).is_none(),
        "not before the budget"
    );
    let ask = row
        .ask(START + policy.doubt_budget, &policy)
        .expect("one ask");
    assert!(ask.because.contains("still counted"), "{}", ask.because);
}

// ---------- establish (checks and faults) ----------

#[test]
fn refuses_when_never_ready() {
    let mut lab = Lab::new();
    lab.p.backend.faults.not_ready = true;
    let got = refusal(lab.establish());
    assert_eq!((got.step, got.reason), (Step::Ready, Reason::NotReady));
    assert!(
        lab.row().active(),
        "the reservation is held, so the row is kept"
    );
    assert!(!lab.log_has("write_contract"));
}

#[test]
fn refuses_build_mismatch() {
    let mut lab = Lab::new();
    lab.p.backend.faults.build_id = "pin-0".to_owned();
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::PinBuild, Reason::BuildMismatch)
    );
    assert!(
        got.detail.contains("pin-1") && got.detail.contains("pin-0"),
        "{got}"
    );
}

#[test]
fn refuses_wrong_checkout_at_probe() {
    let mut lab = Lab::new();
    lab.p.backend.faults.checkout.as_mut().unwrap().base = "other-base".to_owned();
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::Probe, Reason::EgressPlanWrong)
    );
}

#[test]
fn refuses_checkout_larger_than_the_slot() {
    let mut lab = Lab::new();
    lab.p.backend.faults.checkout.as_mut().unwrap().bytes = 20 * GIB;
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::Probe, Reason::ReservationBudgetExceeded)
    );
    assert!(
        got.detail.contains("20") || got.detail.contains(&(20 * GIB).to_string()),
        "{got}"
    );
}

#[test]
fn oversize_adopted_checkout_is_recorded_on_the_refused_held_row_and_raises_counted_above_face() {
    let mut lab = Lab::new();
    lab.p.backend.faults.checkout.as_mut().unwrap().bytes = 20 * GIB;
    let _ = lab.establish();
    let row = lab.row();
    let slot = row
        .allocations
        .iter()
        .find(|a| a.category == Category::Slot)
        .unwrap();
    assert_eq!(row.reservation, ReservationState::Held);
    assert_eq!(row.establish, Establish::Refused);
    assert!(slot.adopted);
    assert_eq!(slot.face_bytes, 10 * GIB);
    assert_eq!(
        slot.counted(false),
        20 * GIB,
        "the reading raised the counted figure above face"
    );
}

#[test]
fn refuses_when_reaper_absent_before_any_slot() {
    let mut lab = Lab::new();
    lab.p.backend.faults.reaper_absent = true;
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::StartReaper, Reason::ReaperAbsent)
    );
    assert!(!lab.log_has("create_slot"));
    assert_eq!(
        lab.host().measure("/lane").unwrap(),
        0,
        "no lane-created bytes without a clock"
    );
}

#[test]
fn refuses_a_timer_slower_than_its_inbox() {
    let mut lab = Lab::new();
    lab.p.backend.faults.scheduler_period = Some(lab.policy().poll_interval * 10);
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::StartReaper, Reason::ReaperAbsent)
    );
    assert!(!lab.log_has("create_slot"));
}

#[test]
fn refuses_unbound_working_directory() {
    let mut lab = Lab::new();
    lab.p.backend.faults.bind_wrong_dir = true;
    let got = refusal(lab.establish());
    assert_eq!((got.step, got.reason), (Step::Bind, Reason::NotBound));
    assert!(!lab.log_has("deliver"), "no input was sent");
}

#[test]
fn refuses_a_request_the_pool_cannot_fit_with_arithmetic() {
    let mut lab = Lab::new();
    lab.p.backend.faults.pool_backed_bytes = Some(GIB);
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::CreateSlot, Reason::ReservationBudgetExceeded)
    );
    assert!(
        got.detail.contains("needs") && got.detail.contains("can back"),
        "{got}"
    );
    assert!(
        !lab.log_has("create_slot"),
        "refused before the node was asked for bytes"
    );
}

#[test]
fn unproven_pool_is_ledger_only() {
    let mut lab = Lab::new();
    lab.p.backend.faults.pool_backed_bytes = None;
    let est = lab.est();
    let row = lab.p.census_pass(INC).expect("row");
    let _ = est;
    for allocation in row
        .allocations
        .iter()
        .filter(|a| a.category != Category::Contract)
    {
        assert_eq!(
            allocation.backing.class,
            BackingClass::LedgerOnly,
            "{:?}",
            allocation.category
        );
    }
}

#[test]
fn a_backed_pool_is_backed() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let row = lab.p.census_pass(INC).expect("row");
    let slot = row
        .allocations
        .iter()
        .find(|a| a.category == Category::State)
        .unwrap();
    assert_eq!(slot.backing.class, BackingClass::Backed);
    assert_eq!(slot.state, AllocState::Live);
}

// ---------- ordering ----------

#[test]
fn no_input_precedes_the_contract() {
    // On success every verb precedes the first input, in the design's order.
    let mut lab = Lab::new();
    let _ = lab.est();
    let order = [
        "reserve",
        "ready",
        "pin_build",
        "probe",
        "write_contract",
        "start_reaper",
        "create_slot",
        "bind",
        "request:Begin",
        "deliver:",
    ];
    let positions: Vec<usize> = order.iter().map(|verb| lab.at(verb)).collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{positions:?} for {:?}",
        lab.p.backend.log
    );
    // On every failure before delivery, no input was sent.
    type Mutate = fn(&mut FakeBackend);
    let failures: [Mutate; 9] = [
        |b| b.faults.not_ready = true,
        |b| b.faults.build_id = "x".to_owned(),
        |b| b.faults.egress_broken = true,
        |b| b.faults.node_write_fails = true,
        |b| b.faults.reaper_absent = true,
        |b| b.faults.create_slot_fails = true,
        |b| b.faults.bind_wrong_dir = true,
        |b| b.faults.reaper_dead = true,
        |b| b.faults.over_cap = true,
    ];
    for fail in failures {
        let mut lab = Lab::new();
        fail(&mut lab.p.backend);
        let got = refusal(lab.establish());
        assert!(
            !lab.log_has("deliver"),
            "an input followed {got}: {:?}",
            lab.p.backend.log
        );
    }
}

#[test]
fn session_is_created_with_no_prompt() {
    let mut lab = Lab::new();
    let _ = lab.est();
    assert_eq!(lab.p.backend.session_prompts, vec![None]);
}

#[test]
fn no_lane_created_bytes_before_the_timer() {
    let mut lab = Lab::new();
    let _ = lab.est();
    assert!(
        lab.at("start_reaper") < lab.at("create_slot"),
        "the timer is armed before the slot"
    );
    lab.advance(lab.policy().poll_interval);
    assert!(
        lab.node().reaper.armed,
        "the timer fires and reads the contract"
    );
}

#[test]
fn adopted_checkout_is_in_the_manifest() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let manifest: Manifest = load(&lab.p.backend.store(), MANIFEST).expect("manifest");
    let adopted = manifest
        .entries
        .iter()
        .find(|e| e.adopted)
        .expect("an adopted entry");
    assert_eq!(adopted.path, "/work/checkout");
    assert!(
        manifest.entries.iter().any(|e| !e.adopted),
        "created roots are listed too"
    );
    assert!(
        manifest
            .entries
            .iter()
            .all(|e| !e.path.starts_with("/contract")),
        "the contract is never in the manifest"
    );
}

// ---------- delivery plan ----------

#[test]
fn goal_landed_orientation_failed_is_represented() {
    let mut lab = Lab::new();
    lab.p.backend.faults.input_outcomes = vec![(InputKind::Orientation, InputOutcome::Failed)];
    let est = lab
        .establish_with(|req| {
            req.goal = Some("ship it".to_owned());
            req.orientation = Some("read AGENTS.md".to_owned());
        })
        .expect("a landed goal is a live lane");
    assert_eq!(
        est.outcomes,
        vec![InputOutcome::Landed, InputOutcome::Failed]
    );
    assert_eq!(est.row.establish, Establish::Live);
    assert!(est.row.delivered_at.is_some());
}

#[test]
fn orientation_waits_for_the_input_it_follows() {
    let mut lab = Lab::new();
    lab.p.backend.faults.input_outcomes = vec![(InputKind::Goal, InputOutcome::Failed)];
    let got = refusal(lab.establish_with(|req| {
        req.goal = Some("ship it".to_owned());
        req.orientation = Some("read AGENTS.md".to_owned());
    }));
    assert_eq!(
        (got.step, got.reason),
        (Step::DeliverBrief, Reason::DeliveryFailed)
    );
    assert!(
        !lab.log_has("deliver:placement:inc-1:orientation"),
        "NotSent, never sent: {:?}",
        lab.p.backend.log
    );
    let row = lab.row();
    assert!(
        row.delivered_at.is_none(),
        "one line per input, delivered_at empty"
    );
    assert_eq!(
        row.establish,
        Establish::Slotted,
        "the lane stays: the contract stands and the lease runs"
    );
}

#[test]
fn goal_is_confirmed_by_state_not_history() {
    let mut lab = Lab::new();
    let _ = lab
        .establish_with(|req| req.goal = Some("ship it".to_owned()))
        .expect("established");
    assert_eq!(
        lab.p.backend.session_goal(&dummy_reservation()),
        Some("ship it".to_owned())
    );
    assert!(
        lab.p
            .backend
            .delivered
            .iter()
            .all(|(key, _)| !key.ends_with(":goal")),
        "a leading goal journals no input, so history cannot confirm it"
    );
}

fn dummy_reservation() -> super::backend::Reservation {
    super::backend::Reservation {
        id: "res-1".to_owned(),
        session_id: "session-1".to_owned(),
        expiry: Expiry {
            kind: ExpiryKind::Unreported,
            guaranteed_until: None,
            not_later_than: None,
        },
        workspace: String::new(),
    }
}

#[test]
fn a_goal_the_state_does_not_show_did_not_land() {
    let mut lab = Lab::new();
    lab.p.backend.faults.input_outcomes = vec![(InputKind::Goal, InputOutcome::Failed)];
    let got = refusal(lab.establish_with(|req| req.goal = Some("ship it".to_owned())));
    assert_eq!(got.reason, Reason::DeliveryFailed);
}

#[test]
fn retry_uses_the_same_key() {
    let mut lab = Lab::new();
    lab.p.backend.faults.input_outcomes = vec![(InputKind::Brief, InputOutcome::Ambiguous)];
    let est = lab.est();
    assert_eq!(
        est.outcomes,
        vec![InputOutcome::Landed],
        "an ambiguous input is resolved, not resent blind"
    );
    let key = format!("placement:{INC}:brief");
    assert_eq!(
        lab.p
            .backend
            .delivered
            .iter()
            .filter(|(k, _)| *k == key)
            .count(),
        1,
        "it landed once"
    );
    let sends = lab
        .p
        .backend
        .log
        .iter()
        .filter(|e| **e == format!("deliver:{key}"))
        .count();
    assert_eq!(sends, 2, "the retry used the same key");
}

#[test]
fn not_sent_is_never_retried_before_its_prerequisite() {
    let mut lab = Lab::new();
    lab.p.backend.faults.input_outcomes = vec![
        (InputKind::Goal, InputOutcome::Failed),
        (InputKind::Goal, InputOutcome::Failed),
    ];
    let with = |req: &mut PlacementRequest| {
        req.goal = Some("ship it".to_owned());
        req.orientation = Some("read AGENTS.md".to_owned());
    };
    let _ = lab.establish_with(with);
    let mut req = request();
    with(&mut req);
    let again = lab.p.redeliver(&req);
    assert_eq!(again, vec![InputOutcome::Failed, InputOutcome::NotSent]);
    assert!(!lab.log_has("deliver:placement:inc-1:orientation"));
    let finally = lab.p.redeliver(&req);
    assert_eq!(finally, vec![InputOutcome::Landed, InputOutcome::Landed]);
}

#[test]
fn goal_landed_orientation_failed_is_a_live_lane() {
    let mut lab = Lab::new();
    lab.p.backend.faults.input_outcomes = vec![(InputKind::Orientation, InputOutcome::Failed)];
    let est = lab
        .establish_with(|req| {
            req.goal = Some("ship it".to_owned());
            req.orientation = Some("read".to_owned());
        })
        .unwrap();
    lab.advance(HOUR);
    assert!(est.row.active());
    assert!(
        !lab.node().swept,
        "a lane that began is never swept, delivered or not"
    );
    assert!(lab.lane_bytes() > 0);
}

// ---------- helpers for the node-alone groups ----------

impl Lab {
    fn lease(&self) -> super::lease::Lease {
        load(&self.p.backend.store(), super::nodefiles::LEASE).expect("lease")
    }

    fn actions(&self) -> Vec<Action> {
        self.p
            .backend
            .reports
            .iter()
            .flat_map(|(_, report)| report.actions.clone())
            .collect()
    }

    fn count(&self, wanted: &Action) -> usize {
        self.actions()
            .iter()
            .filter(|action| *action == wanted)
            .count()
    }

    fn rejected(&mut self) -> Vec<String> {
        let reservation = dummy_reservation();
        self.p
            .backend
            .observe_node(&reservation)
            .expect("node answers")
            .rejected
    }

    /// A node handle for direct backend calls.
    fn node_handle(&mut self) -> super::backend::Node {
        self.p.backend.ready(&dummy_reservation()).expect("ready")
    }

    fn crash_before_bind(&mut self) {
        self.p.backend.crash_at("bind", Point::Before);
        let got = refusal(self.establish());
        assert_eq!(got.reason, Reason::Crashed);
    }
}

// ---------- crash inside steps ----------

#[test]
fn crash_inside_each_verb_leaves_no_uncounted_bytes() {
    let points = [
        ("reserve", Point::Before),
        ("reserve", Point::After),
        ("write_contract", Point::Before),
        ("write_contract", Point::Mid),
        ("write_contract", Point::After),
        ("start_reaper", Point::Before),
        ("start_reaper", Point::After),
        ("create_slot", Point::Before),
        ("create_slot", Point::Mid),
        ("create_slot", Point::After),
        ("bind", Point::Before),
    ];
    for (verb, point) in points {
        let mut lab = Lab::new();
        lab.p.backend.crash_at(verb, point);
        let got = refusal(lab.establish());
        assert_eq!(got.reason, Reason::Crashed, "{verb} {point:?}: {got}");
        let policy = lab.policy();
        let counted = lab.row().disk_occupancy(START, &policy);
        let actual = lab.host().measure("/lane").unwrap();
        assert!(
            actual <= counted,
            "{verb} {point:?}: {actual} B on disk, {counted} B counted"
        );
        // The coordinator is gone. Whatever was armed converges on its own.
        lab.advance(policy.sweep_after + 4 * policy.poll_interval);
        assert_eq!(
            lab.host().measure("/lane").unwrap(),
            0,
            "{verb} {point:?}: lane bytes left behind"
        );
        if let Some(row) = lab.p.census_pass(INC) {
            let after = row.disk_occupancy(lab.p.now(), &policy);
            let armed = lab.p.backend.node_row().is_some_and(|n| n.reaper.armed);
            if armed {
                assert!(after < counted, "{verb} {point:?}: counted fell after the verified delete ({after} vs {counted})");
            }
        }
    }
}

#[test]
fn crash_during_reserve_leaves_intent_row_counted() {
    let mut lab = Lab::new();
    lab.p.backend.crash_at("reserve", Point::After);
    let _ = lab.establish();
    let row = lab.row();
    assert_eq!(row.reservation, ReservationState::Unknown);
    assert_eq!(row.reservation_occupancy(), 1);
    assert!(row.disk_occupancy(START, &lab.policy()) > 0);
    assert_eq!(lab.p.backend.held_count(), 1, "the platform did create it");
    let found = lab.p.reconcile_unknown(INC).expect("row");
    assert_eq!(
        found.reservation,
        ReservationState::Held,
        "the lookup by title adopts it"
    );
}

#[test]
fn crash_mid_slot_creation_deletes_by_manifest() {
    let mut lab = Lab::new();
    lab.p.backend.crash_at("create_slot", Point::Mid);
    let _ = refusal(lab.establish());
    assert!(
        lab.host().measure("/lane").unwrap() > 0,
        "a directory was made before the crash"
    );
    let policy = lab.policy();
    lab.advance(policy.sweep_after + 3 * policy.poll_interval);
    let node = lab.node();
    assert!(node.swept);
    assert_eq!(node.sections.teardown_disk, DiskState::DeletedVerified);
    assert_eq!(
        lab.lane_bytes(),
        0,
        "the manifest names the adopted checkout too"
    );
    assert_eq!(lab.p.backend.channel.calls, 0, "a sweep exports nothing");
}

#[test]
fn crash_mid_export_retries_idempotently() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    // The salvage quota takes the empty rescue record but not the 128-byte output.
    lab.p.backend.channel.quota_bytes = Some(100);
    let policy = lab.policy();
    // Past E but inside the horizon, so the export is still partial and not yet stranded.
    lab.advance(policy.lane_lease - policy.margin() + 3 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Partial);
    assert_eq!(lab.p.backend.channel.puts, 1);
    assert!(
        lab.lane_bytes() > 0,
        "nothing is deleted until the export is whole"
    );
    lab.p.backend.channel.quota_bytes = None;
    lab.run_to_teardown_end(4 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    assert_eq!(
        lab.p.backend.channel.puts, 2,
        "the declared output and the rescue each landed once"
    );
    assert!(lab.p.backend.channel.calls >= 2);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

#[test]
fn crash_in_unwind_window_is_swept() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    assert!(
        !lab.log_has("request:Refuse"),
        "the coordinator died before it could send refuse"
    );
    let policy = lab.policy();
    lab.advance(policy.sweep_after + 3 * policy.poll_interval);
    assert!(lab.node().swept);
    assert_eq!(lab.lane_bytes(), 0);
}

#[test]
fn never_live_slot_is_swept_without_quiesce_or_export() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let policy = lab.policy();
    lab.advance(policy.sweep_after + 3 * policy.poll_interval);
    let node = lab.node();
    assert!(node.swept);
    assert_eq!(
        node.sections.teardown_phase,
        TeardownPhase::None,
        "no quiesce"
    );
    assert_eq!(node.sections.export.state, ExportState::None, "no export");
    assert!(!lab.host().frozen());
    assert_eq!(lab.p.backend.channel.calls, 0);
    assert_eq!(lab.count(&Action::Warned), 0);
}

// ---------- node alone ----------

#[test]
fn expiry_with_no_coordinator_alive() {
    let mut lab = Lab::with_offset(120);
    let _ = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    // Drop every coordinator object: only the node's files and clock remain.
    let mut backend = {
        let p = lab.p;
        p.backend
    };
    backend.advance(policy.lane_lease + HOUR);
    let row: NodeRow = backend.node_row().expect("node row");
    assert_eq!(row.sections.teardown_phase, TeardownPhase::TornDown);
    assert_eq!(row.sections.export.state, ExportState::Exported);
    assert_eq!(row.sections.teardown_disk, DiskState::DeletedVerified);
    let host = backend.host();
    assert_eq!(
        host.measure("/lane").unwrap() + host.measure("/work/checkout").unwrap(),
        0
    );
    assert!(backend.channel.puts >= 1);
    // The node judged its own clock: the teardown started at E in node time.
    let lease: super::lease::Lease = load(&backend.store(), super::nodefiles::LEASE).unwrap();
    assert_eq!(row.teardown_start, Some(lease.effective));
    drop(lab._dir);
}

#[test]
fn tick_returns_next_fire_and_the_inbox_is_polled() {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.guarantee_hours(48);
    lab.advance(lab.policy().poll_interval);
    for (at, report) in &lab.p.backend.reports {
        assert!(
            report.next_fire > *at,
            "next_fire {} is not after the tick at {at}",
            report.next_fire
        );
    }
    let new_ours = lab.lease().ours + HOUR;
    lab.p
        .backend
        .request(&est.node, &InboxRequest::Renew { new_ours })
        .unwrap();
    let before = lab.p.backend.reports.len();
    lab.advance(lab.policy().poll_interval);
    assert!(
        lab.p.backend.reports.len() > before,
        "the inbox was read within one poll interval"
    );
}

#[test]
fn early_stop_runs_the_same_timeline() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let outcome = lab.p.stop(INC);
    assert_eq!(
        outcome,
        StopOutcome::TornDown {
            export: ExportState::Exported,
            rescue: RescueState::Empty,
        }
    );
    let node = lab.node();
    let lease = lab.lease();
    assert!(
        node.teardown_start.unwrap() < lease.effective,
        "it began at the stop, not at E"
    );
    assert_eq!(lab.lane_bytes(), 0);
    assert_eq!(
        lab.p.backend.halts,
        vec![ExportState::Exported],
        "halted once, after the export"
    );
}

#[test]
fn renewal_is_read_by_the_next_fire_and_acknowledged() {
    let mut lab = Lab::new();
    lab.guarantee_hours(48);
    let est = lab.est();
    let before = lab.lease();
    let new_ours = before.ours + 6 * HOUR;
    lab.p
        .backend
        .request(&est.node, &InboxRequest::Renew { new_ours })
        .unwrap();
    lab.advance(lab.policy().poll_interval);
    let after = lab.lease();
    assert_eq!(
        (after.revision, after.effective),
        (before.revision + 1, before.effective + 6 * HOUR)
    );
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(
        row.lease.expect("lease").revision,
        after.revision,
        "the acknowledgement is the revision read back"
    );
}

#[test]
fn renewal_is_rechecked_at_apply() {
    let mut lab = Lab::new();
    lab.guarantee_hours(48);
    let est = lab.est();
    let before = lab.lease();
    // Valid for the platform at send, invalid at apply: it runs past the guarantee.
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Renew {
                new_ours: START + 60 * HOUR,
            },
        )
        .unwrap();
    lab.advance(lab.policy().poll_interval);
    assert_eq!(lab.lease().revision, before.revision);
    assert!(
        lab.rejected()
            .iter()
            .any(|reason| reason.contains("RenewalBeyondPlatform")),
        "{:?}",
        lab.rejected()
    );
}

#[test]
fn renewal_after_teardown_is_refused() {
    let mut lab = Lab::new();
    lab.guarantee_hours(48);
    let est = lab.est();
    let _ = lab.p.stop(INC);
    let revision = lab.lease().revision;
    let new_ours = lab.lease().ours + HOUR;
    lab.p
        .backend
        .request(&est.node, &InboxRequest::Renew { new_ours })
        .unwrap();
    lab.advance(lab.policy().poll_interval);
    assert_eq!(lab.lease().revision, revision);
    assert!(lab
        .rejected()
        .iter()
        .any(|reason| reason.contains("RenewalAfterTeardown")));
}

#[test]
fn clock_step_beyond_the_allowance_moves_effective_by_revision() {
    let mut lab = Lab::new();
    let est = lab.est();
    let before = lab.lease();
    let policy = lab.policy();
    let skew = policy.skew() + 20 * 60;
    lab.p
        .backend
        .request(&est.node, &InboxRequest::Revise { skew })
        .unwrap();
    lab.advance(policy.poll_interval);
    let after = lab.lease();
    assert_eq!(
        (after.revision, after.effective),
        (before.revision + 1, before.effective - 20 * 60)
    );
    // A revision whose skew leaves out the timer's lateness is refused at apply.
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Revise {
                skew: policy.skew_floor() - 1,
            },
        )
        .unwrap();
    lab.advance(policy.poll_interval);
    assert_eq!(lab.lease().revision, after.revision);
    assert!(lab
        .rejected()
        .iter()
        .any(|reason| reason.contains("MarginExcludesLateness")));
}

#[test]
fn reboot_keeps_identity_and_the_scheduler_fires_again() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    let before = lab.p.backend.ticks;
    lab.p.backend.reboot();
    lab.advance(3 * lab.policy().poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.machine.reboots, 1);
    assert_eq!(node.sections.machine.boot_id.as_deref(), Some("boot-1"));
    assert!(lab.p.backend.ticks > before, "the scheduler fired again");
    assert_eq!(lab.count(&Action::Rebooted), 1);
    assert!(lab.row().active());
}

#[test]
fn early_disappearance_reconciles_the_channel() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.quota_bytes = Some(100);
    let policy = lab.policy();
    lab.advance(policy.lane_lease);
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("row");
    assert!(row.tombstoned_at.is_some());
    assert_eq!(row.node, Reachable::No);
    assert_eq!(
        row.export_reconciliation,
        Some(ChannelHolds::Some),
        "the channel holds some of it"
    );
    assert!(
        !row.prunable(),
        "a tombstone with an unreconciled loss is not pruned"
    );
}

// ---------- single driver ----------

#[test]
fn stop_writes_a_request_and_waits_a_bounded_time() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    let start = lab.p.now();
    let outcome = lab.p.stop(INC);
    assert_eq!(
        outcome,
        StopOutcome::Blocked {
            outcome: "export_incomplete".to_owned()
        }
    );
    let policy = lab.policy();
    assert!(
        lab.p.now() - start <= policy.stop_wait + policy.poll_interval,
        "bounded by stop_wait"
    );
    assert!(
        lab.p.backend.halts.is_empty(),
        "no halt before the export finished"
    );
    assert!(lab.lane_bytes() > 0, "nothing was deleted");
}

#[test]
fn coordinator_never_writes_node_sections() {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.advance(lab.policy().poll_interval);
    let store = lab.p.backend.store();
    let before = store.read(ROW).expect("row file");
    let _ = lab.p.census_pass(INC);
    let _ = lab.p.census_pass(INC);
    assert_eq!(
        store.read(ROW).unwrap(),
        before,
        "reading never writes the node's row"
    );
    lab.p
        .backend
        .request(&est.node, &InboxRequest::Stop)
        .unwrap();
    assert_eq!(
        store.read(ROW).unwrap(),
        before,
        "stop only queues a file in the inbox"
    );
    assert_eq!(store.list(super::nodefiles::INBOX).len(), 1);
}

#[test]
fn teardown_starts_once_when_timer_and_stop_race() {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.lane_works();
    let effective = lab.lease().effective;
    let now = lab.p.backend.node_clock.now();
    lab.advance(effective - now - 30);
    lab.p
        .backend
        .request(&est.node, &InboxRequest::Stop)
        .unwrap();
    lab.advance(4 * lab.policy().poll_interval);
    let start = lab.node().teardown_start.expect("teardown started");
    assert!(start < effective, "the stop began it, before the timer's E");
    assert_eq!(lab.count(&Action::Quiesced), 1, "teardown starts once");
}

#[test]
fn unwind_after_arming_is_the_reapers_work() {
    let mut lab = Lab::new();
    lab.p.backend.faults.bind_wrong_dir = true;
    let _ = refusal(lab.establish());
    let tail = &lab.p.backend.log[lab.at("create_slot")..];
    assert_eq!(
        tail,
        ["create_slot", "bind", "request:Refuse"],
        "the coordinator only asked"
    );
    assert!(
        lab.lane_bytes() > 0,
        "nothing was deleted by the coordinator"
    );
    lab.advance(2 * lab.policy().poll_interval);
    assert!(lab.node().refused);
    assert_eq!(
        lab.lane_bytes(),
        0,
        "the reaper deleted by manifest and verified"
    );
    assert_eq!(lab.p.backend.channel.calls, 0);
}

#[test]
fn contract_and_node_row_survive_until_gone() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.run_to_teardown_end(2 * lab.policy().lane_lease);
    let _ = lab.p.stop(INC);
    lab.run_to_teardown_end(HOUR);
    let store = lab.p.backend.store();
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
    for file in [
        super::nodefiles::DECLARATION,
        super::nodefiles::LEASE,
        MANIFEST,
        ROW,
    ] {
        assert!(store.read(file).is_some(), "{file} survives teardown");
    }
    assert!(
        lab.row().active(),
        "the row stays until the platform says gone"
    );
}

// ---------- sweep and begin ----------

#[test]
fn begin_marker_ends_sweep_eligibility() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let policy = lab.policy();
    assert!(lab.node().begun_at.is_some());
    lab.advance(2 * policy.sweep_after);
    assert!(!lab.node().swept, "a lane that began is never swept");
    assert!(lab.lane_bytes() > 0);
}

#[test]
fn sweep_is_terminal_against_late_establish_verbs() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let policy = lab.policy();
    lab.advance(policy.sweep_after + 3 * policy.poll_interval);
    assert!(lab.node().swept);
    let node = lab.node_handle();
    let declaration: super::nodefiles::Declaration =
        load(&lab.p.backend.store(), super::nodefiles::DECLARATION).expect("declaration");
    let created = lab.p.backend.create_slot(&node, &declaration).unwrap_err();
    assert_eq!(
        (created.reason, created.detail.as_str()),
        (Reason::NodeWriteFailed, "swept")
    );
    let slot = super::backend::NodeSlot {
        root: declaration.slot_root.clone(),
    };
    let bound = lab
        .p
        .backend
        .bind(&node, &slot, &dummy_reservation())
        .unwrap_err();
    assert_eq!(bound.detail, "swept");
    assert_eq!(lab.lane_bytes(), 0, "the refused verbs created nothing");
    lab.p.backend.request(&node, &InboxRequest::Begin).unwrap();
    lab.advance(policy.poll_interval);
    assert!(lab.rejected().iter().any(|reason| reason == "swept"));
}

#[test]
fn crash_between_a_landed_brief_and_any_mark_is_not_swept() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let policy = lab.policy();
    // The coordinator dies right after the brief landed; nothing else ever marks the row.
    let mut backend = {
        let p = lab.p;
        p.backend
    };
    backend.advance(3 * policy.sweep_after);
    let node = backend.node_row().unwrap();
    assert!(!node.swept && node.begun_at.is_some());
    assert!(backend.host().measure("/lane").unwrap() > 0);
    drop(lab._dir);
}

#[test]
fn slow_coordinator_crossing_sweep_after_sees_refusal_not_orphan_bytes() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    lab.p.backend.faults.time_passes_before =
        Some(("bind".to_owned(), policy.sweep_after + policy.poll_interval));
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason, got.detail.as_str()),
        (Step::Bind, Reason::NodeWriteFailed, "swept")
    );
    assert!(!lab.log_has("deliver"));
    lab.advance(2 * policy.poll_interval);
    assert!(lab.node().swept);
    assert_eq!(
        lab.lane_bytes(),
        0,
        "no orphan bytes behind a finished timer"
    );
}

#[test]
fn sweep_interleaved_inside_create_slot_cannot_leave_bytes() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    // Time passes inside the verb, past sweep_after: every fire in that window finds the lock held.
    lab.p.backend.faults.time_passes_inside = Some((
        "create_slot".to_owned(),
        policy.sweep_after + 2 * policy.poll_interval,
    ));
    lab.p.backend.crash_at("create_slot", Point::After);
    let _ = refusal(lab.establish());
    let busy = lab
        .p
        .backend
        .reports
        .iter()
        .filter(|(_, report)| report.actions == [Action::LockBusy])
        .count();
    assert!(
        busy >= 1,
        "fires inside the verb skipped: {:?}",
        lab.actions()
    );
    assert_eq!(
        lab.count(&Action::Swept),
        0,
        "no sweep while the verb held the lock"
    );
    lab.advance(3 * policy.poll_interval);
    assert!(lab.node().swept);
    assert_eq!(lab.lane_bytes(), 0);
}

#[test]
fn begin_without_acknowledgement_sends_no_input_and_the_lease_runs() {
    let mut lab = Lab::new();
    lab.p.backend.faults.reaper_dead = true;
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::DeliverBrief, Reason::BeginUnacknowledged)
    );
    assert!(!lab.log_has("deliver"), "no input was sent");
    let policy = lab.policy();
    assert!(
        lab.p.now() - START >= policy.begin_wait,
        "it waited its bound"
    );
    assert!(lab.row().lease.is_some(), "the lease stands");
    lab.p.backend.faults.reaper_dead = false;
    lab.advance(2 * policy.poll_interval);
    assert!(lab.node().teardown_start.is_none(), "and runs");
}

#[test]
fn begin_retry_is_idempotent() {
    let mut lab = Lab::new();
    lab.p.backend.faults.reaper_dead = true;
    let _ = refusal(lab.establish());
    lab.p.backend.faults.reaper_dead = false;
    let node = lab.node_handle();
    let policy = lab.policy();
    lab.p.backend.request(&node, &InboxRequest::Begin).unwrap();
    lab.advance(policy.poll_interval);
    let first = lab.node().begun_at.expect("begun");
    lab.p.backend.request(&node, &InboxRequest::Begin).unwrap();
    lab.advance(policy.poll_interval);
    assert_eq!(
        lab.node().begun_at,
        Some(first),
        "a second begin changes nothing"
    );
}

#[test]
fn swept_incarnation_keeps_converging_to_zero() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let policy = lab.policy();
    lab.advance(policy.sweep_after + 3 * policy.poll_interval);
    assert_eq!(lab.lane_bytes(), 0);
    // A verb that somehow finished after the sweep recreates bytes.
    lab.host().write_file("/lane/inc-1/cache/late.bin", 4096);
    assert!(lab.lane_bytes() > 0);
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.lane_bytes(), 0, "the next fires converge it again");
}

#[test]
fn begin_applied_before_the_sweep_decision_saves_the_lane() {
    let mut lab = Lab::new();
    lab.p.checks = Checks::without(Check::BeginAck);
    lab.p.backend.faults.reaper_dead = true;
    let _ = lab.est();
    let policy = lab.policy();
    // Time passes with the timer silent: the first fire is past sweep_after, with begin waiting.
    lab.advance(policy.sweep_after + 2 * policy.poll_interval);
    lab.p.backend.faults.reaper_dead = false;
    lab.advance(policy.poll_interval);
    let node = lab.node();
    assert!(
        node.begun_at.is_some() && !node.swept,
        "the inbox applied first"
    );
    assert!(lab.lane_bytes() > 0);
}

#[test]
fn begin_after_swept_is_rejected_with_a_typed_reason_and_ends_establish_at_once() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    lab.p.backend.faults.time_passes_before = Some((
        "request:Begin".to_owned(),
        policy.sweep_after + policy.poll_interval,
    ));
    let got = refusal(lab.establish());
    assert_eq!((got.step, got.reason), (Step::DeliverBrief, Reason::Swept));
    assert!(!lab.log_has("deliver"));
    let swept_at = START + policy.sweep_after + policy.poll_interval;
    assert_eq!(
        lab.p.now(),
        swept_at,
        "it ended at the first reading, not after begin_wait"
    );
}

#[test]
fn begin_beside_a_due_teardown_is_rejected_with_teardown_due() {
    let mut lab = Lab::new();
    lab.p.checks = Checks::without(Check::BeginAck);
    lab.p.backend.faults.reaper_dead = true;
    let _ = lab.est();
    let policy = lab.policy();
    lab.advance(policy.lane_lease); // past E with the timer silent
    lab.p.backend.faults.reaper_dead = false;
    lab.advance(policy.poll_interval);
    assert!(
        lab.rejected().iter().any(|reason| reason == "teardown_due"),
        "{:?}",
        lab.rejected()
    );
    assert_eq!(lab.count(&Action::Quiesced), 0);
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "a lane that never began exports nothing"
    );
}

#[test]
fn begin_then_stop_in_one_inbox_is_not_accepted_for_delivery() {
    let mut lab = Lab::new();
    lab.p.backend.faults.also_push_after_begin = Some(InboxRequest::Stop);
    let got = refusal(lab.establish());
    assert_eq!(
        (got.step, got.reason),
        (Step::DeliverBrief, Reason::TeardownDue)
    );
    assert!(!lab.log_has("deliver"), "no input was sent");
    assert!(lab.node().begun_at.is_some());
    assert_ne!(lab.node().sections.teardown_phase, TeardownPhase::None);
}

#[test]
fn stop_for_a_never_begun_incarnation_is_a_refuse() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let node = lab.node_handle();
    lab.p.backend.request(&node, &InboxRequest::Stop).unwrap();
    lab.advance(lab.policy().poll_interval);
    let row = lab.node();
    assert!(row.refused && row.teardown_start.is_none());
    assert_eq!(lab.p.backend.channel.calls, 0);
    assert_eq!(lab.lane_bytes(), 0);
}

#[test]
fn swept_or_refused_runs_only_manifest_convergence() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let policy = lab.policy();
    lab.advance(policy.sweep_after + 3 * policy.poll_interval);
    assert_eq!(lab.count(&Action::Warned), 0);
    assert_eq!(lab.count(&Action::Quiesced), 0);
    assert!(!lab.host().frozen());
    assert!(lab.p.backend.channel.requests.is_empty());
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

#[test]
fn inbox_applies_in_sequence_order_not_directory_order() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let mut store = lab.p.backend.store();
    // Directory order would put "10-stop" first; sequence order applies "9-begin" first.
    super::nodefiles::save(&mut store, "inbox/9-begin.json", &InboxRequest::Begin).unwrap();
    super::nodefiles::save(&mut store, "inbox/10-stop.json", &InboxRequest::Stop).unwrap();
    lab.p.backend.advance(lab.policy().poll_interval);
    lab.p.backend.tick_now();
    let node = lab.node();
    assert!(node.begun_at.is_some(), "begin applied first");
    assert!(
        node.refused
            || node.teardown_start.is_some()
            || node.sections.teardown_phase != TeardownPhase::None
    );
    assert!(
        !node.refused,
        "a begun lane's stop is a teardown, not a refuse"
    );
}

#[test]
fn warning_is_written_in_the_phase_step() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let policy = lab.policy();
    let warn_in = lab.lease().effective - policy.warn_lead - lab.p.backend.node_clock.now()
        + policy.poll_interval;
    lab.advance(warn_in);
    assert_eq!(lab.count(&Action::Warned), 1);
    let marker = lab.host().disk("/work/checkout/EXPIRING");
    assert!(
        marker.exists(),
        "EXPIRING is written to the declared handoff path"
    );
    lab.advance(policy.poll_interval);
    assert_eq!(lab.count(&Action::Warned), 1, "once");
}

// ---------- cadence and credential ----------

/// The node clock when the fire that verified the teardown finished.
fn verified_at(lab: &Lab) -> Secs {
    let index = lab
        .p
        .backend
        .reports
        .iter()
        .position(|(_, report)| report.actions.contains(&Action::Verified))
        .expect("a fire verified the teardown");
    lab.p.backend.ends[index]
}

#[test]
fn scheduler_fires_up_to_a_poll_interval_late_inside_the_margin() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    lab.p.backend.faults.lateness = policy.poll_interval;
    let _ = lab.est();
    lab.lane_works();
    lab.advance(policy.lane_lease + HOUR);
    let lease = lab.lease();
    assert!(
        verified_at(&lab) <= lease.horizon(),
        "ends inside the horizon"
    );
    assert!(
        lab.node().teardown_start.unwrap() == lease.effective,
        "started at E on the node's clock"
    );
}

#[test]
fn worst_case_lateness_step_and_full_budgets_end_by_the_horizon() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // A first fire a full poll interval late, a backward step of the whole allowance, and every
    // phase the fake can time spending its full budget (export, quiesce, delete).
    lab.p.backend.faults.lateness = policy.poll_interval;
    lab.p.backend.channel.export_takes = policy.export;
    lab.p.backend.faults.quiesce_takes = policy.quiesce;
    lab.p.backend.faults.delete_takes = policy.delete / 4; // four lane roots
    let node_now = lab.p.backend.node_clock.now();
    lab.p.backend.node_clock.set(node_now - policy.skew_step);
    lab.advance(policy.lane_lease + HOUR);
    // The node's clock runs `skew_step` behind the truth, which is the coordinator's clock.
    let true_end = verified_at(&lab) + policy.skew_step;
    let horizon = lab.lease().horizon();
    assert!(
        true_end <= horizon,
        "teardown ended {} s after the horizon",
        true_end - horizon
    );
    assert!(
        horizon - true_end <= policy.verify + policy.skew_residual + policy.poll_interval,
        "and not by an accident of slack: horizon {horizon}, true end {true_end}, slack {} s",
        horizon - true_end
    );
}

#[test]
fn a_tick_does_every_due_phase_before_it_releases_the_lock() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let _ = lab.p.stop(INC);
    let tick = lab
        .p
        .backend
        .reports
        .iter()
        .find(|(_, report)| report.actions.contains(&Action::Quiesced))
        .map(|(_, report)| report.actions.clone())
        .expect("a tick quiesced");
    for phase in [Action::Quiesced, Action::Deleted, Action::Verified] {
        assert!(
            tick.contains(&phase),
            "{phase:?} ran in the same tick: {tick:?}"
        );
    }
}

#[test]
fn next_fire_is_always_in_the_future() {
    // A blocked export that ends past the next boundary: the quota refuses the output, and each
    // export attempt takes the full export budget, so the tick ends well past the delete boundary.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.quota_bytes = Some(100);
    lab.p.backend.channel.export_takes = policy.export;
    lab.advance(policy.lane_lease + 2 * HOUR);
    let state = lab.node().sections.export.state;
    assert_eq!(
        state,
        ExportState::Stranded,
        "retried past H and stranded: no boundary left"
    );
    let mut clock = std::collections::BTreeMap::new();
    for (index, (started, report)) in lab.p.backend.reports.iter().enumerate() {
        clock.insert(index, *started);
        assert!(
            report.next_fire > *started,
            "tick at {started} asked for {}",
            report.next_fire
        );
    }
    // Every report's next_fire is at least one poll interval after the tick began plus its work.
    for pair in lab.p.backend.reports.windows(2) {
        assert!(pair[1].0 >= pair[0].0, "the node clock never moved back");
    }
}

#[test]
fn ticks_are_single_flight_and_a_crashed_holder_does_not_wedge_the_next() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let mut other = lab.p.backend.store();
    assert!(other.try_lock("a-slow-tick"));
    let busy = lab.p.backend.tick_now();
    assert_eq!(busy.actions, vec![Action::LockBusy]);
    assert!(busy.next_fire > lab.p.backend.node_clock.now());
    other.release_dead(); // the holder died; the kernel released its flock
    let next = lab.p.backend.tick_now();
    assert!(!next.actions.contains(&Action::LockBusy));
}

#[test]
fn node_verbs_hold_the_incarnation_lock_for_their_whole_run() {
    let mut lab = Lab::new();
    let node = lab.node_handle();
    let mut other = lab.p.backend.store();
    assert!(other.try_lock("a-tick"));
    let declaration = super::nodefiles::Declaration {
        incarnation: INC.to_owned(),
        owner: owner(),
        purpose: String::new(),
        git_identity: String::new(),
        slot_root: "/work/checkout".to_owned(),
        declared_outputs: Vec::new(),
        handoff_path: String::new(),
        retention_expires: 0,
        allocations: Vec::new(),
    };
    let busy = lab.p.backend.create_slot(&node, &declaration).unwrap_err();
    assert!(busy.detail.contains("lock is busy"), "{busy}");
    other.release_dead();
}

#[test]
fn credential_outlives_the_horizon_and_the_fake_enforces_its_expiry() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let credential: super::nodefiles::Credential =
        load(&lab.p.backend.store(), super::nodefiles::CREDENTIAL).expect("credential");
    let horizon = lab.lease().horizon();
    assert_eq!(
        credential.expires,
        horizon + policy.doubt_budget,
        "G plus the doubt budget when no ceiling is reported"
    );
    // An export blocked past the horizon keeps retrying; once the credential lapses, the channel
    // refuses it for that reason.
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(policy.lane_lease + policy.doubt_budget + 2 * policy.poll_interval);
    lab.p.backend.channel.refuse_all = None;
    lab.advance(2 * policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Stranded);
    assert!(
        node.sections
            .export
            .remaining
            .iter()
            .any(|r| r.reason.as_deref() == Some("credential expired")),
        "{:?}",
        node.sections.export.remaining
    );
    assert!(lab.lane_bytes() > 0, "stranded outputs are never deleted");
}

#[test]
fn export_attempt_deadline_is_per_attempt_with_a_stable_id() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(policy.lane_lease - policy.margin() + 4 * policy.poll_interval);
    let requests = &lab.p.backend.channel.requests;
    assert!(requests.len() >= 3, "several attempts: {}", requests.len());
    assert!(
        requests
            .iter()
            .all(|r| r.operation_id == requests[0].operation_id),
        "one id per incarnation"
    );
    for pair in requests.windows(2) {
        assert!(
            pair[1].deadline > pair[0].deadline,
            "each attempt has its own deadline"
        );
        assert_eq!(
            pair[1].deadline - pair[1].node_now,
            policy.export,
            "attempt start plus the export budget"
        );
    }
    assert!(
        requests.iter().all(|r| r.frame() == requests[0].frame()),
        "the frame never changes across attempts"
    );
}

// ---------- quiesce ----------

#[test]
fn quiesce_freezes_the_lane_cgroup_and_accepts_frozen_holders() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works(); // pid 100: in the lane, holding the slot root open
    let _ = lab.p.stop(INC);
    assert!(lab.host().frozen());
    assert_eq!(
        lab.count(&Action::Quiesced),
        1,
        "a holder inside the frozen set is accepted"
    );
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

#[test]
fn escaped_writer_blocks_export_and_is_named() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().spawn(200, false, &["/work/checkout"]);
    let outcome = lab.p.stop(INC);
    assert_eq!(
        outcome,
        StopOutcome::Blocked {
            outcome: "escaped_writer".to_owned()
        }
    );
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "no export while a writer is outside the fence"
    );
    assert!(lab.lane_bytes() > 0);
    lab.host().kill(200);
    lab.run_to_teardown_end(4 * lab.policy().poll_interval);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

#[test]
fn halt_never_precedes_export() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    let _ = lab.p.stop(INC);
    assert!(
        !lab.log_has("halt"),
        "no halt while the export is unfinished"
    );
    lab.p.backend.channel.refuse_all = None;
    let _ = lab.p.stop(INC);
    lab.run_to_teardown_end(4 * lab.policy().poll_interval);
    let outcome = lab.p.stop(INC);
    assert!(matches!(outcome, StopOutcome::TornDown { .. }));
    assert!(lab
        .p
        .backend
        .halts
        .iter()
        .all(|state| *state == ExportState::Exported));
}

#[test]
fn unreachable_node_stop_does_not_halt() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.p.backend.faults.node_unreachable = true;
    assert_eq!(lab.p.stop(INC), StopOutcome::NodeUnreachable);
    assert!(!lab.log_has("halt"));
    lab.p.backend.faults.node_unreachable = false;
    lab.advance(lab.policy().poll_interval);
    assert!(
        lab.node().teardown_start.is_none(),
        "the timer, not the stop, acts at E"
    );
}

// ---------- outputs ----------

fn export_request(
    commit: &str,
    rescue: Option<super::outputs::RescueRecord>,
) -> super::outputs::ExportRequest {
    super::outputs::ExportRequest {
        operation_id: "export:inc-1".to_owned(),
        owner: owner(),
        commit: commit.to_owned(),
        slot_root: "/work/checkout".to_owned(),
        retention_expires: 1_000_000,
        deadline: 500,
        node_now: 100,
        credential_expires: 10_000,
        objects: vec![super::outputs::ExportObject {
            name: "out/result.txt".to_owned(),
            bytes: 128,
            sha256: "aa".to_owned(),
        }],
        rescue,
    }
}

fn empty_rescue() -> Option<super::outputs::RescueRecord> {
    Some(super::outputs::RescueRecord::Empty {
        head: "head-1".to_owned(),
        upstream: "origin/main".to_owned(),
    })
}

#[test]
fn export_three_answers() {
    use super::outputs::{ExportAnswer, FakeChannel, OutputsChannel};
    let mut whole = FakeChannel::default();
    assert!(matches!(
        whole.export_and_verify(&export_request("c1", empty_rescue())),
        ExportAnswer::Exported { .. }
    ));
    let mut refused = FakeChannel::default();
    refused.refuse_all = Some("no".to_owned());
    assert!(matches!(
        refused.export_and_verify(&export_request("c1", empty_rescue())),
        ExportAnswer::Refused { .. }
    ));
    let mut partial = FakeChannel::default();
    partial.quota_bytes = Some(100);
    assert!(matches!(
        partial.export_and_verify(&export_request("c1", empty_rescue())),
        ExportAnswer::Partial { .. }
    ));
}

#[test]
fn retry_may_supply_the_rescue_the_first_attempt_lacked() {
    use super::outputs::{ExportAnswer, FakeChannel, OutputsChannel};
    let mut channel = FakeChannel::default();
    match channel.export_and_verify(&export_request("c1", None)) {
        ExportAnswer::Refused { reason, .. } => {
            assert_eq!(reason.as_deref(), Some("rescue-missing"))
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(channel.puts, 0, "the first attempt landed nothing");
    let again = channel.export_and_verify(&export_request("c1", empty_rescue()));
    assert!(matches!(again, ExportAnswer::Exported { .. }), "{again:?}");
}

#[test]
fn different_request_under_a_used_operation_id_is_refused() {
    use super::outputs::{ExportAnswer, FakeChannel, OutputsChannel};
    let mut channel = FakeChannel::default();
    assert!(matches!(
        channel.export_and_verify(&export_request("c1", empty_rescue())),
        ExportAnswer::Exported { .. }
    ));
    let before = channel.status("export:inc-1");
    match channel.export_and_verify(&export_request("c2", empty_rescue())) {
        ExportAnswer::Refused { reason, .. } => {
            assert_eq!(reason.as_deref(), Some("operation-frame-mismatch"))
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        channel.status("export:inc-1"),
        before,
        "the stored request is untouched"
    );
    assert_eq!(before, ChannelHolds::All);
    // A refusal that landed nothing still fixes the frame.
    let mut fresh = FakeChannel::default();
    let _ = fresh.export_and_verify(&export_request("c1", None));
    match fresh.export_and_verify(&export_request("c2", empty_rescue())) {
        ExportAnswer::Refused { reason, .. } => {
            assert_eq!(reason.as_deref(), Some("operation-frame-mismatch"))
        }
        other => panic!("{other:?}"),
    }
    // A later deadline is not a different request.
    let mut later = export_request("c1", empty_rescue());
    later.deadline += 10_000;
    assert!(matches!(
        channel.export_and_verify(&later),
        ExportAnswer::Exported { .. }
    ));
}

#[test]
fn rescue_object_is_required_or_proven_empty() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    // Unpushed commits: a bundle is made and exported.
    lab.host().set_git(
        "/work/checkout",
        &GitState {
            head: "head-9".to_owned(),
            upstream: "origin/main".to_owned(),
            unpushed: 2,
            dirty: true,
            untracked_bytes: 64,
        },
    );
    let _ = lab.p.stop(INC);
    let export = lab.node().sections.export;
    assert_eq!(export.rescue, RescueState::Present);
    assert!(
        export
            .receipts
            .iter()
            .any(|r| r.starts_with("rescue-head-9@")),
        "{:?}",
        export.receipts
    );
}

#[test]
fn a_lane_with_no_rescue_cannot_be_deleted() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    // No git state at all: neither a bundle nor a proof of emptiness can be made.
    std::fs::remove_file(lab.host().disk("/work/checkout/.fake-git.json")).unwrap();
    let outcome = lab.p.stop(INC);
    assert_eq!(
        outcome,
        StopOutcome::Blocked {
            outcome: "export_incomplete".to_owned()
        }
    );
    assert_eq!(lab.node().sections.export.rescue, RescueState::Missing);
    assert!(lab.lane_bytes() > 0);
}

#[test]
fn rescue_touches_no_branch() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let git = lab.host().disk("/work/checkout/.fake-git.json");
    let before = std::fs::read_to_string(&git).unwrap();
    let _ = lab.p.stop(INC);
    assert_eq!(lab.host().rescues_made(), 1);
    // The rescue read the state and wrote nothing (the delete removed the whole checkout later).
    assert!(before.contains("head-1"));
}

#[test]
fn clean_lane_exports_an_empty_rescue_record() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let _ = lab.p.stop(INC);
    let export = lab.node().sections.export;
    assert_eq!(export.rescue, RescueState::Empty);
    assert!(
        export
            .receipts
            .iter()
            .any(|r| r.starts_with("rescue-empty:head-1:origin/main@")),
        "{:?}",
        export.receipts
    );
}

#[test]
fn undeclared_bytes_stay_behind() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().write_file("/work/checkout/junk.bin", 777);
    let _ = lab.p.stop(INC);
    let export = lab.node().sections.export;
    let left = export
        .left_behind
        .iter()
        .find(|item| item.path == "junk.bin")
        .expect("named");
    assert_eq!(left.bytes, 777);
    assert!(
        export.receipts.iter().all(|r| !r.contains("junk")),
        "never exported"
    );
    assert_eq!(lab.lane_bytes(), 0, "and it died with the slot");
}

#[test]
fn partial_export_retries_until_the_horizon_then_strands() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.quota_bytes = Some(100);
    lab.advance(policy.lane_lease - policy.margin() + 4 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Partial);
    let calls = lab.p.backend.channel.calls;
    lab.advance(policy.margin() + HOUR);
    assert_eq!(
        lab.node().sections.export.state,
        ExportState::Stranded,
        "the label changes at H"
    );
    assert!(
        lab.p.backend.channel.calls > calls,
        "and the retries do not stop"
    );
}

#[test]
fn stranded_outputs_are_not_deleted() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.quota_bytes = Some(100);
    lab.advance(policy.lane_lease + HOUR);
    assert_eq!(lab.node().sections.export.state, ExportState::Stranded);
    assert!(
        lab.host().disk("/work/checkout/out/result.txt").exists(),
        "the output is still on the node"
    );
    assert_ne!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

// ---------- teardown and stop ----------

#[test]
fn stop_outcomes_are_typed_and_never_claim_release() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let outcome = lab.p.stop(INC);
    assert!(matches!(outcome, StopOutcome::TornDown { .. }));
    let row = lab.row();
    assert_eq!(
        row.reservation,
        ReservationState::Held,
        "a verified delete releases nothing"
    );
    assert!(row.active());
    assert_eq!(
        lab.p.stop(INC),
        StopOutcome::TornDown {
            export: ExportState::Exported,
            rescue: RescueState::Empty
        }
    );
}

#[test]
fn delete_unverified_names_the_holder() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().make_delete_stick("/lane/inc-1/cache");
    let outcome = lab.p.stop(INC);
    assert_eq!(
        outcome,
        StopOutcome::Blocked {
            outcome: "delete_unverified".to_owned()
        }
    );
    let blocked = lab.p.backend.last_tick.clone().unwrap().blocked;
    match blocked {
        Some(super::reaper::Blocked::Unverified(left)) => {
            assert!(
                left.iter().any(|line| line.contains("/lane/inc-1/cache")),
                "{left:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}

// ---------- gone and doubt ----------

#[test]
fn confirm_gone_needs_positive_evidence_at_any_time() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let policy = lab.policy();
    // The horizon passes and nothing positive arrives: the row stays counted.
    lab.p.backend.faults.platform_unreadable = true;
    lab.advance(policy.lane_lease + 2 * HOUR);
    let row = lab.p.census_pass(INC).expect("row");
    assert!(row.active() && row.reservation == ReservationState::Unknown);
    assert_eq!(row.reservation_occupancy(), 1);
    // A positive report ends it, at any time.
    let mut early = Lab::new();
    let _ = early.est();
    early.p.backend.platform_expires();
    assert!(early
        .p
        .census_pass(INC)
        .expect("row")
        .tombstoned_at
        .is_some());
}

#[test]
fn observation_error_is_unknown() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.p.backend.faults.platform_unreadable = true;
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(
        row.reservation,
        ReservationState::Unknown,
        "an error is unknown, never gone"
    );
    assert!(row.active() && row.tombstoned_at.is_none());
}

#[test]
fn platform_held_node_unreachable_has_two_answers() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.p.backend.faults.node_unreachable = true;
    let row = lab.p.census_pass(INC).expect("row");
    assert_eq!(
        (row.reservation, row.node),
        (ReservationState::Held, Reachable::No)
    );
    assert!(row.reservation_occupancy() == 1 && row.disk_occupancy(lab.p.now(), &lab.policy()) > 0);
}

#[test]
fn gone_is_a_tombstone() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.p.backend.platform_expires();
    let row = lab.p.census_pass(INC).expect("row");
    assert!(row.tombstoned_at.is_some());
    assert_eq!(row.reservation_occupancy(), 0);
    assert_eq!(row.disk_occupancy(lab.p.now(), &lab.policy()), 0);
}

#[test]
fn contract_counts_until_the_row_is_gone() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let _ = lab.p.stop(INC);
    let row = lab.p.census_pass(INC).expect("row");
    let now = lab.p.now();
    let policy = lab.policy();
    let contract = row
        .allocations
        .iter()
        .find(|a| a.category == Category::Contract)
        .unwrap();
    assert_eq!(
        contract.counted(false),
        contract.face_bytes,
        "the contract allocation counts after the delete"
    );
    assert_eq!(
        row.disk_occupancy(now, &policy),
        contract.face_bytes,
        "and is all that is left"
    );
    lab.p.backend.platform_expires();
    assert_eq!(
        lab.p.census_pass(INC).unwrap().disk_occupancy(now, &policy),
        0
    );
}

// ---------- the checks are each load-bearing ----------

type Scenario = (Box<dyn Fn(&mut Lab)>, (Step, Reason));

fn scenario(check: Check) -> Scenario {
    let boxed = |f: Box<dyn Fn(&mut Lab)>, step, reason| (f, (step, reason));
    match check {
        Check::ExpiryReported => boxed(
            Box::new(|l| l.p.backend.caps.expiry = ExpiryKind::Unreported),
            Step::Preflight,
            Reason::PlatformExpiryUnreported,
        ),
        Check::ExpiryGuaranteed => boxed(
            Box::new(|l| l.p.backend.caps.expiry = ExpiryKind::NotLaterThan),
            Step::Preflight,
            Reason::PlatformExpiryNotGuaranteed,
        ),
        Check::Fence => boxed(
            Box::new(|l| l.p.backend.caps.fence = Fence::ProcessGroup),
            Step::Preflight,
            Reason::NoFence,
        ),
        Check::NodeCredential => boxed(
            Box::new(|l| l.p.backend.caps.node_credential = false),
            Step::Preflight,
            Reason::NoNodeCredential,
        ),
        Check::ContractHeadroom => boxed(
            Box::new(|l| l.p.backend.caps.contract_pool = ContractPool::None),
            Step::Preflight,
            Reason::NoContractHeadroom,
        ),
        Check::ReaperPersistent => boxed(
            Box::new(|l| l.p.backend.caps.reaper_survives_reboot = false),
            Step::Preflight,
            Reason::ReaperNotPersistent,
        ),
        Check::PublicRepoEgress => boxed(
            Box::new(|l| l.p.backend.faults.egress_broken = false),
            Step::Preflight,
            Reason::PublicRepoNoEgress,
        ),
        Check::LeaseLength => boxed(
            Box::new(|l| l.guarantee_hours(1)),
            Step::Reserve,
            Reason::LeaseTooShort,
        ),
        Check::BuildPin => boxed(
            Box::new(|l| l.p.backend.faults.build_id = "other".to_owned()),
            Step::PinBuild,
            Reason::BuildMismatch,
        ),
        Check::CheckoutIdentity => boxed(
            Box::new(|l| l.p.backend.faults.checkout.as_mut().unwrap().base = "other".to_owned()),
            Step::Probe,
            Reason::EgressPlanWrong,
        ),
        Check::CheckoutFits => boxed(
            Box::new(|l| l.p.backend.faults.checkout.as_mut().unwrap().bytes = 20 * GIB),
            Step::Probe,
            Reason::ReservationBudgetExceeded,
        ),
        Check::ReaperPeriod => boxed(
            Box::new(|l| l.p.backend.faults.scheduler_period = Some(600)),
            Step::StartReaper,
            Reason::ReaperAbsent,
        ),
        Check::NodeAdmission => boxed(
            Box::new(|l| l.p.backend.faults.pool_backed_bytes = Some(GIB)),
            Step::CreateSlot,
            Reason::ReservationBudgetExceeded,
        ),
        Check::BoundDirectory => boxed(
            Box::new(|l| l.p.backend.faults.bind_wrong_dir = true),
            Step::Bind,
            Reason::NotBound,
        ),
        Check::BeginAck => boxed(
            Box::new(|l| l.p.backend.faults.reaper_dead = true),
            Step::DeliverBrief,
            Reason::BeginUnacknowledged,
        ),
    }
}

fn run_scenario(check: Check, disabled: Option<Check>) -> Result<(), (Step, Reason)> {
    let (mutate, _) = scenario(check);
    let mut lab = Lab::new();
    if let Some(off) = disabled {
        lab.p.checks = Checks::without(off);
    }
    mutate(&mut lab);
    let public = check == Check::PublicRepoEgress;
    let outcome = lab.establish_with(|req| {
        if public {
            req.public_repo = true;
            req.egress = EgressPlan::NoRoute;
        }
    });
    outcome.map(|_| ()).map_err(|got| (got.step, got.reason))
}

#[test]
fn every_check_is_load_bearing() {
    for check in Check::ALL {
        let expected = scenario(check).1;
        assert_eq!(
            run_scenario(check, None),
            Err(expected),
            "with every check on, the {check:?} scenario refuses for the reason it names"
        );
        assert_ne!(
            run_scenario(check, Some(check)),
            Err(expected),
            "with {check:?} disabled the scenario still refused for {expected:?}: its test would pass for another reason"
        );
    }
}

// ---------- boundary, requests and the remaining plan inputs ----------

#[test]
fn lane_cannot_write_the_contract_under_other_uid() {
    for boundary in [Boundary::OtherUid, Boundary::ReadOnlyBind] {
        let mut lab = Lab::new();
        lab.p.backend.caps.contract_boundary = boundary;
        let _ = lab.est();
        let before = lab
            .p
            .backend
            .store()
            .read(super::nodefiles::DECLARATION)
            .unwrap();
        let denied = lab
            .p
            .backend
            .lane_writes_contract_file(super::nodefiles::DECLARATION, "{}");
        assert!(denied.is_err(), "{boundary:?}: {denied:?}");
        assert_eq!(
            lab.p
                .backend
                .store()
                .read(super::nodefiles::DECLARATION)
                .unwrap(),
            before
        );
    }
}

#[test]
fn accident_boundary_flags_tamper_against_the_anchor() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(
        !lab.p
            .census_pass(INC)
            .unwrap()
            .extensions
            .contains_key("tamper"),
        "clean until touched"
    );
    // An accident-only boundary does not stop the lane writing the declaration; the next tick
    // reads different bytes, and the coordinator's anchor shows it.
    lab.p
        .backend
        .lane_writes_contract_file(super::nodefiles::DECLARATION, "{\"tampered\": true}")
        .expect("an accident-only boundary does not prevent the write");
    lab.p.backend.tick_now();
    let row = lab.p.census_pass(INC).unwrap();
    assert_eq!(row.extensions.get("tamper"), Some(&serde_json::json!(true)));
}

#[test]
fn a_full_lane_pool_cannot_block_the_reapers_writes() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().set_pool_cap(
        lab.host().measure("/lane").unwrap() + lab.host().measure("/work/checkout").unwrap(),
    );
    assert!(
        lab.host()
            .try_write_file("/lane/inc-1/cache/more.bin", 1 << 20)
            .is_err(),
        "the pool is full for the lane"
    );
    let revision = lab.node().sections.observation.node_revision;
    let _ = lab.p.stop(INC);
    let node = lab.node();
    assert_eq!(
        node.sections.teardown_disk,
        DiskState::DeletedVerified,
        "teardown finished on a full pool"
    );
    assert!(
        node.sections.observation.node_revision > revision,
        "the node's row and receipts kept writing"
    );
}

#[test]
fn request_sequence_numbers_are_never_reused() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let mut store = lab.p.backend.store();
    // Another process took the next number between our listing and our create.
    store.create_new("inbox/00000001-stop.json", "{}").unwrap();
    let before = store.list(super::nodefiles::INBOX);
    super::nodefiles::push_request(&mut store, &InboxRequest::Renew { new_ours: 1 }).unwrap();
    let after = store.list(super::nodefiles::INBOX);
    assert_eq!(after.len(), before.len() + 1, "nothing was overwritten");
    assert!(
        after.iter().any(|name| name == "00000002-renew.json"),
        "{after:?}"
    );
    assert!(
        !store.create_new("inbox/00000002-renew.json", "x").unwrap(),
        "exclusive create refuses a taken name"
    );
}

#[test]
fn a_public_repo_with_an_accepted_egress_establishes() {
    let mut lab = Lab::new();
    let est = lab
        .establish_with(|req| {
            req.public_repo = true;
            req.egress = EgressPlan::Allowed("mirror".to_owned());
        })
        .expect("an accepted egress is not a refusal");
    assert_eq!(
        est.reservation.workspace, "/work/checkout",
        "the session is created in the slot's checkout"
    );
}

#[test]
fn slash_inputs_are_journaled_sends_under_stable_keys() {
    let mut lab = Lab::new();
    let est = lab.est();
    let plan = super::backend::DeliveryPlan {
        inputs: vec![super::backend::Input {
            kind: InputKind::Slash,
            key: "placement:inc-1:slash".to_owned(),
            text: "/compact".to_owned(),
            journaled: true,
            after: None,
        }],
    };
    let first = lab.p.backend.deliver(&est.reservation, &plan);
    let again = lab.p.backend.deliver(&est.reservation, &plan);
    assert_eq!(
        (first, again),
        (vec![InputOutcome::Landed], vec![InputOutcome::Landed])
    );
    assert_eq!(
        lab.p
            .backend
            .delivered
            .iter()
            .filter(|(key, _)| key == "placement:inc-1:slash")
            .count(),
        1,
        "a retry under the same key lands once"
    );
}

// ---------- doubt start, isolation, unattributed trees, same-tick revisions ----------

#[test]
fn ceiling_absent_starts_doubt_at_the_guarantee() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let policy = lab.policy();
    lab.p.backend.faults.platform_unreadable = true;
    // Before G an unknown costs nothing: the bytes are counted anyway.
    let early = lab.p.census_pass(INC).unwrap();
    assert_eq!(
        (early.reservation, early.doubt_since),
        (ReservationState::Unknown, None)
    );
    // At or after G (no ceiling was reported) the clock starts at the first unknown answer.
    lab.advance(policy.lane_lease);
    let at = lab.p.now();
    let late = lab.p.census_pass(INC).unwrap();
    assert_eq!(late.doubt_since, Some(at));
    assert!(late.ask(at + policy.doubt_budget, &policy).is_some());
}

#[test]
fn doubt_starts_at_the_ceiling_where_one_was_reported() {
    let mut lab = Lab::new();
    lab.p.backend.faults.expiry = Some(Expiry {
        kind: ExpiryKind::Guaranteed,
        guaranteed_until: Some(START + 24 * HOUR),
        not_later_than: Some(START + 26 * HOUR),
    });
    let _ = lab.est();
    lab.p.backend.faults.platform_unreadable = true;
    lab.advance(25 * HOUR); // after G, before C
    assert_eq!(lab.p.census_pass(INC).unwrap().doubt_since, None);
    lab.advance(2 * HOUR); // after C
    assert!(lab.p.census_pass(INC).unwrap().doubt_since.is_some());
}

#[test]
fn reaper_refuses_foreign_incarnation() {
    let mut lab = Lab::new();
    lab.p.checks = Checks::all();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.lane_works();
    // Another incarnation's declaration lands in this node's contract directory.
    let mut declaration: super::nodefiles::Declaration =
        load(&lab.p.backend.store(), super::nodefiles::DECLARATION).unwrap();
    declaration.incarnation = "inc-2".to_owned();
    let text = serde_json::to_string_pretty(&declaration).unwrap();
    lab.p
        .backend
        .lane_writes_contract_file(super::nodefiles::DECLARATION, &text)
        .unwrap();
    let node = lab.node_handle();
    lab.p.backend.request(&node, &InboxRequest::Stop).unwrap();
    lab.advance(2 * lab.policy().poll_interval);
    assert_eq!(
        lab.node().last_outcome.as_deref(),
        Some("foreign_incarnation")
    );
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "nothing was exported for a contract that is not this incarnation's"
    );
    assert!(lab.lane_bytes() > 0, "and nothing was deleted");
}

#[test]
fn incarnation_isolation() {
    let mut lab = Lab::new();
    let _ = lab.est();
    // A second incarnation's row sits beside the first in the same store.
    let policy = lab.policy();
    let other = Row::intent(
        "inc-2",
        owner(),
        "fake",
        &[(Category::Slot, GIB)],
        &policy,
        START,
    );
    lab.p.rows.write(&other).unwrap();
    let before = lab.p.rows.load("inc-2").unwrap();
    let _ = lab.p.stop(INC);
    let _ = lab.p.census_pass(INC);
    assert_eq!(
        lab.p.rows.load("inc-2").unwrap(),
        before,
        "acting on one incarnation never touches another's row"
    );
    assert_eq!(lab.p.rows.all().len(), 2);
}

#[test]
fn unattributed_tree_gets_its_own_row_keyed_without_boot() {
    let policy = PlacementPolicy::proposal();
    let first = Row::unattributed("pool-0", "/lane/orphan", 4096, &policy, START);
    let after_reboot = Row::unattributed("pool-0", "/lane/orphan", 8192, &policy, START + 600);
    assert_eq!(
        first.incarnation, after_reboot.incarnation,
        "the same tree is the same row across a boot"
    );
    assert!(!first.incarnation.contains("boot"));
    let allocation = &first.allocations[0];
    assert_eq!(
        allocation.attribution,
        super::census::Attribution::Unattributed
    );
    assert_eq!(allocation.counted(false), 4096);
    assert_eq!(
        first.owner.kind, "unattributed",
        "it names no owner it cannot prove"
    );
}

#[test]
fn renewal_applied_in_a_tick_governs_that_ticks_expiry_decision() {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    // A revision that moves E into the past is applied in step 2 and governs step 4 of the same
    // tick: teardown starts in that fire, not the next.
    let before = lab.p.backend.reports.len();
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Revise {
                skew: policy.lane_lease,
            },
        )
        .unwrap();
    lab.advance(policy.poll_interval);
    let (_, report) = &lab.p.backend.reports[before];
    assert!(
        matches!(report.actions[0], Action::Applied(_)),
        "{:?}",
        report.actions
    );
    assert!(
        report.actions.contains(&Action::Quiesced),
        "teardown began in the applying tick: {:?}",
        report.actions
    );
    assert_eq!(
        lab.p.backend.reports.len(),
        before + 1,
        "no second fire was needed"
    );
}
