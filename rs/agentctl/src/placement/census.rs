//! The census row for a placed lane (design section 9).
//!
//! The row mirrors node facts and adds observations. It is not the ledger and not the census.
//! Counted bytes are never stored: a reader derives them from the inputs under a named rule
//! version. A measured figure is bytes or a named gap, never zero. Every section has one writer:
//! the coordinator writes its sections, and node-owned sections arrive only through
//! [`Row::merge_node`], which refuses a stale revision.

use super::backend::{Boundary, EgressPlan};
use super::export::ExportSection;
use super::lease::Lease;
use super::policy::PlacementPolicy;
use super::types::Secs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The row schema name.
pub(crate) const SCHEMA: &str = "agentctl-remote-lane-row/v1";

/// The counting rule this code implements: `max(face, referenced, limit)` over present figures.
pub(crate) const RULE_VERSION: u32 = 1;
/// The owner kind of a row found on a node with no declaration behind it.
pub(crate) const UNATTRIBUTED_KIND: &str = "unattributed";

/// The kinds a request may establish. `unattributed` is what the census finds, never what a lane
/// declares itself to be: a lane that could establish itself as one would hold no cap slot and
/// raise no doubt.
pub(crate) const ESTABLISHABLE_KINDS: [&str; 6] =
    ["lane", "run", "gate", "cache", "outputs", "salvage"];

/// A measured figure: bytes, or a named gap. A gap is never zero.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Measured {
    /// A reading.
    Bytes(u64),
    /// Why there is no reading.
    Gap(String),
}

impl Measured {
    /// The bytes, when there is a reading.
    pub(crate) fn bytes(&self) -> Option<u64> {
        match self {
            Measured::Bytes(bytes) => Some(*bytes),
            Measured::Gap(_) => None,
        }
    }
}

/// What an allocation is for. Categories may share one pool.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Category {
    /// The checkout.
    Slot,
    /// Lane state.
    State,
    /// The lane's build cache.
    Cache,
    /// Declared outputs.
    Outputs,
    /// Eden backing.
    Eden,
    /// The contract files, on a bounded pool; counts until the row is gone.
    Contract,
}

/// The node sidecar's state for an allocation, plus `Released` once its deletion was verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AllocState {
    /// Reserved, nothing proven on disk.
    Reserved,
    /// Subvolume present, id matching, limit equal to the sidecar's.
    Live,
    /// Teardown marked it for deletion.
    PendingDelete,
    /// Deletion verified: counts nothing.
    Released,
}

/// How an allocation is held to its size.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Enforcement {
    /// A subvolume quota.
    Quota,
    /// An allocated image.
    Image,
    /// Observed only; the reason and expiry are required to load the row at all.
    ObserveOnly {
        /// Why enforcement is not possible.
        reason: String,
        /// When the exception lapses into an ask.
        expires: Secs,
    },
}

/// What the ledger judged an allocation's backing to be.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BackingClass {
    /// Bounded and provable.
    Backed,
    /// Counted but not backed (a sparse image, or observe-only).
    LedgerOnly,
}

/// Backing as judged at admission plus the image identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Backing {
    /// Backed or ledger-only.
    pub(crate) class: BackingClass,
    /// The image the judgement was about, where one exists.
    pub(crate) image: Option<String>,
}

/// How surely an owner is known.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Attribution {
    /// Declaration and manifest read back with the target identity matching.
    Provable,
    /// A likely owner.
    Inferred,
    /// Path and pool only.
    Unattributed,
}

/// Identity of a node-local target, where each part exists.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    /// Device.
    pub(crate) device: Option<u64>,
    /// Filesystem UUID.
    pub(crate) fs_uuid: Option<String>,
    /// Inode.
    pub(crate) inode: Option<u64>,
    /// Mount id.
    pub(crate) mount_id: Option<u64>,
    /// Subvolume id.
    pub(crate) subvolume_id: Option<u64>,
}

/// One allocation, mirroring one node sidecar.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allocation {
    /// What it is for.
    pub(crate) category: Category,
    /// The node-local path; absent only before the declaration names one.
    pub(crate) path: Option<String>,
    /// The node-local pool; absent at intent, before any node admission.
    pub(crate) pool_id: Option<String>,
    /// Identity, where it exists.
    pub(crate) identity: Identity,
    /// Sidecar state.
    pub(crate) state: AllocState,
    /// The requested bytes, always present: the floor of what is counted.
    pub(crate) face_bytes: u64,
    /// The ceiling, when the sidecar has one.
    pub(crate) ceiling_bytes: Option<u64>,
    /// The quota limit; null when uncapped.
    pub(crate) limit_bytes: Option<u64>,
    /// Allocated blocks.
    pub(crate) allocated: Measured,
    /// Referenced bytes.
    pub(crate) referenced: Measured,
    /// The last real referenced reading, kept so a gap does not forget it.
    pub(crate) last_known_referenced: Option<u64>,
    /// Exclusive bytes: the predicted return of a deletion, never charged.
    pub(crate) exclusive: Measured,
    /// The platform's checkout, adopted rather than created.
    pub(crate) adopted: bool,
    /// How the size is held.
    pub(crate) enforcement: Enforcement,
    /// Backing class.
    pub(crate) backing: Backing,
    /// How surely it is attributed.
    pub(crate) attribution: Attribution,
}

impl Allocation {
    /// An allocation as it stands at intent: only what was requested exists.
    pub(crate) fn at_intent(category: Category, requested: u64) -> Self {
        Self {
            category,
            path: None,
            pool_id: None,
            identity: Identity::default(),
            state: AllocState::Reserved,
            face_bytes: requested,
            ceiling_bytes: None,
            limit_bytes: None,
            allocated: Measured::Gap("not read yet".to_owned()),
            referenced: Measured::Gap("not read yet".to_owned()),
            last_known_referenced: None,
            exclusive: Measured::Gap("not read yet".to_owned()),
            adopted: false,
            enforcement: Enforcement::Quota,
            backing: Backing {
                class: BackingClass::LedgerOnly,
                image: None,
            },
            attribution: Attribution::Provable,
        }
    }

