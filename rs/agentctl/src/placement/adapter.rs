//! The adapter: establish, stop and the census pass over a [`Backend`] (design sections 6, 8, 9).
//!
//! Every refusal the adapter makes itself is guarded by one named [`Check`], so a test build can
//! disable exactly one and a meta-test can prove each scenario fails for the reason it names.
//! What a backend does that the adapter can only handle is a fault, programmed in the fake.

use super::backend::StoreSetup;
use super::backend::{
    Backend, Capabilities, CheckoutFacts, Contract, ContractPool, DeliveryPlan, EgressPlan, Fence,
    Input, InputKind, InputOutcome, Node, PlacementRequest, Reservation, ReserveRequest,
};
use super::census::{
    AllocState, Allocation, Backing, BackingClass, Category, ChannelHolds, DiskState, Establish,
    ExportState, Identity, Measured, MergeRefused, NodeFlags, Reachable, ReconSource,
    Reconciliation, RescueState, ReservationState, Row, TeardownPhase,
};
use super::channel::{ChannelConfig, ColdHome};
use super::export::Journal;
use super::geometry;
use super::lease::{ExpiryKind, Lease};
use super::nodefiles::{
    contract_digest_of, Credential, Declaration, HarvestCredential, InboxRequest, Manifest,
    ManifestEntry,
};
use super::policy::PlacementPolicy;
use super::reconcile::reconcile;
use super::store::{FsStore, NodeStore};
use super::types::{Reason, Refusal, Secs, Step};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Every refusal the adapter makes itself, each behind one switch.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Check {
    /// The backend reports an expiry at all.
    ExpiryReported,
    /// The expiry is a guarantee, or policy allows a haircut.
    ExpiryGuaranteed,
    /// The lane fence is a cgroup.
    Fence,
    /// A narrow node credential can be minted.
    NodeCredential,
    /// The contract has a bounded pool.
    ContractHeadroom,
    /// The node scheduler survives a reboot.
    ReaperPersistent,
    /// A public repository has an egress the policy accepts.
    PublicRepoEgress,
    /// The grant leaves useful lane time after the margin.
    LeaseLength,
    /// The node runs the pinned build.
    BuildPin,
    /// The adopted checkout is the one the plan named, clean and at its base.
    CheckoutIdentity,
    /// The adopted checkout fits the slot allocation.
    CheckoutFits,
    /// The timer's period is at most one poll interval.
    ReaperPeriod,
    /// The request fits what the node's pool can prove it backs.
    NodeAdmission,
    /// The harness's working directory is the slot root.
    BoundDirectory,
    /// The reaper acknowledged `begin` before any input.
    BeginAck,
    /// The pinned outputs channel has the operation listing.
    OutputsListing,
    /// Exported objects land off the node under this backend's actual configuration.
    OutputsDestination,
    /// A separate create-only harvest credential can be minted.
    JournalHarvest,
    /// The declaration's static shape and geometry are valid.
    DeclarationShape,
    /// The policy's own numbers are consistent.
    PolicyValid,
}

impl Check {
    /// Every check, for the meta-test.
    pub(crate) const ALL: [Check; 20] = [
        Check::ExpiryReported,
        Check::ExpiryGuaranteed,
        Check::Fence,
        Check::NodeCredential,
        Check::ContractHeadroom,
        Check::ReaperPersistent,
        Check::PublicRepoEgress,
        Check::LeaseLength,
        Check::BuildPin,
        Check::CheckoutIdentity,
        Check::CheckoutFits,
        Check::ReaperPeriod,
        Check::NodeAdmission,
        Check::BoundDirectory,
        Check::BeginAck,
        Check::OutputsListing,
        Check::OutputsDestination,
        Check::JournalHarvest,
        Check::DeclarationShape,
        Check::PolicyValid,
    ];
}

/// Which checks are on. A test build may turn exactly one off.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Checks {
    disabled: Option<Check>,
}

impl Checks {
    /// Every check on.
    pub(crate) fn all() -> Self {
        Self::default()
    }

    /// Every check on but one.
    pub(crate) fn without(check: Check) -> Self {
        Self {
            disabled: Some(check),
        }
    }

    fn on(&self, check: Check) -> bool {
        self.disabled != Some(check)
    }
}

/// The coordinator's census rows, one file each under a directory of their own.
#[derive(Clone, Debug)]
pub(crate) struct RowStore {
    dir: PathBuf,
    /// Writes go through the same store the node's files do, so a row is forced to disk (file,
    /// name, directory) before a write returns, and a failure is an error.
    store: FsStore,
    /// Make every write fail, as a full or read-only disk would.
    pub(crate) fail_writes: bool,
    /// Let this many more writes succeed, then fail every one after.
    pub(crate) writes_left: std::cell::Cell<Option<u32>>,
}

/// Every row the store holds, and the files that are rows no longer: a row that does not parse
/// is never dropped from the census without being named.
#[derive(Clone, Debug, Default)]
pub(crate) struct CensusRows {
    /// The rows that parse, by incarnation.
    pub(crate) rows: Vec<Row>,
    /// The incarnations whose file does not parse, with why.
    pub(crate) unreadable: Vec<(String, String)>,
}

impl CensusRows {
    /// The disk bytes the census counts at `now`, over every row: an answer only when every row
    /// file parsed. A row that does not parse holds bytes nobody can name, so a sum over the rows
    /// that happen to read would be a number that looks complete and is not; the answer is the
    /// names of the rows that could not be read instead.
    pub(crate) fn disk_occupancy(
        &self,
        now: Secs,
        policy: &PlacementPolicy,
    ) -> Result<u64, Vec<String>> {
        if !self.unreadable.is_empty() {
            return Err(self
                .unreadable
                .iter()
                .map(|(name, _)| name.clone())
                .collect());
        }
        Ok(self
            .rows
            .iter()
            .map(|row| row.disk_occupancy(now, policy))
            .sum())
    }
}

