//! The fake backend (design section 13): a node that is a directory tree under a test root, with
//! its own clock, programmable faults and crash points inside every verb. The reaper it runs is
//! the real `placement::reaper` state machine, over a store and host rebuilt from the node's
//! files before every tick. Nothing here spawns a process or opens a connection.

use super::backend::{
    Armed, Backend, Bound, Boundary, BuildPin, Capabilities, CheckoutFacts, Contract, DeliveryPlan,
    EgressPlan, InputKind, InputOutcome, Node, NodeObservation, NodeSlot, PlatformState,
    Reservation, ReserveRequest, Unreadable,
};
use super::census::{
    AllocState, Backing, BackingClass, Category, ExportState, Identity, ReservationState,
};
use super::channel::{ChannelConfig, ColdHome, FakeChannel};
use super::clock::{Clock, ManualClock};
use super::export::{ExportSection, FakeJournal};
use super::fakehost::{FakeHost, GitState};
use super::host::{GitFacts, NodeHost};
use super::lease::{Expiry, ExpiryKind};
use super::nodefiles::{
    load, push_request, save, Declaration, InboxRequest, Manifest, NodeRow, DECLARATION,
    HARVEST_CREDENTIAL, LEASE, MANIFEST, NODE_CREDENTIAL, REJECTED, ROW,
};
use super::policy::PlacementPolicy;
use super::reaper::{files_digest, start_chain, tick, Rejection, TickEnv, TickReport};
use super::store::{FlakyStore, Found, FsStore, NodeStore, SyncLog};
use super::types::{Reason, Refusal, Secs, Step};
use std::path::PathBuf;

/// How long a fire the unit's period is not known to is told to wait: no timer is armed, so there
/// is no period of its own, and the policy of no incarnation is read for one.
const UNARMED_PERIOD: Secs = 60;

/// The holder name node-side verbs take the incarnation lock under.
pub(crate) const VERB_HOLDER: &str = "node-verb";

/// Where inside a verb a crash lands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Point {
    /// Before any effect.
    Before,
    /// Part-way through a multi-part effect.
    Mid,
    /// After the effect, before the acknowledgement.
    After,
}

/// What the backend does that the adapter can only handle. Each field is a programmed fault.
#[derive(Clone, Debug)]
pub(crate) struct Faults {
    /// The platform refuses the caller.
    pub(crate) identity_denied: bool,
    /// The cap is reached.
    pub(crate) over_cap: bool,
    /// `create` exits 0 with no session id, though a session now exists.
    pub(crate) create_ambiguous: bool,
    /// `list` is a lagged projection: it cannot see a fresh session.
    pub(crate) list_lagged: bool,
    /// The expiry the platform reports; `None` is the default guarantee.
    pub(crate) expiry: Option<Expiry>,
    /// A session exists but no machine does.
    pub(crate) not_ready: bool,
    /// The build the node runs.
    pub(crate) build_id: String,
    /// The platform's adopted checkout.
    pub(crate) checkout: Option<CheckoutFacts>,
    /// The probe's egress promise does not hold.
    pub(crate) egress_broken: bool,
    /// Free bytes the node reports at ready.
    pub(crate) free_bytes: u64,
    /// What the node's pool can prove it backs; `None` is unproven.
    pub(crate) pool_backed_bytes: Option<u64>,
    /// Contract files do not write.
    pub(crate) node_write_fails: bool,
    /// The scheduler cannot be armed.
    pub(crate) reaper_absent: bool,
    /// The scheduler's period, when it is not `poll_interval`.
    pub(crate) scheduler_period: Option<Secs>,
    /// Each periodic fire runs this late.
    pub(crate) lateness: Secs,
    /// The slot cannot be created.
    pub(crate) create_slot_fails: bool,
    /// The harness starts in another directory.
    pub(crate) bind_wrong_dir: bool,
    /// One-shot outcomes forced on delivered inputs, by kind.
    pub(crate) input_outcomes: Vec<(InputKind, InputOutcome)>,
    /// The reaper never fires (its scheduler is dead).
    pub(crate) reaper_dead: bool,
    /// The node does not answer.
    pub(crate) node_unreachable: bool,
    /// The platform's answer cannot be read.
    pub(crate) platform_unreadable: bool,
    /// Run this much node time during the named verb, between its parts: a tick fires inside it.
    pub(crate) time_passes_inside: Option<(String, Secs)>,
    /// Run this much node time just before the named verb or request starts.
    pub(crate) time_passes_before: Option<(String, Secs)>,
    /// After a `begin` request lands, another process also queues this request.
    pub(crate) also_push_after_begin: Option<InboxRequest>,
    /// How long freezing the lane takes on the node's clocks.
    pub(crate) quiesce_takes: Secs,
    /// How long each lane-root delete takes on the node's clocks.
    pub(crate) delete_takes: Secs,
    /// Freezing the lane moves the node's wall clock by this much (negative: back), and nothing
    /// else's.
    pub(crate) freeze_wall_step: Secs,
    /// Reading the declared outputs moves the node's wall clock by this much (negative: back),
    /// and nothing else's.
    pub(crate) capture_wall_step: Secs,
    /// How long reading the declared outputs takes on every clock.
    pub(crate) capture_takes: Secs,
    /// How long building the rescue bundle takes on every clock.
    pub(crate) bundle_takes: Secs,
    /// How long measuring one lane root takes on every clock (verify).
    pub(crate) verify_takes: Secs,
    /// Deleting a root moves the node's wall clock by this much besides (negative: back).
    pub(crate) delete_wall_step: Secs,
    /// The node-local store is seeded without the last declared output.
    pub(crate) store_drops_output: bool,
    /// The store's own `init` refuses what it is given.
    pub(crate) store_init_refused: bool,
    /// The next tick's store accepts this many writes, then fails; one tick only.
    pub(crate) store_writes_before_failure: Option<usize>,
    /// Every removal of a node file fails.
    pub(crate) store_remove_fails: bool,
    /// Node files (relative paths) that are there and cannot be read.
    pub(crate) store_unreadable: Vec<String>,
}