    /// Counted bytes under rule version 1: nothing once released; otherwise the largest present
    /// figure of face, referenced (or its last known value when a reading is a gap or stale) and
    /// limit. Face is the floor, so a gap never reads as zero.
    pub(crate) fn counted(&self, stale: bool) -> u64 {
        if self.state == AllocState::Released {
            return 0;
        }
        let referenced = if stale {
            self.last_known_referenced
        } else {
            self.referenced.bytes().or(self.last_known_referenced)
        };
        [Some(self.face_bytes), referenced, self.limit_bytes]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(self.face_bytes)
    }
}

/// Who holds the bytes: the admission design's exact-key record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    /// lane, run, gate, cache, outputs or salvage.
    pub(crate) kind: String,
    /// The registry.
    pub(crate) registry: String,
    /// The agent.
    pub(crate) agent: String,
    /// The slot, where one applies.
    pub(crate) slot: Option<String>,
    /// The run id, for a gate.
    pub(crate) run_id: Option<String>,
}

/// The platform's answer about a reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReservationState {
    /// Held.
    Held,
    /// Positively gone.
    Gone,
    /// Not known: an error, a timeout or an ambiguous answer.
    Unknown,
}

/// The coordinator's reading of the node's reachability, a separate answer from the platform's.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reachable {
    /// Answered.
    Yes,
    /// Did not answer.
    No,
    /// Not yet tried.
    Unknown,
}

/// Where establishing got to, written by the coordinator.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Establish {
    /// The intent row exists.
    Intent,
    /// The backend reserved.
    Reserved,
    /// A machine is proven.
    Ready,
    /// The timer is armed.
    Armed,
    /// The slot exists.
    Slotted,
    /// The delivery plan landed.
    Live,
    /// A step refused.
    Refused,
}

/// Where teardown got to, written by the node.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TeardownPhase {
    /// Not begun.
    None,
    /// Freezing the lane.
    Quiescing,
    /// Exporting.
    Exporting,
    /// Deleting.
    Deleting,
    /// Verifying.
    Verifying,
    /// Finished.
    TornDown,
}

/// The export outcome the node records.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExportState {
    /// Not attempted.
    None,
    /// Everything declared is in the channel.
    Exported,
    /// The channel refused.
    Refused,
    /// Some objects remain.
    Partial,
    /// Still not exported at the horizon.
    Stranded,
}

/// The rescue's status in the receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RescueState {
    /// A bundle was exported.
    Present,
    /// Proven empty: nothing unpushed, clean status after quiesce.
    Empty,
    /// Neither.
    Missing,
}

/// The disk state of teardown, node-owned.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DiskState {
    /// Not begun.
    NotStarted,
    /// Marked for deletion.
    PendingDelete,
    /// Deleted but zero bytes not proven.
    DeletedUnverified,
    /// Zero bytes proven.
    DeletedVerified,
}

/// What the coordinator learned from the channel after the node was gone.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChannelHolds {
    /// Some operation read exported with every entry off the node.
    All,
    /// Something off the node, or an accepted empty rescue, but no `all`.
    Some,
    /// Neither.
    Nothing,
    /// No copy of the journal could be read.
    Unread,
    /// The reaper was never armed, so there is nothing to reconcile.
    NotApplicable,
}

/// Which reading the reconciliation rests on.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReconSource {
    /// A copy parsed.
    Harvested,
    /// No copy ever arrived.
    NoHarvest,
    /// Copies are there and none parses.
    UnreadableCopy,
    /// The newest copy carries the node's own `mb` error and no older one parses.
    NodeError,
    /// The journal destination could not be read at all once the grace was over, so what the
    /// reading rests on is the node's last report.
    DestinationUnreadable,
}

/// One object the reconciliation names, with where it is.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReconObject {
    /// The output.
    pub(crate) output_id: String,
    /// Its hash.
    pub(crate) sha256: String,
    /// Where it is.
    pub(crate) destination: super::channel::Destination,
    /// Kept until.
    pub(crate) expires_at: Secs,
    /// The operation that placed it.
    pub(crate) operation_id: String,
    /// False when the entry is only what the node last reported.
    pub(crate) confirmed: bool,
}

/// The coordinator's reading of the channel after `gone`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Reconciliation {
    /// What the channel holds.
    pub(crate) channel_holds: ChannelHolds,
    /// The reading's basis; null only for `not_applicable`.
    pub(crate) source: Option<ReconSource>,
    /// The `node_revision` the copy covers; null unless harvested.
    pub(crate) journal_as_of: Option<u64>,
    /// The coordinator's clock.
    pub(crate) read_at: Secs,
    /// True after `harvest_grace`.
    #[serde(rename = "final")]
    pub(crate) finished: bool,
    /// The operation the reading rests on.
    pub(crate) best_operation: Option<String>,
    /// Held off the node.
    pub(crate) objects: Vec<ReconObject>,
    /// Not held, by code.
    pub(crate) missing: Vec<super::export::Remaining>,
    /// The `node_revision` of a newer copy that did not parse.
    pub(crate) newer_unreadable: Option<u64>,
    /// The best operation's rescue.
    pub(crate) rescue: Option<RescueState>,
    /// Whether an ask was raised.
    pub(crate) ask: bool,
}

