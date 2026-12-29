//! The coordinator-side backend trait and its types (design section 3). There is no `quiesce`,
//! `export` or `delete` verb here: the node's reaper does those, and the coordinator reaches it
//! only through `request` and `observe_node`.

use super::census::{Allocation, NodeSections, Owner, ReservationState};
use super::channel::{Actor, ChannelConfig, ColdHome, DeclaredOutput, StoreSeed};
use super::lease::{Expiry, ExpiryKind, Lease};
use super::nodefiles::{Credential, Declaration, HarvestCredential, InboxRequest, Manifest};
use super::types::{Refusal, Secs};

/// How a lane is fenced. Only a cgroup is accepted: a process group is not a fence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Fence {
    /// A cgroup of its own.
    Cgroup,
    /// A process group.
    ProcessGroup,
    /// Nothing.
    None,
}

/// How the contract is protected from the lane.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Boundary {
    /// Files owned by another uid.
    OtherUid,
    /// A read-only bind.
    ReadOnlyBind,
    /// Accident only: tamper is flagged, not prevented.
    AccidentOnly,
}

/// Whether the contract allocation sits on a bounded pool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContractPool {
    /// A bounded pool observe-only allocations cannot consume.
    Bounded,
    /// No such pool.
    None,
}

/// What a backend can do, judged before anything is reserved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Capabilities {
    /// The lane fence.
    pub(crate) fence: Fence,
    /// The contract boundary.
    pub(crate) contract_boundary: Boundary,
    /// The node scheduler survives a reboot.
    pub(crate) reaper_survives_reboot: bool,
    /// The channel's own narrow per-incarnation credential can be minted: it writes, reads back
    /// and re-reads destinations under the object prefix.
    pub(crate) node_credential: bool,
    /// The contract pool.
    pub(crate) contract_pool: ContractPool,
    /// Whether the platform lets us release a machine. False for every real backend known.
    pub(crate) can_release: bool,
    /// Whether the platform lets us extend one.
    pub(crate) can_extend: bool,
    /// The expiry kind it reports.
    pub(crate) expiry: ExpiryKind,
    /// The pinned outputs channel has the operation listing.
    pub(crate) outputs_listing: bool,
    /// This backend's actual channel configuration lands every kind a remote declaration permits,
    /// and the harvest, at a `manifold` store: a configured bucket AND a Manifold client that does
    /// not refuse cold objects.
    pub(crate) outputs_destination_off_node: bool,
    /// A SEPARATE create-only harvest credential, scoped to the incarnation's journal prefix at
    /// the destination, can be minted.
    pub(crate) journal_harvest: bool,
}

impl Capabilities {
    /// What a well-behaved backend reports in tests.
    pub(crate) fn good() -> Self {
        Self {
            fence: Fence::Cgroup,
            contract_boundary: Boundary::OtherUid,
            reaper_survives_reboot: true,
            node_credential: true,
            contract_pool: ContractPool::Bounded,
            can_release: false,
            can_extend: false,
            expiry: ExpiryKind::Guaranteed,
            outputs_listing: true,
            outputs_destination_off_node: true,
            journal_harvest: true,
        }
    }
}

/// What the plan promises the node can reach.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum EgressPlan {
    /// A private checkout, reached through the platform's own adopted checkout.
    AdoptedCheckout,
    /// A public repository with a named egress the policy accepts.
    Allowed(String),
    /// No route at all.
    NoRoute,
}

/// The build the node must run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BuildPin {
    /// The pinned build id.
    pub(crate) build_id: String,
}

/// A request to reserve a machine. The session is created with no prompt: the brief goes last.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReserveRequest {
    /// The incarnation, carried in the session title so an ambiguous create can be found again.
    pub(crate) incarnation: String,
    /// The envspec name.
    pub(crate) envspec: String,
    /// The working directory the harness is created in.
    pub(crate) workspace: String,
    /// No prompt is ever part of a reserve: a placed lane is promptless until the contract holds.
    pub(crate) prompt: Option<String>,
    /// The establish operation id.
    pub(crate) operation_id: String,
}

/// A granted reservation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Reservation {
    /// The reservation id.
    pub(crate) id: String,
    /// The session id.
    pub(crate) session_id: String,
    /// The expiry the platform reported, in the coordinator's clock domain.
    pub(crate) expiry: Expiry,
    /// The workspace the session was created in.
    pub(crate) workspace: String,
}

/// The platform could not be read: an error, a timeout or an ambiguous answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Unreadable(pub(crate) String);

/// What a checkout reports about itself at probe time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CheckoutFacts {
    /// The checkout's root.
    pub(crate) root: String,
    /// The repository it carries.
    pub(crate) repo: String,
    /// The commit it sits at.
    pub(crate) base: String,
    /// Whether it is clean.
    pub(crate) clean: bool,
    /// Its size.
    pub(crate) bytes: u64,
}