impl RowStore {
    /// Rows under `dir/rows`, forced to disk on every write.
    pub(crate) fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into().join("rows");
        Self {
            store: FsStore::new(&dir),
            dir,
            fail_writes: false,
            writes_left: std::cell::Cell::new(None),
        }
    }

    /// The same store with the fsync calls off, recording the order instead: for the fake.
    pub(crate) fn without_sync(mut self) -> Self {
        self.store = self.store.without_sync();
        self
    }

    /// The same store making its durability calls through `fsync`.
    pub(crate) fn with_fsync(mut self, fsync: std::sync::Arc<dyn super::store::Fsync>) -> Self {
        self.store = self.store.with_fsync(fsync);
        self
    }

    /// What this store did to make its writes durable.
    pub(crate) fn sync_log(&self) -> super::store::SyncLog {
        self.store.sync_log()
    }

    fn path(&self, incarnation: &str) -> PathBuf {
        self.dir.join(format!("{incarnation}.json"))
    }

    /// Write a row, durably.
    pub(crate) fn write(&self, row: &Row) -> Result<(), String> {
        if self.fail_writes {
            return Err("the row store does not write".to_owned());
        }
        if let Some(left) = self.writes_left.get() {
            if left == 0 {
                return Err("the row store stopped writing".to_owned());
            }
            self.writes_left.set(Some(left - 1));
        }
        let mut store = self.store.clone();
        store.write(&format!("{}.json", row.incarnation), &row.to_json())
    }

    /// Load a row, fail-closed.
    pub(crate) fn load(&self, incarnation: &str) -> Option<Row> {
        Row::from_json(&fs::read_to_string(self.path(incarnation)).ok()?).ok()
    }

    /// Every row, by incarnation, and the files that failed to parse.
    pub(crate) fn census(&self) -> CensusRows {
        let mut census = CensusRows::default();
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            match fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| Row::from_json(&text))
            {
                Ok(row) => census.rows.push(row),
                Err(error) => census.unreadable.push((name, error)),
            }
        }
        census
            .rows
            .sort_by(|a, b| a.incarnation.cmp(&b.incarnation));
        census.unreadable.sort();
        census
    }

    /// Every row that parses, by incarnation.
    pub(crate) fn all(&self) -> Vec<Row> {
        self.census().rows
    }
}

/// What a successful establish hands back.
#[derive(Clone, Debug)]
pub(crate) struct Established {
    /// The row as last written.
    pub(crate) row: Row,
    /// The reservation.
    pub(crate) reservation: Reservation,
    /// The proven node.
    pub(crate) node: Node,
    /// One outcome per delivered input, in order.
    pub(crate) outcomes: Vec<InputOutcome>,
}

/// What `stop` reports. None of these claims the machine was released.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StopOutcome {
    /// The node finished: the declared outputs are exported and the lane roots verified deleted.
    /// The reservation is still the platform's to release.
    TornDown {
        /// The export outcome.
        export: ExportState,
        /// The rescue outcome; null when never judged.
        rescue: Option<RescueState>,
    },
    /// The node is working on it; its phase is showing.
    TeardownRequested {
        /// Where it is.
        phase: TeardownPhase,
    },
    /// The node stopped short for a named reason.
    Blocked {
        /// The node's typed outcome (`escaped_writer`, `export_incomplete`, `delete_unverified`).
        outcome: String,
    },
    /// The request could not be delivered: the node's timer acts at `E` on its own.
    NodeUnreachable,
    /// The incarnation is already a tombstone.
    NothingToStop,
}

/// A coordinator's handle on one placed lane.
#[derive(Clone, Debug)]
struct Live {
    reservation: Reservation,
    node: Node,
}

/// The adapter over a backend.
pub(crate) struct Placement<B: Backend> {
    /// The backend.
    pub(crate) backend: B,
    /// The numbers.
    pub(crate) policy: PlacementPolicy,
    /// The coordinator's census rows.
    pub(crate) rows: RowStore,
    /// Which checks are on.
    pub(crate) checks: Checks,
    lives: BTreeMap<String, Live>,
}

fn path_for(incarnation: &str, name: &str) -> String {
    format!("/lane/{incarnation}/{name}")
}

/// The incarnation root of an envspec's checkout: the directory that holds it. The outputs
/// allocation is its sibling.
pub(crate) fn incarnation_root_of(checkout_root: &str) -> String {
    checkout_root
        .rsplit_once('/')
        .map_or_else(|| "/".to_owned(), |(parent, _)| parent.to_owned())
}

/// Every allocation's path, decided from the request alone so preflight can judge the geometry
/// before anything exists.
fn plan_paths(request: &PlacementRequest, policy: &PlacementPolicy) -> Vec<(Category, String)> {
    let checkout = policy
        .envspecs
        .get(&request.envspec)
        .map_or_else(String::new, |spec| spec.checkout_root.clone());
    let root = incarnation_root_of(&checkout);
    let inc = &request.incarnation;
    let mut paths = vec![
        (Category::Slot, checkout),
        (Category::Outputs, format!("{root}/outputs")),
        (Category::State, path_for(inc, "state")),
        (Category::Cache, path_for(inc, "cache")),
        (Category::Contract, format!("/contract/{inc}")),
    ];
    if request.eden_bytes > 0 {
        paths.push((Category::Eden, path_for(inc, "eden")));
    }
    // What the request fixes itself wins over the layout: it is the declaration's own geometry.
    for (category, path) in &request.path_overrides {
        match paths.iter_mut().find(|(known, _)| known == category) {
            Some(planned) => planned.1 = path.clone(),
            None => paths.push((*category, path.clone())),
        }
    }
    paths.extend(
        request
            .extra_paths
            .iter()
            .map(|(category, path, _)| (*category, path.clone())),
    );
    paths
}

impl<B: Backend> Placement<B> {
    /// An adapter writing rows under `dir`.
    pub(crate) fn new(backend: B, policy: PlacementPolicy, dir: impl Into<PathBuf>) -> Self {
        Self {
            backend,
            policy,
            rows: RowStore::new(dir).without_sync(),
            checks: Checks::all(),
            lives: BTreeMap::new(),
        }
    }

    // ---- preflight ----