/// Observations about the machine, node-written.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Machine {
    /// The current boot id.
    pub(crate) boot_id: Option<String>,
    /// Reboots seen.
    pub(crate) reboots: u32,
    /// Node clock minus coordinator clock at the last observation.
    pub(crate) clock_offset: Secs,
}

/// Ordering of node observations: by revision, never by clock.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    /// Monotonic on the node.
    pub(crate) node_revision: u64,
    /// The node's clock at the report; advisory.
    pub(crate) node_reported_at: Secs,
    /// The coordinator's clock when it read the report.
    pub(crate) observed_at: Secs,
}

/// The node-owned sections, as the node writes them and the coordinator merges them.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NodeSections {
    /// The current lease revision.
    pub(crate) lease: Option<Lease>,
    /// Teardown progress.
    pub(crate) teardown_phase: TeardownPhase,
    /// Export outcome.
    pub(crate) export: ExportSection,
    /// Disk state.
    pub(crate) teardown_disk: DiskState,
    /// Allocation readings, matched by category.
    pub(crate) allocations: Vec<Allocation>,
    /// Machine observations.
    pub(crate) machine: Machine,
    /// Revision and node time of this report.
    pub(crate) observation: Observation,
}

/// The coordinator's census row for one incarnation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Row {
    /// The schema name.
    pub(crate) schema: String,
    /// The counting rule used.
    pub(crate) rule_version: u32,
    /// One per establish.
    pub(crate) incarnation: String,
    /// The establish operation id, also the bundle id across pools.
    pub(crate) establish_op_id: String,
    /// The exact-key owner record.
    pub(crate) owner: Owner,
    /// The issue, in words a refusal can use.
    pub(crate) purpose: String,
    /// The backend that placed it.
    pub(crate) backend: String,
    /// Platform reservation id.
    pub(crate) reservation_id: Option<String>,
    /// Platform session id.
    pub(crate) session_id: Option<String>,
    /// Machine id.
    pub(crate) machine_id: Option<String>,
    /// The platform's reservation answer.
    pub(crate) reservation: ReservationState,
    /// When the first unknown answer began a doubt clock.
    pub(crate) doubt_since: Option<Secs>,
    /// The node's reachability.
    pub(crate) node: Reachable,
    /// Establish progress, coordinator-written.
    pub(crate) establish: Establish,
    /// When the delivery plan landed.
    pub(crate) delivered_at: Option<Secs>,
    /// A machine that became ready after the coordinator gave up.
    pub(crate) late_ready: bool,
    /// Node-owned: teardown progress.
    pub(crate) teardown_phase: TeardownPhase,
    /// Node-owned: export outcome.
    pub(crate) export: ExportSection,
    /// Coordinator-owned: what the channel holds after the node vanished.
    pub(crate) export_reconciliation: Option<Reconciliation>,
    /// Node-owned: when the reaper acknowledged `begin`, in the node's clock.
    #[serde(default)]
    pub(crate) begun_at: Option<Secs>,
    /// Coordinator-owned: the chain head the coordinator last accepted (`contract.chain_anchor`),
    /// which something the lane cannot write holds. It moves only to a head the node's chain
    /// reaches from it, and never past a break.
    #[serde(default)]
    pub(crate) contract_chain_anchor: String,
    /// Node-owned: every head of the contract's hash chain since it was written.
    #[serde(default)]
    pub(crate) contract_hash_chain: Vec<String>,
    /// Coordinator-owned: how the contract is kept from the lane, as the backend promised it.
    #[serde(default)]
    pub(crate) contract_boundary: Option<Boundary>,
    /// Node-owned: the reaper's own state (armed, its period, its last and next fire).
    #[serde(default)]
    pub(crate) contract_reaper: Option<super::nodefiles::ReaperState>,
    /// Coordinator-owned: the delivery plan, as written before any input was sent.
    #[serde(default)]
    pub(crate) deliveries: Vec<PlannedInput>,
    /// Coordinator-owned: what the establish was planned on (`plans` of the design).
    #[serde(default)]
    pub(crate) plans: Plans,
    /// Node-owned: the incarnation was swept (terminal).
    #[serde(default)]
    pub(crate) swept: bool,
    /// Node-owned: the reaper executed a refusal.
    #[serde(default)]
    pub(crate) refused: bool,
    /// Node-owned: the last typed outcome a waiting `stop` can read.
    #[serde(default)]
    pub(crate) last_outcome: Option<String>,
    /// The assignment the exports are made under.
    #[serde(default)]
    pub(crate) assignment_id: String,
    /// The exact-key owner record the exports are kept under.
    #[serde(default)]
    pub(crate) owner_record: String,
    /// What the lane declared, as the coordinator wrote it into the contract.
    #[serde(default)]
    pub(crate) declared_outputs: Vec<super::channel::DeclaredOutput>,
    /// The digest of the declaration and manifest the coordinator expects the node to read.
    #[serde(default)]
    pub(crate) contract_anchor: Option<String>,
    /// The policy the contract pinned, as the coordinator wrote it: what the coordinator's own
    /// waits after establish (`harvest_grace`, `stop_wait`, the poll it waits in) are judged on,
    /// so a policy that changes later moves neither side of an incarnation already running.
    #[serde(default)]
    pub(crate) pinned_policy: Option<PlacementPolicy>,
    /// The node read different contract bytes than the anchor.
    #[serde(default)]
    pub(crate) tamper: bool,
    /// The directory and cgroup `Bind` proved.
    #[serde(default)]
    pub(crate) bound: Option<BoundFact>,
    /// Coordinator-owned: written BEFORE the `StartReaper` verb and never cleared. A row where it
    /// is false provably never armed a reaper.
    pub(crate) arming_started: bool,
    /// Node-owned: disk state of teardown.
    pub(crate) teardown_disk: DiskState,
    /// Node-owned: the current lease revision.
    pub(crate) lease: Option<Lease>,
    /// The policy that judged the numbers, by digest.
    pub(crate) policy_digest: String,
    /// Allocations.
    pub(crate) allocations: Vec<Allocation>,
    /// Node-owned: machine observations.
    pub(crate) machine: Machine,
    /// Revision-ordered observation bookkeeping.
    pub(crate) observation: Observation,
    /// When the row was last written.
    pub(crate) recorded_at: Secs,
    /// Set when the reservation is positively gone or nothing was ever reserved.
    pub(crate) tombstoned_at: Option<Secs>,
    /// The only place an unknown key may live.
    #[serde(default)]
    pub(crate) extensions: BTreeMap<String, serde_json::Value>,
}