/// A proven machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Node {
    /// The machine id.
    pub(crate) id: String,
    /// The boot id.
    pub(crate) boot_id: String,
    /// Node clock minus coordinator clock, measured.
    pub(crate) clock_offset: Secs,
    /// Free bytes at ready: a necessary floor, never backing.
    pub(crate) free_bytes: u64,
    /// What the node's pool can prove it backs; `None` is an unproven pool, so ledger-only.
    pub(crate) pool_backed_bytes: Option<u64>,
    /// The build the node runs.
    pub(crate) build_id: String,
    /// The platform's adopted checkout, when it has one.
    pub(crate) checkout: Option<CheckoutFacts>,
}

/// What `WriteContract` seeds the node-local assignment store with: `mb init`, `mb assignment
/// init`, `mb assignment create`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StoreSetup {
    /// The partition, outputs tree and quotas.
    pub(crate) seed: StoreSeed,
    /// The store's coordinator lanes: the actor's registry and lane.
    pub(crate) coordinator_lanes: Vec<(String, String)>,
    /// The cold home, from the channel's configuration.
    pub(crate) cold_home: ColdHome,
    /// The assignment to create.
    pub(crate) assignment_id: String,
    /// Its declared outputs.
    pub(crate) outputs: Vec<DeclaredOutput>,
}

/// What the coordinator writes to a node: every file the reaper reads, in the node's clock.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Contract {
    /// The declaration.
    pub(crate) declaration: Declaration,
    /// The lease, already translated into the node's clock.
    pub(crate) lease: Lease,
    /// The manifest of lane roots, with the adopted checkout included.
    pub(crate) manifest: Manifest,
    /// The channel's own credential.
    pub(crate) credential: Credential,
    /// The create-only harvest credential.
    pub(crate) harvest_credential: HarvestCredential,
    /// What the node-local assignment store is seeded with.
    pub(crate) store: StoreSetup,
    /// The allocations the node row starts with.
    pub(crate) allocations: Vec<Allocation>,
}

/// The timer is armed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Armed {
    /// The scheduler's period.
    pub(crate) period: Secs,
}

/// The slot, as the node made it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeSlot {
    /// Its root.
    pub(crate) root: String,
}

/// The harness is bound to the slot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Bound {
    /// The harness's working directory.
    pub(crate) cwd: String,
    /// The lane cgroup recorded.
    pub(crate) cgroup: String,
}

/// What an input of the delivery plan is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputKind {
    /// The brief.
    Brief,
    /// A leading `/goal`.
    Goal,
    /// Another slash command.
    Slash,
    /// Orientation that follows the brief or goal.
    Orientation,
}

/// One keyed input.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Input {
    /// What it is.
    pub(crate) kind: InputKind,
    /// The stable key (`placement:<incarnation>:<kind>`).
    pub(crate) key: String,
    /// The text.
    pub(crate) text: String,
    /// Whether ingress journals it, so history can confirm it.
    pub(crate) journaled: bool,
    /// The index of an input that must have landed first.
    pub(crate) after: Option<usize>,
}

/// The ordered delivery plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeliveryPlan {
    /// The inputs, in order.
    pub(crate) inputs: Vec<Input>,
}

/// What became of one input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputOutcome {
    /// Confirmed.
    Landed,
    /// Did not land.
    Failed,
    /// May or may not have landed.
    Ambiguous,
    /// Its prerequisite did not land, so it was not sent.
    NotSent,
}

/// The platform's answer about a reservation, plus what it says of the machine.
pub(crate) type PlatformState = ReservationState;

/// The node's report, read through the backend.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeObservation {
    /// The node-owned sections.
    pub(crate) sections: NodeSections,
    /// When the reaper acknowledged `begin`, in the node's clock.
    pub(crate) begun_at: Option<Secs>,
    /// The hash chain over the contract files and the lease, as the reaper last wrote it.
    pub(crate) chain_head: String,
    /// Every head of that chain since the contract was written, oldest first.
    pub(crate) chain_links: Vec<String>,
    /// The reaper found the files other than as it last wrote them, at a fire. Sticky.
    pub(crate) chain_broken: bool,
    /// The files read now are not what the reaper last wrote: changed since its last fire.
    pub(crate) files_changed: bool,
    /// The lease file is there and does not parse.
    pub(crate) lease_unreadable: bool,
    /// The reaper's own state.
    pub(crate) reaper: super::nodefiles::ReaperState,
    /// The incarnation was swept.
    pub(crate) swept: bool,
    /// The reaper executed a refusal.
    pub(crate) refused: bool,
    /// The last typed outcome a waiting stop can read.
    pub(crate) last_outcome: Option<String>,
    /// Reasons of requests the reaper moved to `inbox/rejected/`.
    pub(crate) rejected: Vec<String>,
    /// The digest of the declaration and manifest as the files are NOW: hashed at the reading,
    /// not the one the reaper stored at its last tick, so a change made since shows at once.
    pub(crate) contract_digest: String,
    /// The reaper's next fire, in the node clock.
    pub(crate) next_fire: Secs,
    /// The node's clock at the reading.
    pub(crate) node_now: Secs,
}