    pub(crate) fn preflight(
        &self,
        caps: &Capabilities,
        request: &PlacementRequest,
        config: &ChannelConfig,
    ) -> Result<(), Refusal> {
        let step = Step::Preflight;
        let refuse = |reason, detail: &str| Err(Refusal::new(step, reason, detail));
        if !super::census::ESTABLISHABLE_KINDS.contains(&request.owner.kind.as_str()) {
            return refuse(
                Reason::DeclarationInvalid,
                "the owner kind is not one a request may establish",
            );
        }
        if self.checks.on(Check::PublicRepoEgress)
            && request.public_repo
            && request.egress == EgressPlan::NoRoute
        {
            return refuse(
                Reason::PublicRepoNoEgress,
                "a public repository with no egress the policy accepts",
            );
        }
        match caps.expiry {
            ExpiryKind::Unreported if self.checks.on(Check::ExpiryReported) => {
                return refuse(
                    Reason::PlatformExpiryUnreported,
                    "the backend reports no expiry",
                );
            }
            ExpiryKind::NotLaterThan
                if self.checks.on(Check::ExpiryGuaranteed) && self.policy.haircut.is_none() =>
            {
                return refuse(
                    Reason::PlatformExpiryNotGuaranteed,
                    "only a not-later-than ceiling is reported and policy allows no haircut",
                );
            }
            _ => {}
        }
        if self.checks.on(Check::Fence) && caps.fence != Fence::Cgroup {
            return refuse(Reason::NoFence, "the lane fence is not a cgroup");
        }
        if self.checks.on(Check::NodeCredential) && !caps.node_credential {
            return refuse(
                Reason::NoNodeCredential,
                "no narrow per-incarnation credential can be minted",
            );
        }
        if self.checks.on(Check::ContractHeadroom) && caps.contract_pool != ContractPool::Bounded {
            return refuse(
                Reason::NoContractHeadroom,
                "no bounded pool for the contract allocation",
            );
        }
        if self.checks.on(Check::ReaperPersistent) && !caps.reaper_survives_reboot {
            return refuse(
                Reason::ReaperNotPersistent,
                "the node scheduler does not survive a reboot",
            );
        }
        if self.checks.on(Check::OutputsListing) && !caps.outputs_listing {
            return refuse(
                Reason::OutputsListingMissing,
                "the pinned outputs channel has no operation listing",
            );
        }
        // Both the capability and a Manifold cold home with a client are required: either one
        // failing keeps the exported objects on the node.
        let manifold_home = matches!(config.cold_home, ColdHome::Manifold { .. });
        if self.checks.on(Check::OutputsDestination)
            && !(caps.outputs_destination_off_node && manifold_home && config.manifold_client)
        {
            return refuse(
                Reason::OutputsDestinationOnNode,
                "exported objects would stay on the node under this configuration",
            );
        }
        if self.checks.on(Check::JournalHarvest) && !caps.journal_harvest {
            return refuse(
                Reason::JournalHarvestMissing,
                "no create-only harvest credential scoped to the journal prefix can be minted",
            );
        }
        if self.checks.on(Check::PolicyValid) {
            if let Err(detail) = self.policy.validate(config) {
                return refuse(Reason::PolicyInvalid, &detail);
            }
        }
        if self.checks.on(Check::DeclarationShape) {
            let paths = plan_paths(request, &self.policy);
            let checkout = paths[0].1.clone();
            if let Err(detail) = geometry::check(
                &incarnation_root_of(&checkout),
                &paths,
                &request.outputs,
                &request.handoff,
                &request.actor,
            ) {
                return refuse(Reason::DeclarationInvalid, &detail);
            }
        }
        Ok(())
    }

    // ---- row helpers ----

    fn save(&self, row: &Row) {
        let _ = self.rows.write(row);
    }

    /// A refusal once the timer is armed: ask the reaper to abandon the slot, which is its work
    /// to do. A coordinator that died at a crash point does nothing at all.
    fn unwind(&mut self, node: &Node, row: &mut Row, refusal: Refusal) -> Refusal {
        if refusal.reason != Reason::Crashed {
            let _ = self.backend.request(node, &InboxRequest::Refuse);
        }
        self.refuse_held(row, refusal)
    }

    /// A refusal after the backend created something: the row stays, held, with the reason.
    fn refuse_held(&mut self, row: &mut Row, refusal: Refusal) -> Refusal {
        if refusal.reason != Reason::Crashed {
            row.establish = Establish::Refused;
            self.save(row);
        }
        refusal
    }

    // ---- establish ----