impl Faults {
    /// A node that works.
    pub(crate) fn good(policy: &PlacementPolicy) -> Self {
        let spec = policy
            .envspecs
            .values()
            .next()
            .expect("the proposal has an envspec");
        Self {
            identity_denied: false,
            over_cap: false,
            create_ambiguous: false,
            list_lagged: false,
            expiry: None,
            not_ready: false,
            build_id: "pin-1".to_owned(),
            checkout: Some(CheckoutFacts {
                root: spec.checkout_root.clone(),
                repo: spec.repo.clone(),
                base: spec.base.clone(),
                clean: true,
                bytes: 2 * 1024 * 1024,
            }),
            egress_broken: false,
            free_bytes: 500 * 1024 * 1024 * 1024,
            pool_backed_bytes: Some(400 * 1024 * 1024 * 1024),
            node_write_fails: false,
            reaper_absent: false,
            scheduler_period: None,
            lateness: 0,
            create_slot_fails: false,
            bind_wrong_dir: false,
            input_outcomes: Vec::new(),
            reaper_dead: false,
            node_unreachable: false,
            platform_unreadable: false,
            time_passes_inside: None,
            time_passes_before: None,
            also_push_after_begin: None,
            quiesce_takes: 0,
            delete_takes: 0,
            freeze_wall_step: 0,
            capture_wall_step: 0,
            capture_takes: 0,
            bundle_takes: 0,
            verify_takes: 0,
            delete_wall_step: 0,
            store_drops_output: false,
            store_init_refused: false,
            store_writes_before_failure: None,
            store_remove_fails: false,
            store_unreadable: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct Held {
    reservation: Reservation,
    title: String,
    platform: ReservationState,
}

#[derive(Clone, Copy, Debug)]
struct Sched {
    armed_at: Secs,
    period: Secs,
    last: Secs,
    idle_until: Secs,
}

/// The fake backend.
pub(crate) struct FakeBackend {
    root: PathBuf,
    /// What the node's store did to make its writes durable (the fake skips the fsync and keeps
    /// the order it would have made them in).
    pub(crate) sync_log: SyncLog,
    /// The coordinator's clock.
    pub(crate) coord: ManualClock,
    /// The node's clock, with its own offset and steps.
    pub(crate) node_clock: ManualClock,
    /// What the backend reports it can do.
    pub(crate) caps: Capabilities,
    /// Programmed faults.
    pub(crate) faults: Faults,
    /// The outputs channel the reaper reaches with the node credential.
    pub(crate) channel: FakeChannel,
    /// The off-node journal destination the reaper reaches with the harvest credential.
    pub(crate) journal: FakeJournal,
    /// A monotonic clock: it only ever moves forward, whatever the wall clocks do.
    pub(crate) mono: ManualClock,
    /// The channel's configuration, as the adapter reads it.
    pub(crate) config: ChannelConfig,
    pub(crate) policy: PlacementPolicy,
    /// Every backend verb, in the order the adapter called it.
    pub(crate) log: Vec<String>,
    /// Inputs that landed in the session, as (key, text), in order.
    pub(crate) delivered: Vec<(String, String)>,
    /// The prompt each session was created with.
    pub(crate) session_prompts: Vec<Option<String>>,
    /// The export state the node showed at each halt.
    pub(crate) halts: Vec<ExportState>,
    held: Vec<Held>,
    incarnation: String,
    goal: Option<String>,
    crash: Option<(String, Point)>,
    sched: Option<Sched>,
    inbox_dirty: bool,
    next_id: u32,
    /// How many reaper fires ran.
    pub(crate) ticks: u32,
    /// The last fire's report.
    pub(crate) last_tick: Option<TickReport>,
    /// Every fire's report, in order, with the node clock at its start.
    pub(crate) reports: Vec<(Secs, TickReport)>,
    /// The node clock at the end of each fire, parallel to `reports`.
    pub(crate) ends: Vec<Secs>,
}

impl FakeBackend {
    /// A fresh node under `root`, with the coordinator's clock at `coord_start` and the node's
    /// `offset` ahead of it.
    pub(crate) fn new(
        root: impl Into<PathBuf>,
        policy: &PlacementPolicy,
        coord_start: Secs,
        offset: Secs,
    ) -> Self {
        let root = root.into();
        let host = FakeHost::new(&root);
        let faults = Faults::good(policy);
        if let Some(checkout) = &faults.checkout {
            host.write_file(
                &format!("{}/src/main.rs", checkout.root),
                checkout.bytes as usize,
            );
            host.set_git(
                &checkout.root,
                &GitState {
                    head: "head-1".to_owned(),
                    upstream: "origin/main".to_owned(),
                    unpushed: 0,
                    dirty: false,
                    untracked_bytes: 0,
                    ..GitState::default()
                },
            );
        }
        let coord = ManualClock::at(coord_start);
        let node_clock = ManualClock::at(coord_start + offset);
        let mono = ManualClock::at(0);
        let config = ChannelConfig {
            cold_home: ColdHome::Manifold {
                bucket: "bucket-0".to_owned(),
                prefix: "cold".to_owned(),
            },
            manifold_client: true,
        };
        let mut channel =
            FakeChannel::new(config.clone(), Box::new(host.clone()), node_clock.clone());
        channel.clocks = vec![coord.clone(), node_clock.clone(), mono.clone()];
        let journal = FakeJournal::new(node_clock.clone(), "bucket-0");
        journal.spend_on_put(vec![coord.clone(), node_clock.clone(), mono.clone()], 0);
        Self {
            root,
            sync_log: SyncLog::default(),
            coord,
            node_clock,
            mono,
            config,
            journal,
            caps: Capabilities::good(),
            faults,
            channel,
            policy: policy.clone(),
            log: Vec::new(),
            delivered: Vec::new(),
            session_prompts: Vec::new(),
            halts: Vec::new(),
            held: Vec::new(),
            incarnation: String::new(),
            goal: None,
            crash: None,
            sched: None,
            inbox_dirty: false,
            next_id: 0,
            ticks: 0,
            last_tick: None,
            reports: Vec::new(),
            ends: Vec::new(),
        }
    }

    /// Change the outputs channel's configuration, before the lane is established.
    pub(crate) fn set_channel_config(&mut self, config: ChannelConfig) {
        let clocks = self.channel.clocks.clone();
        self.channel = FakeChannel::new(
            config.clone(),
            Box::new(self.host()),
            self.node_clock.clone(),
        );
        self.channel.clocks = clocks;
        self.config = config;
    }

    /// The node's machine, rebuilt from its files.
    pub(crate) fn host(&self) -> FakeHost {
        FakeHost::new(&self.root)
    }

    /// The node's contract files, rebuilt from the directory.
    pub(crate) fn store(&self) -> FsStore {
        FsStore::new(self.host().contract_dir())
            .without_sync()
            .with_log(self.sync_log.clone())
    }

    /// Crash the coordinator at `point` inside `verb`, once.
    pub(crate) fn crash_at(&mut self, verb: &str, point: Point) {
        self.crash = Some((verb.to_owned(), point));
    }

    fn crash_hit(&mut self, verb: &str, point: Point) -> bool {
        if self
            .crash
            .as_ref()
            .is_some_and(|(v, p)| v == verb && *p == point)
        {
            self.crash = None;
            return true;
        }
        false
    }

    fn crashed(step: Step, verb: &str, point: Point) -> Refusal {
        Refusal::new(step, Reason::Crashed, format!("crash {point:?} {verb}"))
    }

    /// Time passes inside a verb, between its parts, when a test asks: a tick fires while the
    /// verb holds the incarnation lock.
    fn mid_point(&mut self, step: Step, verb: &str) -> Result<(), Refusal> {
        if self.crash_hit(verb, Point::Mid) {
            return Err(Self::crashed(step, verb, Point::Mid));
        }
        if let Some((name, secs)) = self.faults.time_passes_inside.clone() {
            if name == verb {
                self.faults.time_passes_inside = None;
                self.advance(secs);
            }
        }
        Ok(())
    }

    fn pass_time_before(&mut self, verb: &str) {
        if let Some((name, secs)) = self.faults.time_passes_before.clone() {
            if name == verb {
                self.faults.time_passes_before = None;
                self.advance(secs);
            }
        }
    }

    fn take_lock(&self, step: Step) -> Result<FsStore, Refusal> {
        let mut store = self.store();
        match store.try_lock(VERB_HOLDER) {
            Ok(true) => Ok(store),
            Ok(false) => Err(Refusal::new(
                step,
                Reason::NodeWriteFailed,
                "the incarnation lock is busy",
            )),
            Err(error) => Err(Refusal::new(
                step,
                Reason::NodeWriteFailed,
                format!("the incarnation lock could not be taken: {error}"),
            )),
        }
    }

    fn release<T>(store: &mut FsStore, out: &Result<T, Refusal>) {
        if matches!(out, Err(refusal) if refusal.reason == Reason::Crashed) {
            store.release_dead(); // the kernel releases an flock when its holder dies
        } else {
            let _ = store.unlock(VERB_HOLDER);
        }
    }

    // ---- the node's clock and its scheduler ----

    /// Let `secs` pass on both clocks, running the reaper at every periodic fire that falls in
    /// the window. A fire skipped because it would find nothing to do changes nothing a fire
    /// would see, so the loop jumps to the first fire that matters.
    pub(crate) fn advance(&mut self, secs: Secs) {
        let target = self.node_clock.now() + secs;
        while let Some(fire_at) = self.next_fire_at(target) {
            let delta = fire_at - self.node_clock.now();
            if delta > 0 {
                self.coord.advance(delta);
                self.node_clock.advance(delta);
            }
            self.tick_now();
        }
        let rest = target - self.node_clock.now();
        if rest > 0 {
            self.coord.advance(rest);
            self.node_clock.advance(rest);
        }
    }

    fn next_fire_at(&self, target: Secs) -> Option<Secs> {
        let sched = self.sched?;
        if self.faults.reaper_dead {
            return None;
        }
        let want = if self.inbox_dirty {
            sched.last + 1
        } else {
            sched.idle_until.max(sched.last + 1)
        };
        let lateness = self.faults.lateness;
        let k = ((want - lateness - sched.armed_at + sched.period - 1) / sched.period).max(1);
        let at = sched.armed_at + k * sched.period + lateness;
        (at <= target).then_some(at)
    }

    /// Fire the reaper once, now, from files rebuilt for the purpose.
    pub(crate) fn tick_now(&mut self) -> TickReport {
        let mut store = FlakyStore {
            inner: self.store(),
            writes_left: self.faults.store_writes_before_failure.take(),
            remove_fails: self.faults.store_remove_fails,
            unreadable: self.faults.store_unreadable.clone(),
        };
        let mut host = TimedHost {
            wall: self.node_clock.clone(),
            capture_wall_step: self.faults.capture_wall_step,
            freeze_wall_step: self.faults.freeze_wall_step,
            inner: self.host(),
            clocks: vec![
                self.coord.clone(),
                self.node_clock.clone(),
                self.mono.clone(),
            ],
            freeze_takes: self.faults.quiesce_takes,
            delete_takes: self.faults.delete_takes,
            capture_takes: self.faults.capture_takes,
            bundle_takes: self.faults.bundle_takes,
            verify_takes: self.faults.verify_takes,
            delete_wall_step: self.faults.delete_wall_step,
        };
        let now = self.node_clock.now();
        let report = {
            let mut env = TickEnv {
                store: &mut store,
                host: &mut host,
                channel: &mut self.channel,
                journal: &mut self.journal,
                now,
                clock: &self.node_clock,
                mono: &self.mono,
                incarnation: &self.incarnation,
                timer_period: self
                    .sched
                    .as_ref()
                    .map_or(UNARMED_PERIOD, |sched| sched.period),
            };
            tick(&mut env)
        };
        if let Some(sched) = self.sched.as_mut() {
            sched.last = now;
            sched.idle_until = report.idle_until;
        }
        self.inbox_dirty = false;
        self.ticks += 1;
        self.last_tick = Some(report.clone());
        self.reports.push((now, report.clone()));
        self.ends.push(self.node_clock.now());
        report
    }

    /// The lane tries to write a file in the node's contract directory. A boundary that can stop
    /// it (another uid, a read-only bind) does; an accident-only boundary does not.
    pub(crate) fn lane_writes_contract_file(&self, name: &str, text: &str) -> Result<(), String> {
        match self.caps.contract_boundary {
            Boundary::OtherUid | Boundary::ReadOnlyBind => Err("permission denied".to_owned()),
            Boundary::AccidentOnly => {
                let mut store = self.store();
                store.write(name, text)
            }
        }
    }

    /// The lane handle: a write the lane makes, allowed only under the lane roots (every
    /// allocation but the contract), with no `.` or `..` segment on the way.
    pub(crate) fn lane_writes(&self, node_path: &str, bytes: usize) -> Result<(), String> {
        let declaration: Declaration =
            load(&self.store(), DECLARATION).ok_or_else(|| "no contract on the node".to_owned())?;
        let lexical = node_path.starts_with('/')
            && !node_path
                .split('/')
                .skip(1)
                .any(|part| part.is_empty() || part == "." || part == "..");
        let under = |root: &str| {
            node_path == root || node_path.starts_with(&format!("{}/", root.trim_end_matches('/')))
        };
        let allowed = lexical
            && declaration
                .allocations
                .iter()
                .filter(|allocation| allocation.category != Category::Contract)
                .filter_map(|allocation| allocation.path.as_deref())
                .any(under);
        if !allowed {
            return Err(format!("{node_path}: outside the lane roots"));
        }
        // No link on the way is followed: a symlink planted inside a lane root that points at
        // the contract directory (or anywhere else) is as far out as a `..` would be.
        if self.host().link_on_the_way(node_path) {
            return Err(format!(
                "{node_path}: a link on the way leaves the lane roots"
            ));
        }
        self.host().try_write_file(node_path, bytes)
    }

    /// The reaper's own row, read from the node's files.
    pub(crate) fn node_row(&self) -> Option<NodeRow> {
        load(&self.store(), ROW)
    }

    /// Reboot the node: a new boot id, an empty process table, and the scheduler gone unless the
    /// backend's scheduler survives a reboot.
    pub(crate) fn reboot(&mut self) {
        self.host().reboot();
        self.inbox_dirty = true; // the next periodic fire reads the new boot
        if !self.caps.reaper_survives_reboot {
            self.sched = None;
        }
    }

    /// The platform reports the reservation gone: the machine and its disk went with it.
    pub(crate) fn platform_expires(&mut self) {
        for held in &mut self.held {
            held.platform = ReservationState::Gone;
        }
        self.faults.reaper_dead = true;
        self.faults.node_unreachable = true;
    }

    /// The period of the armed timer, when one is armed.
    pub(crate) fn timer_period(&self) -> Option<Secs> {
        self.sched.as_ref().map(|sched| sched.period)
    }

    /// How many platform reservations are held or unknown.
    pub(crate) fn held_count(&self) -> usize {
        self.held
            .iter()
            .filter(|held| held.platform != ReservationState::Gone)
            .count()
    }

    fn unreachable(&self) -> bool {
        self.faults.node_unreachable
    }
}

impl Backend for FakeBackend {
    fn capabilities(&self) -> Capabilities {
        // The off-node capability is read off the configuration: a Manifold home with a client
        // that lands cold objects. A bucket being named is not it, and the flag on `caps` is
        // only this backend's own fault switch, which can take the capability away.
        let configured = matches!(self.config.cold_home, ColdHome::Manifold { .. })
            && self.config.manifold_client;
        Capabilities {
            outputs_destination_off_node: self.caps.outputs_destination_off_node && configured,
            ..self.caps
        }
    }

    fn now(&self) -> Secs {
        self.coord.now()
    }

    fn wait(&mut self, secs: Secs) {
        self.advance(secs);
    }

    fn reserve(&mut self, request: &ReserveRequest) -> Result<Reservation, Refusal> {
        self.log.push("reserve".to_owned());
        if self.crash_hit("reserve", Point::Before) {
            return Err(Self::crashed(Step::Reserve, "reserve", Point::Before));
        }
        if self.faults.identity_denied {
            return Err(Refusal::new(
                Step::Reserve,
                Reason::IdentityDenied,
                "the platform refused the caller",
            ));
        }
        if self.faults.over_cap {
            return Err(Refusal::new(
                Step::Reserve,
                Reason::OverCap,
                "the cap on reservations is reached",
            ));
        }
        self.session_prompts.push(request.prompt.clone());
        self.next_id += 1;
        let expiry = self.faults.expiry.unwrap_or(Expiry {
            kind: ExpiryKind::Guaranteed,
            guaranteed_until: Some(self.coord.now() + self.policy.lane_lease),
            not_later_than: None,
        });
        let reservation = Reservation {
            id: format!("res-{}", self.next_id),
            session_id: format!("session-{}", self.next_id),
            expiry,
            workspace: request.workspace.clone(),
        };
        self.held.push(Held {
            reservation: reservation.clone(),
            title: request.incarnation.clone(),
            platform: ReservationState::Held,
        });
        if self.crash_hit("reserve", Point::After) {
            return Err(Self::crashed(Step::Reserve, "reserve", Point::After));
        }
        if self.faults.create_ambiguous {
            return Err(Refusal::new(
                Step::Reserve,
                Reason::PauseByDoubt,
                "create exited 0 with no session id; a session may exist",
            ));
        }
        Ok(reservation)
    }

    fn find_by_title(&mut self, incarnation: &str) -> Result<Vec<Reservation>, Unreadable> {
        self.log.push("find_by_title".to_owned());
        if self.faults.platform_unreadable {
            return Err(Unreadable("list failed".to_owned()));
        }
        if self.faults.list_lagged {
            return Ok(Vec::new());
        }
        Ok(self
            .held
            .iter()
            .filter(|held| held.title == incarnation)
            .map(|held| held.reservation.clone())
            .collect())
    }

    fn ready(&mut self, reservation: &Reservation) -> Result<Node, Refusal> {
        self.log.push("ready".to_owned());
        if self.faults.not_ready {
            return Err(Refusal::new(
                Step::Ready,
                Reason::NotReady,
                "a session id is not a machine",
            ));
        }
        Ok(Node {
            id: format!("node-{}", reservation.id),
            boot_id: NodeHost::boot_id(&self.host()),
            clock_offset: self.node_clock.now() - self.coord.now(),
            free_bytes: self.faults.free_bytes,
            pool_backed_bytes: self.faults.pool_backed_bytes,
            build_id: self.faults.build_id.clone(),
            checkout: self.faults.checkout.clone(),
        })
    }

    fn pin_build(&mut self, node: &Node, _pin: &BuildPin) -> Result<String, Refusal> {
        self.log.push("pin_build".to_owned());
        Ok(node.build_id.clone())
    }

    fn probe(&mut self, node: &Node, _plan: &EgressPlan) -> Result<CheckoutFacts, Refusal> {
        self.log.push("probe".to_owned());
        if self.faults.egress_broken {
            return Err(Refusal::new(
                Step::Probe,
                Reason::EgressPlanWrong,
                "the node cannot reach what the plan promised",
            ));
        }
        node.checkout.clone().ok_or_else(|| {
            Refusal::new(
                Step::Probe,
                Reason::EgressPlanWrong,
                "no adopted checkout on the node",
            )
        })
    }

    fn write_contract(&mut self, _node: &Node, contract: &Contract) -> Result<(), Refusal> {
        self.log.push("write_contract".to_owned());
        let mut store = self.take_lock(Step::WriteContract)?;
        let out = self.write_contract_locked(&mut store, contract);
        Self::release(&mut store, &out);
        out
    }

    fn start_reaper(&mut self, _node: &Node) -> Result<Armed, Refusal> {
        self.log.push("start_reaper".to_owned());
        if self.crash_hit("start_reaper", Point::Before) {
            return Err(Self::crashed(
                Step::StartReaper,
                "start_reaper",
                Point::Before,
            ));
        }
        if self.faults.reaper_absent {
            return Err(Refusal::new(
                Step::StartReaper,
                Reason::ReaperAbsent,
                "the scheduler entry did not arm",
            ));
        }
        // The unit's period is the pinned policy's poll, read from the contract the node holds:
        // the backend's own copy of the policy is not the incarnation's.
        let pinned = load::<Declaration>(&self.store(), DECLARATION)
            .map(|declaration| declaration.policy.poll_interval);
        let Some(pinned) = pinned else {
            return Err(Refusal::new(
                Step::StartReaper,
                Reason::ReaperAbsent,
                "the contract the timer would serve is unreadable",
            ));
        };
        let period = self.faults.scheduler_period.unwrap_or(pinned);
        let now = self.node_clock.now();
        self.sched = Some(Sched {
            armed_at: now,
            period,
            last: now,
            idle_until: now,
        });
        if self.crash_hit("start_reaper", Point::After) {
            return Err(Self::crashed(
                Step::StartReaper,
                "start_reaper",
                Point::After,
            ));
        }
        Ok(Armed { period })
    }

    fn create_slot(
        &mut self,
        _node: &Node,
        declaration: &Declaration,
    ) -> Result<NodeSlot, Refusal> {
        self.log.push("create_slot".to_owned());
        self.pass_time_before("create_slot");
        let mut store = self.take_lock(Step::CreateSlot)?;
        let out = self.create_slot_locked(&mut store, declaration);
        Self::release(&mut store, &out);
        out
    }

    fn bind(
        &mut self,
        _node: &Node,
        slot: &NodeSlot,
        _reservation: &Reservation,
    ) -> Result<Bound, Refusal> {
        self.log.push("bind".to_owned());
        self.pass_time_before("bind");
        let mut store = self.take_lock(Step::Bind)?;
        let out = self.bind_locked(&store, slot);
        Self::release(&mut store, &out);
        out
    }

    fn deliver(&mut self, _reservation: &Reservation, plan: &DeliveryPlan) -> Vec<InputOutcome> {
        let mut outcomes: Vec<InputOutcome> = Vec::new();
        for (index, input) in plan.inputs.iter().enumerate() {
            if index == 1 && self.crash_hit("deliver", Point::Mid) {
                outcomes.push(InputOutcome::Failed);
                break;
            }
            if let Some(after) = input.after {
                if outcomes.get(after).copied() != Some(InputOutcome::Landed) {
                    outcomes.push(InputOutcome::NotSent);
                    continue;
                }
            }
            let forced = self
                .faults
                .input_outcomes
                .iter()
                .position(|(kind, _)| *kind == input.kind)
                .map(|at| self.faults.input_outcomes.remove(at).1);
            let already = self.delivered.iter().any(|(key, _)| key == &input.key);
            self.log.push(format!("deliver:{}", input.key));
            if !input.journaled {
                // A leading `/goal` is consumed by ingress: it changes the session's goal state
                // and leaves nothing in the history.
                if forced != Some(InputOutcome::Failed) {
                    self.goal = Some(input.text.trim_start_matches("/goal ").to_owned());
                }
                outcomes.push(forced.unwrap_or(InputOutcome::Landed));
                continue;
            }
            let outcome = match forced {
                Some(InputOutcome::Failed) => InputOutcome::Failed,
                Some(InputOutcome::Ambiguous) => {
                    if !already {
                        self.delivered.push((input.key.clone(), input.text.clone()));
                    }
                    InputOutcome::Ambiguous
                }
                _ => {
                    if !already {
                        self.delivered.push((input.key.clone(), input.text.clone()));
                    }
                    InputOutcome::Landed
                }
            };
            outcomes.push(outcome);
        }
        outcomes
    }

    fn request(&mut self, _node: &Node, request: &InboxRequest) -> Result<(), Unreadable> {
        let verb = format!("request:{request:?}")
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned();
        self.log.push(verb.clone());
        self.pass_time_before(&verb);
        if self.unreachable() {
            return Err(Unreadable("the node does not answer".to_owned()));
        }
        let mut store = self.store();
        push_request(&mut store, request).map_err(Unreadable)?;
        if matches!(request, InboxRequest::Begin) {
            if let Some(other) = self.faults.also_push_after_begin.take() {
                push_request(&mut store, &other).map_err(Unreadable)?;
            }
        }
        self.inbox_dirty = true;
        Ok(())
    }

    fn halt(&mut self, _reservation: &Reservation) -> Result<(), Refusal> {
        self.log.push("halt".to_owned());
        let state = self
            .node_row()
            .map_or(ExportState::None, |row| row.sections.export.state);
        self.halts.push(state);
        if state != ExportState::Exported && !self.unreachable() {
            return Err(Refusal::new(
                Step::ConfirmGone,
                Reason::HaltBeforeExport,
                "the export has not finished",
            ));
        }
        Ok(())
    }

    fn observe_platform(&mut self, reservation: &Reservation) -> Result<PlatformState, Unreadable> {
        if self.faults.platform_unreadable {
            return Err(Unreadable("inspect failed".to_owned()));
        }
        self.held
            .iter()
            .find(|held| held.reservation.id == reservation.id)
            .map(|held| held.platform)
            .ok_or_else(|| Unreadable("no such reservation".to_owned()))
    }

    fn observe_node(&mut self, _reservation: &Reservation) -> Result<NodeObservation, Unreadable> {
        if self.unreachable() {
            return Err(Unreadable("the node does not answer".to_owned()));
        }
        let store = self.store();
        let Some(row) = load::<NodeRow>(&store, ROW) else {
            return Err(Unreadable("no node row".to_owned()));
        };
        // A lease file that is there and does not parse is a thing to report, not a node that
        // does not answer: the row's last copy stands in for it, and the flag says so.
        let lease = load::<super::lease::Lease>(&store, LEASE);
        let lease_unreadable = lease.is_none() && store.inspect(LEASE) != Found::Missing;
        if lease.is_none() && !lease_unreadable {
            return Err(Unreadable("no lease".to_owned()));
        }
        let files_changed = lease.as_ref().is_none_or(|lease| {
            !row.files_digest.is_empty() && files_digest(&store, lease) != row.files_digest
        });
        let mut sections = row.sections.clone();
        if lease.is_some() {
            sections.lease = lease;
        }
        let rejected = store
            .list(REJECTED)
            .iter()
            .filter_map(|name| load::<Rejection>(&store, &format!("{REJECTED}/{name}")))
            .map(|rejection| rejection.reason)
            .collect();
        Ok(NodeObservation {
            sections,
            begun_at: row.begun_at,
            chain_head: row.chain_head.clone(),
            chain_links: row.chain_links.clone(),
            chain_broken: row.chain_broken,
            files_changed,
            lease_unreadable,
            reaper: row.reaper.clone(),
            swept: row.swept,
            refused: row.refused,
            last_outcome: row.last_outcome.clone(),
            rejected,
            contract_digest: super::nodefiles::digest(&[
                store.read(DECLARATION),
                store.read(MANIFEST),
            ]),
            next_fire: row.reaper.next_fire,
            node_now: self.node_clock.now(),
        })
    }

    fn session_goal(&mut self, _reservation: &Reservation) -> Option<String> {
        self.goal.clone()
    }

    fn channel_config(&self) -> ChannelConfig {
        self.config.clone()
    }

    fn journal_copies(
        &self,
        destination: &str,
        prefix: &str,
    ) -> Result<Vec<(String, String)>, Unreadable> {
        if destination != self.journal.destination() {
            return Err(Unreadable(format!(
                "no journal destination named {destination}"
            )));
        }
        if *self.journal.unreachable.borrow() {
            return Err(Unreadable(
                "the journal destination does not answer".to_owned(),
            ));
        }
        Ok(self.journal.read_prefix(prefix))
    }
}

impl FakeBackend {
    fn write_contract_locked(
        &mut self,
        store: &mut FsStore,
        contract: &Contract,
    ) -> Result<(), Refusal> {
        let step = Step::WriteContract;
        if self.crash_hit("write_contract", Point::Before) {
            return Err(Self::crashed(step, "write_contract", Point::Before));
        }
        if self.faults.node_write_fails {
            return Err(Refusal::new(
                step,
                Reason::NodeWriteFailed,
                "a contract file did not write",
            ));
        }
        let write =
            |store: &mut FsStore, rel: &str, value: &dyn erased::Save| -> Result<(), Refusal> {
                value
                    .save(store, rel)
                    .map_err(|error| Refusal::new(step, Reason::NodeWriteFailed, error))
            };
        self.incarnation = contract.declaration.incarnation.clone();
        write(store, DECLARATION, &contract.declaration)?;
        self.mid_point(step, "write_contract")?;
        write(store, MANIFEST, &contract.manifest)?;
        write(store, NODE_CREDENTIAL, &contract.credential)?;
        write(store, HARVEST_CREDENTIAL, &contract.harvest_credential)?;
        write(store, LEASE, &contract.lease)?;
        // Seed the node-local assignment store, then read it back: the declarations the spent
        // fingerprint covers and the manifest we check against must be one list.
        let setup = &contract.store;
        if self.faults.store_init_refused {
            return Err(Refusal::new(
                step,
                Reason::NodeWriteFailed,
                "store-init-refused: the outputs tree is not acceptable",
            ));
        }
        self.channel
            .init_store(
                setup.seed.clone(),
                setup.coordinator_lanes.clone(),
                &setup.cold_home,
            )
            .map_err(|error| {
                Refusal::new(
                    step,
                    Reason::NodeWriteFailed,
                    format!("store-init-refused: {error}"),
                )
            })?;
        let mut outputs = setup.outputs.clone();
        if self.faults.store_drops_output {
            outputs.pop();
        }
        self.channel
            .create_assignment(&setup.assignment_id, outputs)
            .map_err(|error| Refusal::new(step, Reason::NodeWriteFailed, error))?;
        if self.channel.read_assignment(&setup.assignment_id).as_ref() != Some(&setup.outputs) {
            return Err(Refusal::new(
                step,
                Reason::NodeWriteFailed,
                "store-declaration-mismatch",
            ));
        }
        let now = self.node_clock.now();
        let export = ExportSection::fresh(
            contract.declaration.actor.clone(),
            contract.declaration.journal.clone(),
        );
        let sections = NodeRow::empty_sections(
            contract.allocations.clone(),
            Some(contract.lease.clone()),
            export,
        );
        let mut row = NodeRow::fresh(now, sections);
        start_chain(&mut row, store, &contract.lease);
        write(store, ROW, &row)?;
        let read_back: Option<Declaration> = load(store, DECLARATION);
        if read_back.as_ref() != Some(&contract.declaration) {
            return Err(Refusal::new(
                step,
                Reason::NodeWriteFailed,
                "the declaration did not read back",
            ));
        }
        if self.crash_hit("write_contract", Point::After) {
            return Err(Self::crashed(step, "write_contract", Point::After));
        }
        Ok(())
    }

    fn live_row(&self, store: &FsStore, step: Step) -> Result<NodeRow, Refusal> {
        let row: NodeRow = load(store, ROW).ok_or_else(|| {
            Refusal::new(
                step,
                Reason::NodeWriteFailed,
                "no node row: the contract is not there",
            )
        })?;
        if row.swept {
            return Err(Refusal::new(step, Reason::NodeWriteFailed, "swept"));
        }
        if row.refused {
            return Err(Refusal::new(step, Reason::NodeWriteFailed, "refused"));
        }
        Ok(row)
    }

    fn create_slot_locked(
        &mut self,
        store: &mut FsStore,
        declaration: &Declaration,
    ) -> Result<NodeSlot, Refusal> {
        let step = Step::CreateSlot;
        if self.crash_hit("create_slot", Point::Before) {
            return Err(Self::crashed(step, "create_slot", Point::Before));
        }
        let mut row = self.live_row(store, step)?;
        let manifest: Manifest = load(store, MANIFEST).unwrap_or_default();
        for allocation in declaration
            .allocations
            .iter()
            .filter(|a| a.category != Category::Contract)
        {
            let path = allocation.path.clone().unwrap_or_default();
            if !manifest.entries.iter().any(|entry| entry.path == path) {
                return Err(Refusal::new(
                    step,
                    Reason::NodeWriteFailed,
                    format!("the manifest does not list {path} before its directory"),
                ));
            }
        }
        if self.faults.create_slot_fails {
            return Err(Refusal::new(
                step,
                Reason::NodeWriteFailed,
                "the slot did not create",
            ));
        }
        let host = self.host();
        let mut made = 0;
        for allocation in declaration
            .allocations
            .iter()
            .filter(|a| a.category != Category::Contract && !a.adopted)
        {
            host.write_file(
                &format!("{}/.keep", allocation.path.clone().unwrap_or_default()),
                16,
            );
            made += 1;
            if made == 1 {
                self.mid_point(step, "create_slot")?;
            }
        }
        let ledger_only = self.faults.pool_backed_bytes.is_none();
        for (inode, allocation) in (1_u64..).zip(row.sections.allocations.iter_mut()) {
            if allocation.category == Category::Contract {
                continue;
            }
            allocation.state = AllocState::Live;
            allocation.pool_id = Some("pool-0".to_owned());
            allocation.identity = Identity {
                inode: Some(inode),
                ..Identity::default()
            };
            allocation.limit_bytes = Some(allocation.face_bytes);
            allocation.backing = Backing {
                class: if ledger_only {
                    BackingClass::LedgerOnly
                } else {
                    BackingClass::Backed
                },
                image: None,
            };
        }
        row.sections.observation.node_revision += 1;
        row.sections.observation.node_reported_at = self.node_clock.now();
        save(store, ROW, &row)
            .map_err(|error| Refusal::new(step, Reason::NodeWriteFailed, error))?;
        if self.crash_hit("create_slot", Point::After) {
            return Err(Self::crashed(step, "create_slot", Point::After));
        }
        Ok(NodeSlot {
            root: declaration.checkout(),
        })
    }

    fn bind_locked(&mut self, store: &FsStore, slot: &NodeSlot) -> Result<Bound, Refusal> {
        let step = Step::Bind;
        if self.crash_hit("bind", Point::Before) {
            return Err(Self::crashed(step, "bind", Point::Before));
        }
        self.live_row(store, step)?;
        let declaration: Declaration = load(store, DECLARATION)
            .ok_or_else(|| Refusal::new(step, Reason::NodeWriteFailed, "no declaration"))?;
        Ok(Bound {
            cwd: if self.faults.bind_wrong_dir {
                "/home/other".to_owned()
            } else {
                slot.root.clone()
            },
            cgroup: format!("lane-{}", declaration.incarnation),
        })
    }
}

/// The fake host with durations: freezing the lane and deleting a root take time on the node's
/// clocks, so a test can spend the budgets the margin pays for.
struct TimedHost {
    wall: ManualClock,
    capture_wall_step: Secs,
    freeze_wall_step: Secs,
    inner: FakeHost,
    clocks: Vec<ManualClock>,
    freeze_takes: Secs,
    delete_takes: Secs,
    capture_takes: Secs,
    bundle_takes: Secs,
    verify_takes: Secs,
    delete_wall_step: Secs,
}

impl TimedHost {
    fn spend(&self, secs: Secs) {
        for clock in &self.clocks {
            clock.advance(secs);
        }
    }
}

impl TimedHost {
    /// A step that takes `takes` seconds of every clock, abandoned at `limit` (and recorded as
    /// killed) when it would take longer.
    fn run(&self, takes: Secs, limit: Secs) -> Result<(), String> {
        if takes > limit {
            self.spend(limit.max(0));
            self.inner.note_abandoned();
            Err(super::host::ABANDONED.to_owned())
        } else {
            self.spend(takes);
            Ok(())
        }
    }
}

impl NodeHost for TimedHost {
    fn boot_id(&self) -> String {
        self.inner.boot_id()
    }
    fn lane_pids(&self) -> std::collections::BTreeSet<u32> {
        self.inner.lane_pids()
    }
    fn freeze_lane(&mut self) -> Result<(), String> {
        self.spend(self.freeze_takes);
        self.inner.freeze_lane()
    }
    fn freeze_lane_within(&mut self, limit: Secs) -> Result<(), String> {
        self.wall.advance(self.freeze_wall_step);
        self.run(self.freeze_takes, limit)?;
        self.inner.freeze_lane()
    }
    fn kill_lane(&mut self) -> Result<(), String> {
        self.inner.kill_lane()
    }
    fn holders(&self, root: &str) -> std::collections::BTreeSet<u32> {
        self.inner.holders(root)
    }
    fn measure(&self, path: &str) -> Result<u64, String> {
        self.inner.measure(path)
    }
    fn measure_within(&self, path: &str, limit: Secs) -> Result<u64, String> {
        self.run(self.verify_takes, limit)?;
        self.inner.measure(path)
    }
    fn remove_tree(&mut self, path: &str) -> Result<(), String> {
        self.spend(self.delete_takes);
        self.inner.remove_tree(path)
    }
    fn remove_tree_within(&mut self, path: &str, limit: Secs) -> Result<(), String> {
        self.wall.advance(self.delete_wall_step);
        self.run(self.delete_takes, limit)?;
        self.inner.remove_tree(path)
    }
    fn kill_call_scope(&mut self) {
        self.inner.kill_call_scope();
    }
    fn file_exists(&self, node_path: &str) -> bool {
        self.inner.file_exists(node_path)
    }
    fn write_text(&mut self, node_path: &str, text: &str) -> Result<(), String> {
        self.inner.write_text(node_path, text)
    }
    fn remove_file(&mut self, node_path: &str) -> Result<(), String> {
        self.inner.remove_file(node_path)
    }
    fn lane_commit(&self, checkout: &str) -> String {
        self.inner.lane_commit(checkout)
    }
    fn git_facts(&self, checkout: &str) -> Option<GitFacts> {
        self.inner.git_facts(checkout)
    }
    fn evidence(
        &self,
        checkout: &str,
        incarnation_root: &str,
        outputs: &[super::channel::DeclaredOutput],
        bundle_rel: &str,
    ) -> String {
        self.inner
            .evidence(checkout, incarnation_root, outputs, bundle_rel)
    }
    fn build_bundle(
        &mut self,
        checkout: &str,
        bundle_abs: &str,
        evidence: &str,
    ) -> Result<(), String> {
        self.inner.build_bundle(checkout, bundle_abs, evidence)
    }
    fn build_bundle_within(
        &mut self,
        checkout: &str,
        bundle_abs: &str,
        evidence: &str,
        limit: Secs,
    ) -> Result<(), String> {
        self.run(self.bundle_takes, limit)?;
        self.inner.build_bundle(checkout, bundle_abs, evidence)
    }
    fn read_outputs(
        &self,
        incarnation_root: &str,
        outputs: &[super::channel::DeclaredOutput],
    ) -> Vec<(String, Option<super::channel::FileFacts>)> {
        self.inner.read_outputs(incarnation_root, outputs)
    }
    fn read_outputs_within(
        &self,
        incarnation_root: &str,
        outputs: &[super::channel::DeclaredOutput],
        limit: Secs,
    ) -> Result<Vec<(String, Option<super::channel::FileFacts>)>, String> {
        self.wall.advance(self.capture_wall_step);
        self.run(self.capture_takes, limit)?;
        self.inner.note_capture();
        Ok(self.inner.read_outputs(incarnation_root, outputs))
    }
}

/// A tiny object-safe wrapper so the contract writer can name one closure for every file type.
mod erased {
    use super::{save, NodeStore};
    use serde::Serialize;

    pub(super) trait Save {
        fn save(&self, store: &mut dyn NodeStore, rel: &str) -> Result<(), String>;
    }

    impl<T: Serialize> Save for T {
        fn save(&self, store: &mut dyn NodeStore, rel: &str) -> Result<(), String> {
            save(store, rel, self)
        }
    }
}