/// A backend, coordinator side.
pub(crate) trait Backend {
    /// What it can do.
    fn capabilities(&self) -> Capabilities;
    /// The coordinator's clock.
    fn now(&self) -> Secs;
    /// Let `secs` pass on every clock, running whatever scheduled work falls due.
    fn wait(&mut self, secs: Secs);
    /// A promptless session in a lane cgroup, and its node.
    fn reserve(&mut self, request: &ReserveRequest) -> Result<Reservation, Refusal>;
    /// Reservations whose session title carries the incarnation.
    fn find_by_title(&mut self, incarnation: &str) -> Result<Vec<Reservation>, Unreadable>;
    /// A machine, proven.
    fn ready(&mut self, reservation: &Reservation) -> Result<Node, Refusal>;
    /// The build id the node reports once the pin is installed.
    fn pin_build(&mut self, node: &Node, pin: &BuildPin) -> Result<String, Refusal>;
    /// Prove the egress plan's promise on the node.
    fn probe(&mut self, node: &Node, plan: &EgressPlan) -> Result<CheckoutFacts, Refusal>;
    /// Write and read back every contract file.
    fn write_contract(&mut self, node: &Node, contract: &Contract) -> Result<(), Refusal>;
    /// Arm the node timer.
    fn start_reaper(&mut self, node: &Node) -> Result<Armed, Refusal>;
    /// Create or adopt the slot, manifest first.
    fn create_slot(&mut self, node: &Node, declaration: &Declaration) -> Result<NodeSlot, Refusal>;
    /// Bind the harness's working directory to the slot.
    fn bind(
        &mut self,
        node: &Node,
        slot: &NodeSlot,
        reservation: &Reservation,
    ) -> Result<Bound, Refusal>;
    /// Send each input; the outcome per input, in order.
    fn deliver(&mut self, reservation: &Reservation, plan: &DeliveryPlan) -> Vec<InputOutcome>;
    /// Queue a request the reaper applies.
    fn request(&mut self, node: &Node, request: &InboxRequest) -> Result<(), Unreadable>;
    /// Halt the session, after export and never before.
    fn halt(&mut self, reservation: &Reservation) -> Result<(), Refusal>;
    /// The reservation line: held, gone or unknown.
    fn observe_platform(&mut self, reservation: &Reservation) -> Result<PlatformState, Unreadable>;
    /// The node's own report.
    fn observe_node(&mut self, reservation: &Reservation) -> Result<NodeObservation, Unreadable>;
    /// The session's goal state, read back (a leading `/goal` is not journaled, so history
    /// cannot confirm it).
    fn session_goal(&mut self, reservation: &Reservation) -> Option<String>;
    /// The outputs channel's configuration, read by the adapter and handed to preflight.
    fn channel_config(&self) -> ChannelConfig;
    /// The journal objects under `prefix` at `destination` (the pinned one, never the current
    /// configuration's), by key: the coordinator's read once the node is gone.
    fn journal_copies(
        &self,
        destination: &str,
        prefix: &str,
    ) -> Result<Vec<(String, String)>, Unreadable>;
}

/// A placement request: everything the adapter needs to establish one lane.
#[derive(Clone, Debug)]
pub(crate) struct PlacementRequest {
    /// One per establish.
    pub(crate) incarnation: String,
    /// The owner record.
    pub(crate) owner: Owner,
    /// The envspec to adopt.
    pub(crate) envspec: String,
    /// The egress plan.
    pub(crate) egress: EgressPlan,
    /// Whether the repository is public.
    pub(crate) public_repo: bool,
    /// The pinned build.
    pub(crate) pin: BuildPin,
    /// Requested bytes per category: slot, state, cache, outputs.
    pub(crate) slot_bytes: u64,
    /// State bytes.
    pub(crate) state_bytes: u64,
    /// Cache bytes.
    pub(crate) cache_bytes: u64,
    /// Outputs bytes.
    pub(crate) outputs_bytes: u64,
    /// Eden backing: no allocation when zero.
    pub(crate) eden_bytes: u64,
    /// Allocation paths the request fixes itself, replacing the default layout's for that
    /// category; preflight judges whatever they say.
    pub(crate) path_overrides: Vec<(super::census::Category, String)>,
    /// Further allocations beside the default layout's, each with its path and the bytes asked for
    /// it, so a request can state a geometry the default layout never produces (a second cache,
    /// two slots) and be charged for it.
    pub(crate) extra_paths: Vec<(super::census::Category, String, u64)>,
    /// What the export collects, relative to the incarnation root.
    pub(crate) outputs: Vec<DeclaredOutput>,
    /// The `output_id` of the handoff output.
    pub(crate) handoff: String,
    /// The channel's key for this lane's declarations.
    pub(crate) assignment_id: String,
    /// The opaque owner name the lane's quota rides on.
    pub(crate) owner_record: String,
    /// The reaper's identity at the channel.
    pub(crate) actor: Actor,
    /// The brief.
    pub(crate) brief: String,
    /// A goal, sent as a leading `/goal`.
    pub(crate) goal: Option<String>,
    /// Orientation that follows the goal or brief.
    pub(crate) orientation: Option<String>,
}