    /// Establish one lane, stopping at the first refusal.
    pub(crate) fn establish(&mut self, request: &PlacementRequest) -> Result<Established, Refusal> {
        let caps = self.backend.capabilities();
        let config = self.backend.channel_config();
        self.preflight(&caps, request, &config)?;
        let now = self.backend.now();
        // The harvest address is pinned here, before any reservation exists: the bucket of the
        // channel's cold home and a prefix that is unique to the incarnation.
        let journal = Journal {
            destination: match &config.cold_home {
                ColdHome::Manifold { bucket, .. } => bucket.clone(),
                ColdHome::Local { cold_root } => cold_root.clone(),
            },
            prefix: format!("{}{}/", self.policy.journal_prefix, request.incarnation),
            config_digest: config.digest(),
        };

        // Intent: durable before the backend is called.
        let mut requested = vec![
            (Category::Slot, request.slot_bytes),
            (Category::State, request.state_bytes),
            (Category::Cache, request.cache_bytes),
            (Category::Outputs, request.outputs_bytes),
            (Category::Contract, self.policy.contract_headroom_bytes),
        ];
        if request.eden_bytes > 0 {
            requested.push((Category::Eden, request.eden_bytes));
        }
        // What the request states beside the planned layout is asked for, and so charged, too.
        for (category, _, bytes) in &request.extra_paths {
            requested.push((*category, *bytes));
        }
        let mut row = Row::intent(
            &request.incarnation,
            request.owner.clone(),
            "fake",
            &requested,
            &self.policy,
            now,
            super::export::ExportSection::fresh(request.actor.clone(), journal),
        );
        self.rows
            .write(&row)
            .map_err(|error| Refusal::new(Step::Intent, Reason::RowWriteFailed, error))?;

        // Reserve.
        let reservation = match self.backend.reserve(&ReserveRequest {
            incarnation: request.incarnation.clone(),
            envspec: request.envspec.clone(),
            workspace: self
                .policy
                .envspecs
                .get(&request.envspec)
                .map_or_else(String::new, |s| s.checkout_root.clone()),
            prompt: None,
            operation_id: row.establish_op_id.clone(),
        }) {
            Ok(reservation) => reservation,
            Err(refusal) => {
                return Err(self.reserve_failed(&mut row, &request.incarnation, refusal))
            }
        };
        row.reservation = ReservationState::Held;
        row.reservation_id = Some(reservation.id.clone());
        row.session_id = Some(reservation.session_id.clone());
        row.establish = Establish::Reserved;
        self.save(&row);
        let lease = {
            let relaxed = PlacementPolicy {
                min_useful: 0,
                ..self.policy.clone()
            };
            let policy = if self.checks.on(Check::LeaseLength) {
                &self.policy
            } else {
                &relaxed
            };
            match Lease::grant(
                self.backend.now(),
                policy,
                &reservation.expiry,
                &row.incarnation,
            ) {
                Ok(lease) => lease,
                Err(reason) => {
                    let detail = format!(
                        "expiry {:?}, margin {} s, lane lease {} s, minimum useful {} s",
                        reservation.expiry,
                        self.policy.margin(),
                        self.policy.lane_lease,
                        self.policy.min_useful
                    );
                    return Err(
                        self.refuse_held(&mut row, Refusal::new(Step::Reserve, reason, detail))
                    );
                }
            }
        };

        // Ready.
        let node = match self.backend.ready(&reservation) {
            Ok(node) => node,
            Err(refusal) => return Err(self.refuse_held(&mut row, refusal)),
        };
        row.machine_id = Some(node.id.clone());
        row.establish = Establish::Ready;
        row.node = Reachable::Yes;
        row.machine.boot_id = Some(node.boot_id.clone());
        row.machine.clock_offset = node.clock_offset;
        self.save(&row);
        let live = Live {
            reservation: reservation.clone(),
            node: node.clone(),
        };
        self.lives.insert(request.incarnation.clone(), live);

        // PinBuild.
        match self.backend.pin_build(&node, &request.pin) {
            Ok(reported) => {
                if self.checks.on(Check::BuildPin) && reported != request.pin.build_id {
                    let refusal = Refusal::new(
                        Step::PinBuild,
                        Reason::BuildMismatch,
                        format!("expected {}, node runs {reported}", request.pin.build_id),
                    );
                    return Err(self.refuse_held(&mut row, refusal));
                }
            }
            Err(refusal) => return Err(self.refuse_held(&mut row, refusal)),
        }

        // Probe.
        let facts = match self.backend.probe(&node, &request.egress) {
            Ok(facts) => facts,
            Err(refusal) => return Err(self.refuse_held(&mut row, refusal)),
        };
        self.record_checkout(&mut row, &facts);
        row.plans = super::census::Plans {
            egress: Some(request.egress.clone()),
            build_pin: request.pin.build_id.clone(),
            base_commit: facts.base.clone(),
            dirty: !facts.clean,
        };
        row.contract_boundary = Some(self.backend.capabilities().contract_boundary);
        self.save(&row);
        if let Some(refusal) = self.judge_checkout(request, &facts) {
            return Err(self.refuse_held(&mut row, refusal));
        }

        // WriteContract.
        let (contract, declaration) = self.build_contract(request, &facts, &lease, &node, &mut row);
        self.save(&row);
        if let Err(refusal) = self.backend.write_contract(&node, &contract) {
            return Err(self.refuse_held(&mut row, refusal));
        }
        // The anchor starts at the first head of the chain the node holds for the contract just
        // written, before the lane has run anything.
        if let Ok(observation) = self.backend.observe_node(&reservation) {
            if let Some(first) = observation.chain_links.first() {
                row.contract_chain_anchor.clone_from(first);
            }
            row.contract_hash_chain = observation.chain_links;
        }

        // StartReaper. The coordinator first records that arming began: a crash between the verb
        // taking effect and the row learning of it must still read as "may have armed". A failed
        // write refuses without calling the verb, since calling it anyway is the crash window
        // the field exists to close.
        row.arming_started = true;
        if let Err(error) = self.rows.write(&row) {
            row.arming_started = false;
            let refusal = Refusal::new(Step::StartReaper, Reason::RowWriteFailed, error);
            return Err(self.refuse_held(&mut row, refusal));
        }
        let armed = match self.backend.start_reaper(&node) {
            Ok(armed) => armed,
            Err(refusal) => return Err(self.refuse_held(&mut row, refusal)),
        };
        if self.checks.on(Check::ReaperPeriod) && armed.period > self.policy.poll_interval {
            let refusal = Refusal::new(
                Step::StartReaper,
                Reason::ReaperAbsent,
                format!(
                    "the timer's period is {} s, over the poll interval {} s",
                    armed.period, self.policy.poll_interval
                ),
            );
            return Err(self.refuse_held(&mut row, refusal));
        }
        row.establish = Establish::Armed;
        self.save(&row);

        // CreateSlot.
        if let Some(refusal) = self.judge_admission(request, &node) {
            return Err(self.unwind(&node, &mut row, refusal));
        }
        let slot = match self.backend.create_slot(&node, &declaration) {
            Ok(slot) => slot,
            Err(refusal) => {
                return Err(self.unwind(&node, &mut row, refusal));
            }
        };
        row.establish = Establish::Slotted;
        self.save(&row);

        // Bind.
        let bound = match self.backend.bind(&node, &slot, &reservation) {
            Ok(bound) => bound,
            Err(refusal) => {
                return Err(self.unwind(&node, &mut row, refusal));
            }
        };
        if self.checks.on(Check::BoundDirectory) && bound.cwd != slot.root {
            let refusal = Refusal::new(
                Step::Bind,
                Reason::NotBound,
                format!(
                    "the harness runs in {}, not the slot root {}",
                    bound.cwd, slot.root
                ),
            );
            return Err(self.unwind(&node, &mut row, refusal));
        }
        row.bound = Some(super::census::BoundFact {
            cwd: bound.cwd.clone(),
            cgroup: bound.cgroup.clone(),
        });
        self.save(&row);

        // DeliverBrief: begin first, then the plan.
        if let Err(refusal) = self.begin(&reservation, &node) {
            return Err(self.refuse_held(&mut row, refusal));
        }
        let plan = Self::plan(request);
        // The plan is the coordinator's to record, and it is recorded before an input is sent.
        row.deliveries = plan
            .inputs
            .iter()
            .map(|input| super::census::PlannedInput {
                key: input.key.clone(),
                kind: format!("{:?}", input.kind),
                journaled: input.journaled,
            })
            .collect();
        self.save(&row);
        let outcomes = self.deliver(&reservation, &plan);
        if outcomes.first() != Some(&InputOutcome::Landed) {
            // Not an unwind: the contract stands and the lease runs.
            self.save(&row);
            return Err(Refusal::new(
                Step::DeliverBrief,
                Reason::DeliveryFailed,
                format!("the primary input did not land: {outcomes:?}"),
            ));
        }
        row.delivered_at = Some(self.backend.now());
        row.establish = Establish::Live;
        self.save(&row);
        Ok(Established {
            row,
            reservation,
            node,
            outcomes,
        })
    }