/// What `Bind` proved about the harness.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoundFact {
    /// The harness's working directory.
    pub(crate) cwd: String,
    /// The lane cgroup recorded.
    pub(crate) cgroup: String,
}

/// What the establish was planned on, as the design's `plans` spells it.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Plans {
    /// The egress plan the probe proved.
    pub(crate) egress: Option<EgressPlan>,
    /// The build the node was pinned to.
    pub(crate) build_pin: String,
    /// The commit the adopted checkout sat at.
    pub(crate) base_commit: String,
    /// Whether that checkout was dirty when adopted.
    pub(crate) dirty: bool,
}

/// One input of the delivery plan, as the row records it before anything is sent.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct PlannedInput {
    /// The stable key the input is sent under.
    pub(crate) key: String,
    /// What it is.
    pub(crate) kind: String,
    /// Whether ingress journals it, so history can confirm it.
    pub(crate) journaled: bool,
}

/// The node-written flags the coordinator keeps beside the sections.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct NodeFlags {
    /// When the reaper acknowledged `begin`.
    pub(crate) begun_at: Option<Secs>,
    /// The hash chain over the contract files and the lease: every head since it was written.
    pub(crate) chain_links: Vec<String>,
    /// The reaper's own state.
    pub(crate) reaper: Option<super::nodefiles::ReaperState>,
    /// The incarnation was swept.
    pub(crate) swept: bool,
    /// The reaper executed a refusal.
    pub(crate) refused: bool,
    /// The last typed outcome.
    pub(crate) last_outcome: Option<String>,
}

/// An ask raised for a human: one, re-raised daily, never auto-closed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Ask {
    /// The incarnation concerned.
    pub(crate) incarnation: String,
    /// Why a human is needed.
    pub(crate) because: String,
}

/// A node report the coordinator did not merge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MergeRefused {
    /// Its revision was not newer than the stored one.
    Stale(StaleRevision),
    /// Its lease names another incarnation: the node's files are not this incarnation's, which
    /// is tamper or a stale directory, never a reading of this lane.
    ForeignLease {
        /// The incarnation the lease names.
        lease_of: String,
    },
}

/// A node report refused because its revision was not newer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StaleRevision {
    /// What the row already has.
    pub(crate) stored: u64,
    /// What the report carried.
    pub(crate) offered: u64,
}