    fn reserve_failed(&mut self, row: &mut Row, incarnation: &str, refusal: Refusal) -> Refusal {
        match refusal.reason {
            Reason::Crashed => refusal,
            Reason::IdentityDenied | Reason::OverCap => {
                // The backend answered that nothing was created: tombstone the row.
                row.tombstoned_at = Some(self.backend.now());
                row.establish = Establish::Refused;
                self.save(row);
                refusal
            }
            _ => {
                // Ambiguous: a session may exist. Never retry blind; look it up by title.
                row.reservation = ReservationState::Unknown;
                row.doubt_since = Some(self.backend.now());
                if let Ok(found) = self.backend.find_by_title(incarnation) {
                    if let Some(reservation) = found.into_iter().next() {
                        row.reservation = ReservationState::Held;
                        row.doubt_since = None;
                        row.reservation_id = Some(reservation.id);
                        row.session_id = Some(reservation.session_id);
                    }
                }
                row.establish = Establish::Refused;
                self.save(row);
                refusal
            }
        }
    }

    fn record_checkout(&self, row: &mut Row, facts: &CheckoutFacts) {
        if let Some(slot) = row
            .allocations
            .iter_mut()
            .find(|a| a.category == Category::Slot)
        {
            slot.adopted = true;
            slot.path = Some(facts.root.clone());
            slot.referenced = Measured::Bytes(facts.bytes);
            slot.last_known_referenced = Some(facts.bytes);
        }
    }

    fn judge_checkout(&self, request: &PlacementRequest, facts: &CheckoutFacts) -> Option<Refusal> {
        if self.checks.on(Check::CheckoutIdentity) {
            let spec = self.policy.envspecs.get(&request.envspec);
            // The adopted checkout is the one the declaration will name as the slot: the spec's,
            // and the planned slot path, which a request may state for itself.
            let planned_slot = plan_paths(request, &self.policy)
                .into_iter()
                .find(|(category, _)| *category == Category::Slot)
                .map(|(_, path)| path);
            let right = spec.is_some_and(|spec| {
                spec.repo == facts.repo
                    && spec.base == facts.base
                    && spec.checkout_root == facts.root
                    && planned_slot.as_deref() == Some(facts.root.as_str())
            });
            if !right || !facts.clean {
                return Some(Refusal::new(
                    Step::Probe,
                    Reason::EgressPlanWrong,
                    format!(
                        "the checkout is {}@{} (clean: {}), not the plan's",
                        facts.repo, facts.base, facts.clean
                    ),
                ));
            }
        }
        if self.checks.on(Check::CheckoutFits) && facts.bytes > request.slot_bytes {
            return Some(Refusal::new(
                Step::Probe,
                Reason::ReservationBudgetExceeded,
                format!(
                    "the adopted checkout is {} B and the slot allocation requests {} B",
                    facts.bytes, request.slot_bytes
                ),
            ));
        }
        None
    }

    fn judge_admission(&self, request: &PlacementRequest, node: &Node) -> Option<Refusal> {
        if !self.checks.on(Check::NodeAdmission) {
            return None;
        }
        // What the request states beside the planned layout is charged here too: an extra cache
        // larger than the node has free must not establish because only the planned ones fit.
        let extras: u64 = request.extra_paths.iter().map(|(_, _, bytes)| *bytes).sum();
        let needed = request.state_bytes + request.cache_bytes + request.outputs_bytes + extras;
        if node.free_bytes < needed {
            return Some(Refusal::new(
                Step::CreateSlot,
                Reason::ReservationBudgetExceeded,
                format!(
                    "the lane needs {needed} B and the node reports {} B free",
                    node.free_bytes
                ),
            ));
        }
        match node.pool_backed_bytes {
            Some(backed) if needed > backed => Some(Refusal::new(
                Step::CreateSlot,
                Reason::ReservationBudgetExceeded,
                format!("the lane needs {needed} B and the node can back {backed} B"),
            )),
            _ => None,
        }
    }

    /// An allocation at its path on the node: the slot adopted and live, the contract live, the
    /// rest ledger-only with no identity yet.
    fn place(mut allocation: Allocation, path: String) -> Allocation {
        allocation.path = Some(path);
        match allocation.category {
            Category::Slot => {
                allocation.adopted = true;
                allocation.state = AllocState::Live;
            }
            category => {
                if category == Category::Contract {
                    allocation.state = AllocState::Live;
                }
                allocation.backing = Backing {
                    class: BackingClass::LedgerOnly,
                    image: None,
                };
                allocation.identity = Identity::default();
            }
        }
        allocation
    }

    fn build_contract(
        &self,
        request: &PlacementRequest,
        facts: &CheckoutFacts,
        lease: &Lease,
        node: &Node,
        row: &mut Row,
    ) -> (Contract, Declaration) {
        let inc = &request.incarnation;
        let node_lease = lease.shift(node.clock_offset);
        // The declaration is built from the plan preflight judged, path by path: one allocation
        // for every planned path, so a second cache or an eden the request stated is a lane
        // root the manifest lists and the delete reaches, and the incarnation root is the one
        // the planned slot and outputs share. The adopted checkout is at the planned slot,
        // which `judge_checkout` has already required.
        let planned = plan_paths(request, &self.policy);
        let mut unused: Vec<(Category, String)> = planned.clone();
        let mut allocations: Vec<Allocation> = Vec::new();
        // The row's own allocations keep their order and take the planned path of their
        // category; a planned path no allocation took (a second cache, say) becomes one.
        let mut holders = row.allocations.clone();
        for allocation in holders.drain(..) {
            let at = unused
                .iter()
                .position(|(category, _)| *category == allocation.category);
            let path = match at {
                Some(at) => unused.remove(at).1,
                // An allocation no path was planned for keeps a path of its own, so it is still
                // a lane root and never silently dropped.
                None => path_for(inc, "other"),
            };
            allocations.push(Self::place(allocation, path));
        }
        for (category, path) in unused {
            allocations.push(Self::place(Allocation::at_intent(category, 0), path));
        }
        let planned_slot = planned
            .iter()
            .find(|(category, _)| *category == Category::Slot)
            .map(|(_, path)| path.clone())
            .unwrap_or_else(|| facts.root.clone());
        let manifest = Manifest {
            entries: allocations
                .iter()
                .filter(|a| a.category != Category::Contract)
                .map(|a| ManifestEntry {
                    path: a.path.clone().unwrap_or_default(),
                    adopted: a.adopted,
                    identity: a.identity.clone(),
                })
                .collect(),
        };
        let declaration = Declaration {
            incarnation: inc.clone(),
            owner: request.owner.clone(),
            purpose: row.purpose.clone(),
            git_identity: "lane-bot <lane-bot@example.invalid>".to_owned(),
            assignment_id: request.assignment_id.clone(),
            owner_record: request.owner_record.clone(),
            incarnation_root: incarnation_root_of(&planned_slot),
            actor: request.actor.clone(),
            handoff: request.handoff.clone(),
            outputs: request.outputs.clone(),
            journal: row.export.journal.clone(),
            policy: self.policy.clone(),
            allocations: allocations.clone(),
        };
        // Both credentials outlive the horizon: the reaper keeps retrying an export after it and
        // a harvest after `torn-down`.
        let expires = node_lease
            .not_later_than
            .unwrap_or(node_lease.guaranteed_until + self.policy.doubt_budget);
        let config = self.backend.channel_config();
        let credential = Credential {
            incarnation: inc.clone(),
            assignment_id: request.assignment_id.clone(),
            slot_root: declaration.incarnation_root.clone(),
            object_prefix: super::channel::object_prefix_of(&config.cold_home),
            expires,
        };
        let harvest_credential = HarvestCredential {
            incarnation: inc.clone(),
            expires,
            destination: row.export.journal.destination.clone(),
            prefix: row.export.journal.prefix.clone(),
        };
        let store = StoreSetup {
            seed: self.policy.store_seed.clone(),
            coordinator_lanes: vec![(request.actor.registry.clone(), request.actor.lane.clone())],
            cold_home: config.cold_home,
            assignment_id: request.assignment_id.clone(),
            outputs: request.outputs.clone(),
        };
        row.lease = Some(node_lease.clone());
        row.allocations = allocations.clone();
        row.declared_outputs = request.outputs.clone();
        row.assignment_id = request.assignment_id.clone();
        row.owner_record = request.owner_record.clone();
        row.contract_anchor = Some(contract_digest_of(&declaration, &manifest));
        row.pinned_policy = Some(declaration.policy.clone());
        (
            Contract {
                declaration: declaration.clone(),
                lease: node_lease,
                manifest,
                credential,
                harvest_credential,
                store,
                allocations,
            },
            declaration,
        )
    }

    // ---- begin and delivery ----

    /// Ask the reaper to acknowledge `begin`, and wait a bounded time for it.
    fn begin(&mut self, reservation: &Reservation, node: &Node) -> Result<(), Refusal> {
        let step = Step::DeliverBrief;
        let sent = self.backend.request(node, &InboxRequest::Begin);
        if !self.checks.on(Check::BeginAck) {
            return Ok(()); // test build: do not wait for the acknowledgement
        }
        if sent.is_err() {
            return Err(Refusal::new(
                step,
                Reason::BeginUnacknowledged,
                "the node did not take the request",
            ));
        }
        let polls = self.policy.begin_wait / self.policy.poll_interval.max(1);
        for poll in 0..=polls {
            if let Ok(observation) = self.backend.observe_node(reservation) {
                for reason in &observation.rejected {
                    let reason = match reason.as_str() {
                        "swept" => Reason::Swept,
                        "refused" => Reason::Refused,
                        "teardown_due" => Reason::TeardownDue,
                        _ => continue,
                    };
                    return Err(Refusal::new(
                        step,
                        reason,
                        "the reaper rejected the begin request",
                    ));
                }
                if observation.swept {
                    return Err(Refusal::new(
                        step,
                        Reason::Swept,
                        "the node swept the incarnation",
                    ));
                }
                if observation.refused {
                    return Err(Refusal::new(
                        step,
                        Reason::Refused,
                        "the node refused the incarnation",
                    ));
                }
                if observation.begun_at.is_some() {
                    if observation.sections.teardown_phase != TeardownPhase::None {
                        return Err(Refusal::new(
                            step,
                            Reason::TeardownDue,
                            "a teardown had started",
                        ));
                    }
                    return Ok(());
                }
            }
            if poll < polls {
                self.backend.wait(self.policy.poll_interval);
            }
        }
        Err(Refusal::new(
            step,
            Reason::BeginUnacknowledged,
            format!(
                "no acknowledgement within {} s; no input sent, the lease runs",
                self.policy.begin_wait
            ),
        ))
    }