impl Row {
    /// The row as written before the backend is called: what was asked for, nothing observed.
    pub(crate) fn intent(
        incarnation: &str,
        owner: Owner,
        backend: &str,
        requested: &[(Category, u64)],
        policy: &PlacementPolicy,
        now: Secs,
        export: ExportSection,
    ) -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            rule_version: RULE_VERSION,
            incarnation: incarnation.to_owned(),
            establish_op_id: format!("establish:{incarnation}"),
            owner,
            purpose: "#3484 remote-lane-placement".to_owned(),
            backend: backend.to_owned(),
            reservation_id: None,
            session_id: None,
            machine_id: None,
            reservation: ReservationState::Unknown,
            doubt_since: None,
            node: Reachable::Unknown,
            establish: Establish::Intent,
            delivered_at: None,
            late_ready: false,
            teardown_phase: TeardownPhase::None,
            export,
            export_reconciliation: None,
            arming_started: false,
            teardown_disk: DiskState::NotStarted,
            lease: None,
            policy_digest: policy.digest(),
            allocations: requested
                .iter()
                .map(|(category, bytes)| Allocation::at_intent(*category, *bytes))
                .collect(),
            machine: Machine::default(),
            observation: Observation::default(),
            recorded_at: now,
            tombstoned_at: None,
            begun_at: None,
            contract_chain_anchor: String::new(),
            contract_hash_chain: Vec::new(),
            contract_boundary: None,
            contract_reaper: None,
            deliveries: Vec::new(),
            plans: Plans::default(),
            swept: false,
            refused: false,
            last_outcome: None,
            assignment_id: String::new(),
            owner_record: String::new(),
            declared_outputs: Vec::new(),
            contract_anchor: None,
            pinned_policy: None,
            tamper: false,
            bound: None,
            extensions: BTreeMap::new(),
        }
    }

    /// A row for bytes found on a node that no declaration claims. It is keyed by machine and
    /// path, never by boot id, so the same tree read after a reboot is the same row and the same
    /// path on two machines is two rows. The pool is where the bytes were measured, not part of
    /// the key.
    pub(crate) fn unattributed(
        machine_id: &str,
        pool_id: &str,
        path: &str,
        observed: u64,
        policy: &PlacementPolicy,
        now: Secs,
    ) -> Self {
        let owner = Owner {
            kind: UNATTRIBUTED_KIND.to_owned(),
            registry: String::new(),
            agent: String::new(),
            slot: None,
            run_id: None,
        };
        let mut row = Self::intent(
            &format!("unattributed:{machine_id}:{path}"),
            owner,
            "census",
            &[],
            policy,
            now,
            ExportSection::fresh(
                super::channel::Actor {
                    registry: String::new(),
                    lane: String::new(),
                    generation_digest: String::new(),
                },
                super::export::Journal {
                    destination: String::new(),
                    prefix: String::new(),
                    config_digest: String::new(),
                },
            ),
        );
        let mut allocation = Allocation::at_intent(Category::Slot, observed);
        allocation.path = Some(path.to_owned());
        allocation.pool_id = Some(pool_id.to_owned());
        allocation.state = AllocState::Live;
        allocation.attribution = Attribution::Unattributed;
        allocation.referenced = Measured::Bytes(observed);
        allocation.last_known_referenced = Some(observed);
        row.allocations.push(allocation);
        // Nothing was ever asked of the platform for these bytes, so no reservation of ours is
        // known to be held: the row says the platform's answer is unknown, with no id, and
        // `reservation_occupancy` does not count it. Its bytes count on the disk axis.
        row.reservation = ReservationState::Unknown;
        row.reservation_id = None;
        row.establish = Establish::Live;
        row
    }

    /// Serialize, for the row file.
    pub(crate) fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a row serializes")
    }

    /// Load fail-closed: counting depends on every key, so an unknown one is refused, and an
    /// observe-only allocation without a reason does not parse.
    pub(crate) fn from_json(text: &str) -> Result<Self, String> {
        let row: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        // A row written under another schema or counting rule is not counted by this one.
        if row.schema != SCHEMA {
            return Err(format!("unknown row schema {:?}", row.schema));
        }
        if row.rule_version != RULE_VERSION {
            return Err(format!(
                "row counted under rule {}, this build counts under {RULE_VERSION}",
                row.rule_version
            ));
        }
        Ok(row)
    }

    /// Whether the census still counts this row.
    pub(crate) fn active(&self) -> bool {
        self.tombstoned_at.is_none()
    }

    /// The numbers that govern this row: the policy pinned in its contract when it has one, so a
    /// caller's current numbers (a changed configuration, or an absurd figure) neither shorten
    /// nor stretch what the node was told. A row with no contract yet (an intent, bytes found
    /// on a node) is judged by the caller's, whose arithmetic here saturates.
    fn governing<'a>(&'a self, current: &'a PlacementPolicy) -> &'a PlacementPolicy {
        self.pinned_policy.as_ref().unwrap_or(current)
    }

    fn stale(&self, now: Secs, policy: &PlacementPolicy) -> bool {
        self.observation.observed_at != 0
            && now.saturating_sub(self.observation.observed_at) > self.governing(policy).age_limit
    }

    /// Disk occupancy: counted bytes summed over allocations. Zero once tombstoned. Readings older
    /// than `age_limit` are gaps, counted at their last known value.
    pub(crate) fn disk_occupancy(&self, now: Secs, policy: &PlacementPolicy) -> u64 {
        if !self.active() {
            return 0;
        }
        let stale = self.stale(now, policy);
        self.allocations
            .iter()
            .map(|allocation| allocation.counted(stale))
            .sum()
    }

    /// Reservation occupancy: one cap slot while the platform reservation is held or unknown,
    /// whatever the disk reads.
    pub(crate) fn reservation_occupancy(&self) -> u32 {
        match (self.active(), self.reservation) {
            // Bytes found on a node that no declaration claims hold no reservation of ours.
            (true, _) if self.is_unattributed() => 0,
            (true, ReservationState::Held | ReservationState::Unknown) => 1,
            _ => 0,
        }
    }

    /// Whether the row is bytes found on a node with no declaration behind them: every
    /// allocation is path and pool only.
    pub(crate) fn is_unattributed(&self) -> bool {
        // By what the row was found as, never by what a later report says of its allocations: a
        // lane's own held reservation does not stop counting because its allocations read zero.
        self.owner.kind == UNATTRIBUTED_KIND
    }

    /// Merge the node-owned sections, refusing a report whose revision is not newer than the
    /// stored one. A later timestamp never wins over a lower revision.
    pub(crate) fn merge_node(
        &mut self,
        report: NodeSections,
        now: Secs,
    ) -> Result<(), MergeRefused> {
        if let Some(lease) = &report.lease {
            if lease.incarnation != self.incarnation {
                return Err(MergeRefused::ForeignLease {
                    lease_of: lease.incarnation.clone(),
                });
            }
        }
        if report.observation.node_revision <= self.observation.node_revision {
            return Err(MergeRefused::Stale(StaleRevision {
                stored: self.observation.node_revision,
                offered: report.observation.node_revision,
            }));
        }
        self.lease = report.lease;
        self.teardown_phase = report.teardown_phase;
        self.export = report.export;
        self.teardown_disk = report.teardown_disk;
        // The clock offset is the coordinator's own measurement: the node's report does not carry
        // one, and merging must never erase it.
        self.machine = Machine {
            clock_offset: self.machine.clock_offset,
            ..report.machine
        };
        for reading in report.allocations {
            let kept = reading.referenced.bytes().or(reading.last_known_referenced);
            // An allocation is told by its path, which is how the node names it; only one that
            // has no path yet is told by its category, and a second cache is not the first.
            if let Some(slot) = self.allocations.iter_mut().find(|allocation| {
                match (&allocation.path, &reading.path) {
                    (Some(mine), Some(theirs)) => mine == theirs,
                    (None, _) | (_, None) => allocation.category == reading.category,
                }
            }) {
                let face = slot.face_bytes;
                let last = kept.or(slot.last_known_referenced);
                *slot = Allocation {
                    face_bytes: face,
                    last_known_referenced: last,
                    ..reading
                };
            } else {
                self.allocations.push(Allocation {
                    last_known_referenced: kept,
                    ..reading
                });
            }
        }
        self.observation = Observation {
            observed_at: now,
            ..report.observation
        };
        self.node = Reachable::Yes;
        self.recorded_at = now;
        Ok(())
    }

    /// Keep the node-written flags that came with an accepted report.
    pub(crate) fn merge_flags(&mut self, flags: NodeFlags) {
        // The first acknowledgement stands: `begun_at` is when it happened, not when it was read.
        self.begun_at = self.begun_at.or(flags.begun_at);
        self.contract_hash_chain = flags.chain_links;
        self.contract_reaper = flags.reaper;
        self.swept |= flags.swept; // terminal on the node, so terminal here
        self.refused |= flags.refused;
        if flags.last_outcome.is_some() {
            self.last_outcome = flags.last_outcome;
        }
    }

    /// Record the platform's answer. A positive "gone" tombstones the row; an unknown starts the
    /// doubt clock; anything else clears it.
    pub(crate) fn record_platform(&mut self, state: ReservationState, now: Secs) {
        self.reservation = state;
        match state {
            // Nothing was asked of the platform for bytes found with no declaration behind them,
            // so there is no answer to doubt and no clock to start.
            ReservationState::Unknown if self.is_unattributed() => {}
            ReservationState::Unknown => {
                // Before `G` (or `C`, where one was reported) an unknown costs nothing, since the
                // bytes are counted anyway; with no lease known the clock starts at once.
                let floor = self.lease.as_ref().map(|lease| {
                    lease.not_later_than.unwrap_or(lease.guaranteed_until)
                        - self.machine.clock_offset
                });
                if floor.is_none_or(|floor| now >= floor) {
                    self.doubt_since.get_or_insert(now);
                }
            }
            ReservationState::Held => self.doubt_since = None,
            ReservationState::Gone => {
                self.doubt_since = None;
                self.tombstoned_at.get_or_insert(now);
            }
        }
        self.recorded_at = now;
    }

    /// An unknown answer past the doubt budget becomes one ask for a human.
    pub(crate) fn ask(&self, now: Secs, policy: &PlacementPolicy) -> Option<Ask> {
        let since = self.doubt_since?;
        (self.active()
            && !self.is_unattributed()
            && self.reservation == ReservationState::Unknown
            && now.saturating_sub(since) >= self.governing(policy).doubt_budget)
            .then(|| Ask {
                incarnation: self.incarnation.clone(),
                because: format!(
                    "the platform has not answered for {} s; still counted: {} B",
                    now - since,
                    self.disk_occupancy(now, policy)
                ),
            })
    }

    /// A tombstone may be pruned only when no loss report depends on it.
    pub(crate) fn prunable(&self) -> bool {
        !self.active()
            && self.export.remaining.is_empty()
            && self.export_reconciliation.as_ref().is_none_or(|reading| {
                !matches!(
                    reading.channel_holds,
                    ChannelHolds::Some | ChannelHolds::Nothing | ChannelHolds::Unread
                ) && reading.missing.is_empty()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn owner() -> Owner {
        Owner {
            kind: "lane".to_owned(),
            registry: "registry".to_owned(),
            agent: "lane-a".to_owned(),
            slot: Some("slot-a".to_owned()),
            run_id: None,
        }
    }

    fn actor() -> super::super::channel::Actor {
        super::super::channel::Actor {
            registry: "registry".to_owned(),
            lane: "reaper".to_owned(),
            generation_digest: "digest-1".to_owned(),
        }
    }

    fn journal() -> super::super::export::Journal {
        super::super::export::Journal {
            destination: "bucket-0".to_owned(),
            prefix: "journal/inc-1/".to_owned(),
            config_digest: "cfg".to_owned(),
        }
    }

    fn reading(
        holds: ChannelHolds,
        missing: Vec<super::super::export::Remaining>,
    ) -> Reconciliation {
        Reconciliation {
            channel_holds: holds,
            source: Some(ReconSource::Harvested),
            journal_as_of: Some(3),
            read_at: 500,
            finished: true,
            best_operation: None,
            objects: Vec::new(),
            missing,
            newer_unreadable: None,
            rescue: None,
            ask: false,
        }
    }

    fn row() -> Row {
        Row::intent(
            "inc-1",
            owner(),
            "fake",
            &[
                (Category::Slot, 10 * GIB),
                (Category::Cache, 4 * GIB),
                (Category::Contract, 1 << 20),
            ],
            &PlacementPolicy::proposal(),
            100,
            ExportSection::fresh(actor(), journal()),
        )
    }

    fn report(revision: u64, node_time: Secs) -> NodeSections {
        NodeSections {
            lease: None,
            teardown_phase: TeardownPhase::None,
            export: row().export,
            teardown_disk: DiskState::NotStarted,
            allocations: Vec::new(),
            machine: Machine::default(),
            observation: Observation {
                node_revision: revision,
                node_reported_at: node_time,
                observed_at: 0,
            },
        }
    }

    #[test]
    fn intent_row_counts_face_before_any_pool_exists() {
        let policy = PlacementPolicy::proposal();
        let row = row();
        assert!(row
            .allocations
            .iter()
            .all(|a| a.pool_id.is_none() && a.identity == Identity::default()));
        assert_eq!(
            row.disk_occupancy(100, &policy),
            10 * GIB + 4 * GIB + (1 << 20)
        );
        assert_eq!(
            row.reservation_occupancy(),
            1,
            "an unknown reservation holds a cap slot"
        );
    }

    #[test]
    fn reflinked_fake_charges_the_larger_figure() {
        let policy = PlacementPolicy::proposal();
        let mut row = row();
        let slot = &mut row.allocations[0];
        slot.referenced = Measured::Bytes(12 * GIB); // references more than the sidecar's face
        slot.exclusive = Measured::Bytes(GIB); // exclusive is the predicted return, not the charge
        slot.limit_bytes = Some(11 * GIB);
        row.observation.observed_at = 100;
        assert_eq!(
            row.allocations[0].counted(false),
            12 * GIB,
            "max(face, referenced, limit)"
        );
        assert_eq!(
            row.disk_occupancy(100, &policy),
            12 * GIB + 4 * GIB + (1 << 20)
        );
        // A limit above both counts too.
        row.allocations[0].limit_bytes = Some(20 * GIB);
        assert_eq!(row.allocations[0].counted(false), 20 * GIB);
    }

    #[test]
    fn a_gap_never_reads_as_zero() {
        let mut row = row();
        let slot = &mut row.allocations[0];
        slot.referenced = Measured::Gap("node unreachable".to_owned());
        assert_eq!(
            slot.counted(false),
            10 * GIB,
            "no reading ever: counts at face"
        );
        slot.last_known_referenced = Some(13 * GIB);
        assert_eq!(
            slot.counted(false),
            13 * GIB,
            "a gap keeps its last known figure"
        );
        slot.exclusive = Measured::Gap("no qgroup".to_owned());
        assert_eq!(slot.exclusive.bytes(), None);
        assert_ne!(slot.counted(false), 0);
    }

    #[test]
    fn stale_reading_is_a_gap() {
        let policy = PlacementPolicy::proposal();
        let mut row = row();
        row.allocations[0].referenced = Measured::Bytes(30 * GIB);
        row.allocations[0].last_known_referenced = Some(12 * GIB);
        row.observation.observed_at = 1_000;
        let fresh = row.disk_occupancy(1_000 + policy.age_limit, &policy);
        let stale = row.disk_occupancy(1_000 + policy.age_limit + 1, &policy);
        assert_eq!(fresh, 30 * GIB + 4 * GIB + (1 << 20));
        assert_eq!(
            stale,
            12 * GIB + 4 * GIB + (1 << 20),
            "stale: its last known value, not the old reading"
        );
    }

    #[test]
    fn a_reading_is_stale_at_the_pinned_age_limit_whatever_limit_the_caller_names() {
        let policy = PlacementPolicy::proposal();
        let mut row = row();
        row.pinned_policy = Some(policy.clone());
        row.allocations[0].referenced = Measured::Bytes(30 * GIB);
        row.allocations[0].last_known_referenced = Some(12 * GIB);
        row.observation.observed_at = 1_000;
        let mut short = policy.clone();
        short.age_limit = 1;
        let mut huge = policy.clone();
        huge.age_limit = Secs::MAX;
        assert_eq!(
            row.disk_occupancy(1_000 + policy.age_limit, &short),
            30 * GIB + 4 * GIB + (1 << 20),
            "a caller's one-second limit does not make a fresh reading stale"
        );
        assert_eq!(
            row.disk_occupancy(1_000 + policy.age_limit + 1, &huge),
            12 * GIB + 4 * GIB + (1 << 20),
            "a huge limit does not keep a stale one fresh, and nothing overflows"
        );
        // A row with no contract yet is judged by the caller's number.
        row.pinned_policy = None;
        assert_eq!(
            row.disk_occupancy(1_000 + policy.age_limit + 1, &huge),
            30 * GIB + 4 * GIB + (1 << 20)
        );
    }

    #[test]
    fn released_allocation_counts_zero_and_contract_counts_until_the_row_is_gone() {
        let policy = PlacementPolicy::proposal();
        let mut row = row();
        for allocation in &mut row.allocations {
            if allocation.category != Category::Contract {
                allocation.state = AllocState::Released;
            }
        }
        assert_eq!(
            row.disk_occupancy(100, &policy),
            1 << 20,
            "only the contract still counts"
        );
        assert_eq!(
            row.reservation_occupancy(),
            1,
            "the reservation stays counted after a verified delete"
        );
        row.record_platform(ReservationState::Gone, 200);
        assert_eq!(
            row.disk_occupancy(200, &policy),
            0,
            "a tombstone counts nothing"
        );
        assert_eq!(row.reservation_occupancy(), 0);
    }

    #[test]
    fn two_occupancies_are_separate() {
        let policy = PlacementPolicy::proposal();
        let mut row = row();
        row.record_platform(ReservationState::Held, 110);
        for allocation in &mut row.allocations {
            allocation.state = AllocState::Released;
        }
        assert_eq!(row.disk_occupancy(110, &policy), 0);
        assert_eq!(row.reservation_occupancy(), 1);
    }

    #[test]
    fn axes_coexist() {
        let mut row = row();
        row.record_platform(ReservationState::Held, 110);
        row.teardown_disk = DiskState::DeletedVerified;
        row.node = Reachable::No;
        row.export.state = ExportState::Stranded;
        assert_eq!(row.reservation, ReservationState::Held);
        assert_eq!(row.teardown_disk, DiskState::DeletedVerified);
        assert_eq!(row.node, Reachable::No);
        assert_eq!(
            row.export.state,
            ExportState::Stranded,
            "stranded sits beside held"
        );
        let again = Row::from_json(&row.to_json()).unwrap();
        assert_eq!(again, row, "every axis survives a round trip");
    }

    #[test]
    fn platform_held_node_unreachable_has_two_answers() {
        let mut row = row();
        row.record_platform(ReservationState::Held, 110);
        row.node = Reachable::No;
        assert_eq!(
            row.doubt_since, None,
            "an unreachable node never poisons the platform axis"
        );
        row.record_platform(ReservationState::Unknown, 120);
        assert_eq!(row.node, Reachable::No);
        assert_eq!(row.doubt_since, Some(120));
    }

    #[test]
    fn stale_node_revision_is_refused() {
        let mut row = row();
        row.merge_node(report(5, 10_000), 200).unwrap();
        // A later timestamp with an equal or lower revision is a replay or a skewed clock.
        let replay = row.merge_node(report(5, 99_999), 300).unwrap_err();
        assert_eq!(
            replay,
            MergeRefused::Stale(StaleRevision {
                stored: 5,
                offered: 5
            })
        );
        let older = row.merge_node(report(4, 99_999), 300).unwrap_err();
        assert!(matches!(
            older,
            MergeRefused::Stale(StaleRevision { offered: 4, .. })
        ));
        assert_eq!(
            row.observation.node_reported_at, 10_000,
            "the refused report changed nothing"
        );
        row.merge_node(report(6, 1), 400).unwrap();
        assert_eq!(row.observation.node_revision, 6);
        assert_eq!(row.node, Reachable::Yes);
    }

    #[test]
    fn merging_node_sections_never_touches_coordinator_sections() {
        let mut row = row();
        let before = (
            row.owner.clone(),
            row.purpose.clone(),
            row.establish,
            row.policy_digest.clone(),
            row.delivered_at,
        );
        let mut node = report(1, 1);
        node.teardown_phase = TeardownPhase::Quiescing;
        row.merge_node(node, 150).unwrap();
        assert_eq!(row.teardown_phase, TeardownPhase::Quiescing);
        let after = (
            row.owner.clone(),
            row.purpose.clone(),
            row.establish,
            row.policy_digest.clone(),
            row.delivered_at,
        );
        assert_eq!(before, after);
    }

    #[test]
    fn census_row_loads_fail_closed() {
        let row = row();
        let mut value: serde_json::Value = serde_json::from_str(&row.to_json()).unwrap();
        // An unknown top-level key is refused: counting depends on the row.
        value["surprise"] = serde_json::json!(1);
        assert!(Row::from_json(&value.to_string()).is_err());
        // An opaque extensions object round-trips.
        let mut with_extensions = row.clone();
        with_extensions
            .extensions
            .insert("newer-writer".to_owned(), serde_json::json!({"k": [1, 2]}));
        assert_eq!(
            Row::from_json(&with_extensions.to_json()).unwrap(),
            with_extensions
        );
        // An unknown key inside an allocation is refused too.
        let mut value: serde_json::Value = serde_json::from_str(&row.to_json()).unwrap();
        value["allocations"][0]["extra"] = serde_json::json!(true);
        assert!(Row::from_json(&value.to_string()).is_err());
        // So is a row of another schema, or counted under another rule.
        let mut value: serde_json::Value = serde_json::from_str(&row.to_json()).unwrap();
        value["schema"] = serde_json::json!("agentctl-remote-lane-row/v2");
        assert!(Row::from_json(&value.to_string())
            .unwrap_err()
            .contains("schema"));
        let mut value: serde_json::Value = serde_json::from_str(&row.to_json()).unwrap();
        value["rule_version"] = serde_json::json!(RULE_VERSION + 1);
        assert!(Row::from_json(&value.to_string())
            .unwrap_err()
            .contains("rule"));
    }

    #[test]
    fn observe_only_without_a_reason_fails_to_load() {
        let mut row = row();
        row.allocations[1].enforcement = Enforcement::ObserveOnly {
            reason: "no quota on this node".to_owned(),
            expires: 5_000,
        };
        assert_eq!(Row::from_json(&row.to_json()).unwrap(), row);
        let mut value: serde_json::Value = serde_json::from_str(&row.to_json()).unwrap();
        value["allocations"][1]["enforcement"]["observe_only"]
            .as_object_mut()
            .unwrap()
            .remove("reason");
        assert!(Row::from_json(&value.to_string()).is_err());
    }

    #[test]
    fn doubt_becomes_one_ask_and_never_closes_itself() {
        let policy = PlacementPolicy::proposal();
        let mut row = row();
        row.record_platform(ReservationState::Unknown, 1_000);
        assert!(row.ask(1_000 + policy.doubt_budget - 1, &policy).is_none());
        let ask = row.ask(1_000 + policy.doubt_budget, &policy).unwrap();
        assert_eq!(ask.incarnation, "inc-1");
        // A repeated unknown keeps the original clock, so asking does not reset it.
        row.record_platform(ReservationState::Unknown, 1_000 + policy.doubt_budget);
        assert_eq!(row.doubt_since, Some(1_000));
        assert!(row.ask(1_000 + 5 * policy.doubt_budget, &policy).is_some());
        assert!(row.active(), "silence never closes a row");
    }

    #[test]
    fn gone_is_a_tombstone_and_a_loss_report_is_never_pruned() {
        let mut row = row();
        row.export.remaining.push(super::super::export::Remaining {
            output_id: Some("evidence".to_owned()),
            name: "quota-exceeded".to_owned(),
            detail: "evidence/trace.bin".to_owned(),
        });
        row.record_platform(ReservationState::Gone, 500);
        assert!(!row.active());
        assert_eq!(row.tombstoned_at, Some(500));
        assert!(!row.prunable(), "remaining objects are the loss report");
        row.export.remaining.clear();
        assert!(row.prunable());
        row.export_reconciliation = Some(reading(ChannelHolds::Some, Vec::new()));
        assert!(
            !row.prunable(),
            "a channel holding less than declared is a loss report too"
        );
        row.export_reconciliation = Some(reading(ChannelHolds::Unread, Vec::new()));
        assert!(!row.prunable(), "an unread channel is a loss report too");
        row.export_reconciliation = Some(reading(ChannelHolds::All, Vec::new()));
        assert!(row.prunable());
        let gap = super::super::export::Remaining {
            output_id: None,
            name: "lost-with-node".to_owned(),
            detail: "tree:x".to_owned(),
        };
        row.export_reconciliation = Some(reading(ChannelHolds::All, vec![gap]));
        assert!(
            !row.prunable(),
            "a missing entry is a loss report even beside `all`"
        );
    }
}