    fn plan(request: &PlacementRequest) -> DeliveryPlan {
        let key = |kind: &str| format!("placement:{}:{kind}", request.incarnation);
        let mut inputs = Vec::new();
        match &request.goal {
            Some(goal) => inputs.push(Input {
                kind: InputKind::Goal,
                key: key("goal"),
                text: format!("/goal {goal}"),
                journaled: false,
                after: None,
            }),
            None => inputs.push(Input {
                kind: InputKind::Brief,
                key: key("brief"),
                text: request.brief.clone(),
                journaled: true,
                after: None,
            }),
        }
        if let Some(orientation) = &request.orientation {
            inputs.push(Input {
                kind: InputKind::Orientation,
                key: key("orientation"),
                text: orientation.clone(),
                journaled: true,
                after: Some(0),
            });
        }
        DeliveryPlan { inputs }
    }

    /// Deliver the plan; a journaled input that came back ambiguous is re-sent under the same
    /// key (safe), and a goal is confirmed by reading the session's goal state back.
    fn deliver(&mut self, reservation: &Reservation, plan: &DeliveryPlan) -> Vec<InputOutcome> {
        let mut outcomes = self.backend.deliver(reservation, plan);
        for (index, input) in plan.inputs.iter().enumerate() {
            if outcomes[index] == InputOutcome::Failed || outcomes[index] == InputOutcome::NotSent {
                continue;
            }
            if !input.journaled {
                let want = input.text.trim_start_matches("/goal ");
                if self.backend.session_goal(reservation).as_deref() != Some(want) {
                    outcomes[index] = InputOutcome::Failed;
                } else {
                    outcomes[index] = InputOutcome::Landed;
                }
            } else if outcomes[index] == InputOutcome::Ambiguous {
                let single = DeliveryPlan {
                    inputs: vec![Input {
                        after: None,
                        ..input.clone()
                    }],
                };
                outcomes[index] = self.backend.deliver(reservation, &single)[0];
            }
        }
        outcomes
    }

    /// Retry the delivery plan under its stable keys. A `NotSent` input is never sent before the
    /// input it follows has landed.
    pub(crate) fn redeliver(&mut self, request: &PlacementRequest) -> Vec<InputOutcome> {
        let plan = Self::plan(request);
        match self.live(&request.incarnation) {
            Some(live) => self.deliver(&live.reservation, &plan),
            None => Vec::new(),
        }
    }

    /// An unknown reservation is looked up by title on every pass: a match is adopted, and no
    /// match settles nothing (the listing is a lagged projection).
    pub(crate) fn reconcile_unknown(&mut self, incarnation: &str) -> Option<Row> {
        let mut row = self.rows.load(incarnation)?;
        if row.reservation == ReservationState::Unknown && row.reservation_id.is_none() {
            if let Ok(found) = self.backend.find_by_title(incarnation) {
                if let Some(reservation) = found.into_iter().next() {
                    row.reservation = ReservationState::Held;
                    row.doubt_since = None;
                    row.reservation_id = Some(reservation.id);
                    row.session_id = Some(reservation.session_id);
                }
            }
            self.save(&row);
        }
        Some(row)
    }

    // ---- stop and the census ----

    fn live(&self, incarnation: &str) -> Option<Live> {
        if let Some(live) = self.lives.get(incarnation) {
            return Some(live.clone());
        }
        let row = self.rows.load(incarnation)?;
        Some(Live {
            reservation: Reservation {
                id: row.reservation_id?,
                session_id: row.session_id.unwrap_or_default(),
                expiry: super::lease::Expiry {
                    kind: ExpiryKind::Unreported,
                    guaranteed_until: None,
                    not_later_than: None,
                },
                workspace: String::new(),
            },
            node: Node {
                id: row.machine_id.unwrap_or_default(),
                boot_id: String::new(),
                clock_offset: row.machine.clock_offset,
                free_bytes: 0,
                pool_backed_bytes: None,
                build_id: String::new(),
                checkout: None,
            },
        })
    }

    /// Ask the node to start teardown now and wait a bounded time for its typed outcome.
    pub(crate) fn stop(&mut self, incarnation: &str) -> StopOutcome {
        let Some(live) = self.live(incarnation) else {
            return StopOutcome::NothingToStop;
        };
        if self.rows.load(incarnation).is_some_and(|row| !row.active()) {
            return StopOutcome::NothingToStop;
        }
        if self
            .backend
            .request(&live.node, &InboxRequest::Stop)
            .is_err()
        {
            self.census_pass(incarnation);
            return StopOutcome::NodeUnreachable;
        }
        // The waits are the ones the contract pinned for this incarnation.
        let (stop_wait, poll_interval) = {
            let row = self.rows.load(incarnation);
            let pinned = row
                .as_ref()
                .and_then(|row| row.pinned_policy.as_ref())
                .unwrap_or(&self.policy);
            (pinned.stop_wait, pinned.poll_interval)
        };
        let polls = stop_wait / poll_interval.max(1);
        let mut outcome = StopOutcome::NodeUnreachable;
        for poll in 0..=polls {
            self.backend.wait(poll_interval);
            let Ok(observation) = self.backend.observe_node(&live.reservation) else {
                outcome = StopOutcome::NodeUnreachable;
                continue;
            };
            let sections = &observation.sections;
            outcome = if sections.teardown_disk == DiskState::DeletedVerified {
                StopOutcome::TornDown {
                    export: sections.export.state,
                    rescue: sections.export.rescue,
                }
            } else if let Some(blocked) = observation.last_outcome.clone().filter(|name| {
                matches!(
                    name.as_str(),
                    "escaped_writer" | "export_incomplete" | "delete_unverified"
                )
            }) {
                StopOutcome::Blocked { outcome: blocked }
            } else {
                StopOutcome::TeardownRequested {
                    phase: sections.teardown_phase,
                }
            };
            if matches!(
                outcome,
                StopOutcome::TornDown { .. } | StopOutcome::Blocked { .. }
            ) || poll == polls
            {
                break;
            }
        }
        self.census_pass(incarnation);
        // Halt the session only once the export is done, never before, never on an unreachable node.
        if matches!(
            &outcome,
            StopOutcome::TornDown {
                export: ExportState::Exported,
                ..
            }
        ) {
            let _ = self.backend.halt(&live.reservation);
        }
        outcome
    }

    /// One census pass over a row: read the platform and the node as two separate answers, merge
    /// the node's report by revision, tombstone on a positive "gone".
    pub(crate) fn census_pass(&mut self, incarnation: &str) -> Option<Row> {
        let live = self.live(incarnation)?;
        let mut row = self.rows.load(incarnation)?;
        let now = self.backend.now();
        let state = self
            .backend
            .observe_platform(&live.reservation)
            .unwrap_or(ReservationState::Unknown);
        let node = self.backend.observe_node(&live.reservation);
        match node {
            Ok(observation) => {
                // The immutable contract files must still hash to the coordinator's anchor.
                if row
                    .contract_anchor
                    .as_ref()
                    .is_some_and(|anchor| *anchor != observation.contract_digest)
                {
                    row.tamper = true;
                }
                // The chain is tamper evidence: the coordinator's anchor must be a head the node's
                // chain reaches, the files must read as the reaper last wrote them, and the
                // lease must parse. A break is `contract-tamper` for good, and the anchor does
                // not move past it.
                let chain_holds = row.contract_chain_anchor.is_empty()
                    || observation.chain_links.contains(&row.contract_chain_anchor);
                if !chain_holds
                    || observation.chain_broken
                    || observation.files_changed
                    || observation.lease_unreadable
                {
                    row.tamper = true;
                } else if !row.tamper {
                    if let Some(head) = observation.chain_links.last() {
                        row.contract_chain_anchor.clone_from(head);
                    }
                }
                // A stale revision is refused, never merged: its flags do not merge either.
                let flags = NodeFlags {
                    begun_at: observation.begun_at,
                    chain_links: observation.chain_links.clone(),
                    reaper: Some(observation.reaper.clone()),
                    swept: observation.swept,
                    refused: observation.refused,
                    last_outcome: observation.last_outcome.clone(),
                };
                let node_now = observation.node_now;
                match row.merge_node(observation.sections, now) {
                    Ok(()) => {
                        row.merge_flags(flags);
                        // The offset between the two clocks is measured again at every accepted
                        // reading, so a step in either is seen and not only the one at `ready`.
                        row.machine.clock_offset = node_now - now;
                    }
                    // The node's own lease names another incarnation: what answers is not
                    // this lane's directory.
                    Err(MergeRefused::ForeignLease { .. }) => row.tamper = true,
                    Err(MergeRefused::Stale(_)) => {}
                }
            }
            Err(_) => row.node = Reachable::No,
        }
        row.record_platform(state, now);
        if state == ReservationState::Gone {
            self.reconcile_gone(&mut row, now);
        }
        self.save(&row);
        Some(row)
    }

    /// Reconcile from the harvested journal: read once at `gone`, once more after
    /// `harvest_grace` (the coordinator's clock, from the first `gone` observation), and settle
    /// on the later reading. After that a read is final. A destination that cannot be read now
    /// is retried on the next pass; it never closes the reading.
    fn reconcile_gone(&self, row: &mut Row, now: Secs) {
        let prior = row.export_reconciliation.clone();
        if prior.as_ref().is_some_and(|reading| reading.finished) {
            return;
        }
        let gone_at = row.tombstoned_at.unwrap_or(now);
        let policy = row
            .pinned_policy
            .clone()
            .unwrap_or_else(|| self.policy.clone());
        let after_grace = now >= gone_at + policy.harvest_grace;
        if prior.is_some() && !after_grace {
            return;
        }
        let declared = row.declared_outputs.clone();
        let copies = match self
            .backend
            .journal_copies(&row.export.journal.destination, &row.export.journal.prefix)
        {
            Ok(copies) => copies,
            Err(_) if after_grace => {
                // The destination still cannot be read once the grace is over: the reading ends
                // here, on the best of what is known, and says why it is unread.
                let mut reading = reconcile(row, &[], &declared, now, &policy, true);
                if reading.channel_holds == ChannelHolds::Unread {
                    reading.source = Some(ReconSource::DestinationUnreadable);
                    // The copies could not even be listed, so nothing rules out that teardown
                    // began and an export is in the journal. Only a row the node says it swept
                    // or refused (nothing was ever exported) is exempt.
                    reading.ask = reading.ask || !(row.swept || row.refused);
                }
                row.export_reconciliation = Some(settle(prior, reading));
                return;
            }
            Err(_) => return, // retried on the next pass
        };
        let reading = reconcile(row, &copies, &declared, now, &policy, after_grace);
        row.export_reconciliation = Some(settle(prior, reading));
    }

    /// Seconds of the coordinator's clock.
    pub(crate) fn now(&self) -> Secs {
        self.backend.now()
    }
}

/// The reading a second read settles on: the one that rests on the newer copy of the journal. A
/// later read that finds nothing newer (or nothing at all) keeps the earlier reading's content,
/// and the settled reading carries only its own ask, never one inherited from the reading it
/// replaced.
pub(crate) fn settle(prior: Option<Reconciliation>, next: Reconciliation) -> Reconciliation {
    let Some(prior) = prior else {
        return next;
    };
    // The newest copy that did not parse, across both readings, as long as it is newer than the
    // copy the settled reading rests on: a later listing that no longer shows it, or a readable
    // copy that ties on revision, does not make it vanish.
    let newest_unreadable = |as_of: Option<u64>| {
        next.newer_unreadable
            .max(prior.newer_unreadable)
            .filter(|unreadable| as_of.is_none_or(|read| *unreadable > read))
    };
    let rank = |reading: &Reconciliation| {
        reading
            .journal_as_of
            .map_or(-1, |revision| revision as i128)
    };
    if rank(&prior) > rank(&next) {
        Reconciliation {
            read_at: next.read_at,
            finished: next.finished,
            newer_unreadable: newest_unreadable(prior.journal_as_of),
            ..prior
        }
    } else {
        // A later reading that read no copy either does not lose what the earlier one found:
        // an ask raised for an unreadable copy stands until a readable one replaces it, and the
        // newest unreadable copy ever seen stays named.
        let both_unread = prior.journal_as_of.is_none() && next.journal_as_of.is_none();
        Reconciliation {
            ask: next.ask || (both_unread && prior.ask),
            newer_unreadable: newest_unreadable(next.journal_as_of),
            ..next
        }
    }
}
