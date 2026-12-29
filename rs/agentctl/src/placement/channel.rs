//! The exported-outputs channel, in the shapes its own code has (design section 8): `mb
//! assignment export` with one id per attempt, `export-status` by operation, and the
//! `export-operations` listing. The fake below is what the first slice tests against; it builds
//! these shapes and extends none of them.
//!
//! The door runs on the node, beside the slot it collects from. It reads the files the
//! assignment declares, so a request carries no declared outputs: the fake reads them through an
//! [`OutputFiles`] view of the node.

use super::clock::{Clock, ManualClock};
use super::types::Secs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// How far a sent `at` may sit from the CLI's own clock, in seconds, before the CLI refuses.
pub(crate) const AT_BOUND: Secs = 300;
/// The receipt refusal for a reused id whose frame is unchanged.
pub(crate) const SPENT_NAME: &str = "export-operation-spent";
/// The text a channel error carries when the store has no such assignment: the part before the
/// id and the part after it. The design pins a pattern, not a whole string.
pub(crate) const UNKNOWN_BEFORE: &str = "no assignment ";
/// See [`UNKNOWN_BEFORE`].
pub(crate) const UNKNOWN_AFTER: &str = " in this store;";

/// What a declared output is. A remote declaration permits `large-evidence` and one
/// `rescue-bundle`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum OutputKind {
    /// Text the lane coordinates with; the channel keeps it in the tree, on the node.
    CoordinationText,
    /// Small text; refused by the door for a remote lane.
    SmallText,
    /// Large evidence.
    LargeEvidence,
    /// The rescue of unpushed work.
    RescueBundle,
}

/// One declaration of the assignment: what the export collects.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct DeclaredOutput {
    /// The channel's own name for it.
    pub(crate) output_id: String,
    /// Relative to the slot root the export is given.
    pub(crate) path: String,
    /// Its kind.
    pub(crate) kind: OutputKind,
}

/// The identity an export is made under: registry, lane and generation digest.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub(crate) struct Actor {
    /// The registry.
    pub(crate) registry: String,
    /// The lane.
    pub(crate) lane: String,
    /// The generation digest, which only travels with a call.
    pub(crate) generation_digest: String,
}

/// Whether the export must carry a rescue.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RescueRequirement {
    /// A bundle, or the proof of an empty one. Teardown always sets this.
    Required,
    /// No rescue is asked for.
    NotRequired,
}

/// The proof of a clean lane, sent instead of a bundle.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct EmptyRescue {
    /// HEAD.
    pub(crate) head: String,
    /// The upstream compared against.
    pub(crate) upstream: String,
    /// Commits ahead of it.
    pub(crate) ahead: u32,
    /// Commits behind it.
    pub(crate) behind: u32,
    /// `git status --porcelain=v2` text; empty when clean.
    pub(crate) porcelain_status: String,
    /// Local refs whose commits the upstream lacks.
    pub(crate) unpushed_refs: Vec<String>,
    /// Stash entries.
    pub(crate) stash_entries: u32,
    /// When the lane was frozen, in the node clock.
    pub(crate) quiesced_at: Secs,
    /// When the proof was read.
    pub(crate) captured_at: Secs,
}

/// One export attempt, as the channel takes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExportRequest {
    /// One attempt: `export:<incarnation>:<n>`.
    pub(crate) op: String,
    /// The root the declared outputs are collected under: the incarnation root.
    pub(crate) slot_root: String,
    /// The commit the lane produced, read after this window's quiesce.
    pub(crate) commit: String,
    /// The opaque name the lane's quota rides on.
    pub(crate) owner_record: String,
    /// Required; one value for the whole incarnation.
    pub(crate) expires_at: Secs,
    /// Always the required value for teardown.
    pub(crate) rescue: RescueRequirement,
    /// The proof of a clean lane, when there is no bundle.
    pub(crate) empty_rescue: Option<EmptyRescue>,
    /// The window's start.
    pub(crate) t0: Secs,
    /// The window's quiesce budget.
    pub(crate) quiesce_seconds: Secs,
    /// The window's export budget.
    pub(crate) export_seconds: Secs,
    /// The node clock, as the caller read it.
    pub(crate) at: Secs,
    /// The identity the call is made under.
    pub(crate) actor: Actor,
    /// Always omitted by the reaper.
    pub(crate) expected_claim_generation: Option<u64>,
}

impl ExportRequest {
    /// What a reused id must repeat for a spent answer to be a receipt and not an error.
    fn frame(&self, declared: &[DeclaredOutput]) -> String {
        let mut declared = declared.to_vec();
        declared.sort_by(|a, b| a.output_id.cmp(&b.output_id));
        serde_json::to_string(&(
            &self.commit,
            &self.owner_record,
            self.expires_at,
            self.rescue,
            &self.slot_root,
            &declared,
        ))
        .expect("a frame serializes")
    }

    /// The frame plus the assignment, the actor and the claim generation.
    fn fingerprint(&self, assignment_id: &str, declared: &[DeclaredOutput]) -> String {
        serde_json::to_string(&(
            self.frame(declared),
            assignment_id,
            &self.actor,
            self.expected_claim_generation,
        ))
        .expect("a fingerprint serializes")
    }

    /// The deadline the window carries.
    pub(crate) fn deadline(&self) -> Secs {
        self.t0 + self.quiesce_seconds + self.export_seconds
    }
}

/// Where an exported object went: a store tag and a locator.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub(crate) struct Destination {
    /// `tree`, `cold` (a scheme the channel still spells but never mints), `local-only` or
    /// `manifold`.
    pub(crate) store: String,
    /// Where in that store.
    pub(crate) locator: String,
}

impl Destination {
    /// The label form (`tree:...`).
    pub(crate) fn label(&self) -> String {
        format!("{}:{}", self.store, self.locator)
    }

    /// Only `manifold` leaves the node, judged by exact match on the tag: an unknown, missing or
    /// malformed tag fails closed as on-node, and no substring of a locator can pass.
    pub(crate) fn off_node(&self) -> bool {
        self.store == "manifold"
    }
}

/// One object the channel holds for an operation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExportedEntry {
    /// The declaration it satisfies.
    pub(crate) output_id: String,
    /// Its kind.
    pub(crate) kind: OutputKind,
    /// The commit the export was made at.
    pub(crate) commit: String,
    /// The hash the channel computed.
    pub(crate) sha256: String,
    /// Its size.
    pub(crate) bytes: u64,
    /// Where it went.
    pub(crate) destination: Destination,
    /// When it is kept until.
    pub(crate) expires_at: Secs,
    /// The owner record.
    pub(crate) owner: String,
}

/// One thing the channel did not hold.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct RefusedEntry {
    /// The declaration, when the refusal concerns one; `None` for a request-level code.
    pub(crate) output_id: Option<String>,
    /// The code.
    pub(crate) name: String,
    /// Words.
    pub(crate) detail: String,
}

/// The three answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReceiptStatus {
    /// Every declaration is held and the rescue is present or proven empty.
    Exported,
    /// Nothing was taken.
    Refused,
    /// Some objects are held and some are not.
    Partial,
}

/// What a call answers, short of an error.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExportReceipt {
    /// The assignment.
    pub(crate) assignment_id: String,
    /// The attempt id.
    pub(crate) operation_id: String,
    /// The answer.
    pub(crate) status: ReceiptStatus,
    /// Only `exported` allows a delete.
    pub(crate) teardown_allowed: bool,
    /// Held.
    pub(crate) exported: Vec<ExportedEntry>,
    /// Not held.
    pub(crate) refused: Vec<RefusedEntry>,
    /// The accepted proof of a clean lane.
    pub(crate) empty_rescue: Option<EmptyRescue>,
    /// The window's deadline.
    pub(crate) deadline: Option<Secs>,
    /// The sentence about undeclared bytes.
    pub(crate) undeclared: String,
    /// The sentence about cold storage, which a check must never read.
    pub(crate) cold_storage: String,
}

/// What the channel holds for an operation now, with its destinations re-read.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExportStatusReport {
    /// The attempt id.
    pub(crate) operation_id: String,
    /// The assignment, when the operation was framed.
    pub(crate) assignment_id: Option<String>,
    /// The answer, as of now.
    pub(crate) status: ReceiptStatus,
    /// Only `exported` allows a delete.
    pub(crate) teardown_allowed: bool,
    /// Held now.
    pub(crate) exported: Vec<ExportedEntry>,
    /// Not held now.
    pub(crate) remaining: Vec<RefusedEntry>,
    /// The accepted proof of a clean lane.
    pub(crate) empty_rescue: Option<EmptyRescue>,
    /// The sentence about cold storage.
    pub(crate) cold_storage: String,
}

/// The listing of an assignment's operations, one locked snapshot, journal order.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct OperationsReport {
    /// The assignment.
    pub(crate) assignment_id: String,
    /// The prefix asked for.
    pub(crate) op_prefix: String,
    /// Every framed operation under it.
    pub(crate) operations: Vec<ExportStatusReport>,
}

/// What can go wrong other than a receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ChannelError {
    /// A reused id whose frame differs: the general spent-operation error.
    SpentOperation(String),
    /// A sent `at` more than [`AT_BOUND`] from the CLI's clock; raised before the store is
    /// touched, so the id is unspent.
    AtOutsideClockBound,
    /// The store has no such assignment.
    UnknownAssignment(String),
    /// Anything else: an unreadable store, an expired credential, an actor not authorized.
    Other(String),
    /// The caller's limit ran out while the call was running and the client gave up on it: what
    /// the door did before then (framed the operation, landed objects) is unknown to the caller.
    Abandoned,
}

/// The text of the unknown-assignment error for `id`.
pub(crate) fn unknown_assignment_text(id: &str) -> String {
    format!("{UNKNOWN_BEFORE}{id}{UNKNOWN_AFTER} run `mb assignment create` first")
}

/// Whether `text` is the unknown-assignment error for `id`: the pinned pattern, with the id
/// between its two halves.
pub(crate) fn is_unknown_assignment(text: &str, id: &str) -> bool {
    text.starts_with(&format!("{UNKNOWN_BEFORE}{id}{UNKNOWN_AFTER}"))
}

/// The identity the channel runs under: the node credential, as far as the door cares. It is
/// minted for one incarnation, one assignment, one slot root and the one object prefix the
/// channel was configured with, and the door refuses anything outside that set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Auth {
    /// When the credential stops working, in the node clock.
    pub(crate) expires: Secs,
    /// The incarnation it is scoped to: it frames and lists only that incarnation's operations,
    /// and the quotas it spends are that incarnation's own.
    pub(crate) incarnation: String,
    /// The assignment it is bound to: no other assignment's operations can be framed, listed or
    /// read with it.
    pub(crate) assignment_id: String,
    /// The root it collects under: a request naming another root is refused.
    pub(crate) slot_root: String,
    /// Where it may land objects: a destination outside it is refused for that entry. The
    /// objects themselves are content-addressed under the one configured prefix, shared by
    /// every incarnation, which is what lets a held object be deduplicated.
    pub(crate) object_prefix: String,
}

impl Auth {
    /// The prefix every operation this credential may frame or list starts with.
    fn scope(&self) -> String {
        format!("export:{}:", self.incarnation)
    }
}

/// The object prefix a credential is minted for, from the channel's configured cold home.
pub(crate) fn object_prefix_of(home: &ColdHome) -> String {
    match home {
        ColdHome::Local { cold_root } => format!("{cold_root}/"),
        ColdHome::Manifold { bucket, prefix } => format!("{bucket}/{prefix}/"),
    }
}

/// The channel. Every call that can hang carries the monotonic seconds the caller has left; a
/// call that runs past them is abandoned by its client and answers [`ChannelError::Abandoned`].
pub(crate) trait OutputsChannel {
    /// One export attempt, abandoned after `limit` monotonic seconds.
    fn export_within(
        &mut self,
        auth: &Auth,
        assignment_id: &str,
        request: &ExportRequest,
        limit: Secs,
    ) -> Result<ExportReceipt, ChannelError>;
    /// What an operation holds now; an id never seen reads refused with nothing held. A read the
    /// credential makes: an expired one cannot, nor can one read an operation outside its
    /// incarnation or framed under another assignment.
    fn export_status(&self, auth: &Auth, op: &str) -> Result<ExportStatusReport, ChannelError>;
    /// Every framed operation of an assignment under a prefix, abandoned after `limit`
    /// monotonic seconds.
    fn export_operations_within(
        &self,
        auth: &Auth,
        assignment_id: &str,
        op_prefix: &str,
        limit: Secs,
    ) -> Result<OperationsReport, ChannelError>;
}

/// What the door sees of one file under the slot root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileFacts {
    /// Size.
    pub(crate) bytes: u64,
    /// Content hash.
    pub(crate) sha256: String,
    /// A rescue bundle that does not verify.
    pub(crate) malformed: bool,
    /// The path leaves the slot root, or a link stands on the way: the door follows no links.
    pub(crate) escapes: bool,
}

/// The node's files, as the door reads them.
pub(crate) trait OutputFiles {
    /// Whether the slot root exists.
    fn root_exists(&self, slot_root: &str) -> bool;
    /// One declared file, when it exists.
    fn facts(&self, slot_root: &str, rel: &str) -> Option<FileFacts>;
}

/// The channel's single cold home.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum ColdHome {
    /// Objects stay on the node.
    Local {
        /// Where.
        cold_root: String,
    },
    /// Objects at `<bucket>/<prefix>/<sha256>`; the prefix has no trailing slash.
    Manifold {
        /// The bucket.
        bucket: String,
        /// The prefix.
        prefix: String,
    },
}

/// The outputs channel's configuration, read by the adapter and handed to preflight: what
/// preflight judges and no more.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChannelConfig {
    /// The cold home.
    pub(crate) cold_home: ColdHome,
    /// A client that lands cold objects, not one that refuses them by name.
    pub(crate) manifold_client: bool,
}

impl ChannelConfig {
    /// The digest the row records: the sha256 of the canonical serialization, nothing else.
    pub(crate) fn digest(&self) -> String {
        hex(&Sha256::digest(
            serde_json::to_vec(self).expect("a config serializes"),
        ))
    }
}

/// The quotas the store is initialised with.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Quotas {
    /// Evidence bytes.
    pub(crate) evidence: u64,
    /// Salvage bytes, for the rescue bundle.
    pub(crate) salvage: u64,
    /// Coordination text bytes.
    pub(crate) coordination: u64,
}

/// What `mb assignment init` takes besides the cold home and the coordinator lanes. The design
/// judges none of it; the fake records it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct StoreSeed {
    /// The store's partition.
    pub(crate) partition: String,
    /// The outputs tree.
    pub(crate) outputs_tree: String,
    /// The quotas.
    pub(crate) quotas: Quotas,
}

impl StoreSeed {
    /// A seed the fake accepts.
    pub(crate) fn proposal() -> Self {
        Self {
            partition: "remote-lanes".to_owned(),
            outputs_tree: "ignored/experiments/remote".to_owned(),
            quotas: Quotas {
                evidence: 8 << 30,
                salvage: 2 << 30,
                coordination: 1 << 20,
            },
        }
    }
}

struct Assignment {
    declared: Vec<DeclaredOutput>,
}

struct OpRecord {
    assignment_id: String,
    fingerprint: String,
    receipt: ExportReceipt,
}

struct Held {
    expires_at: Secs,
}

/// An in-memory channel with programmable behaviour.
pub(crate) struct FakeChannel {
    config: ChannelConfig,
    files: Box<dyn OutputFiles>,
    clock: ManualClock,
    seeded: Option<(StoreSeed, Vec<(String, String)>)>,
    assignments: BTreeMap<String, Assignment>,
    ops: Vec<(String, OpRecord)>,
    held: BTreeMap<(String, String), Held>,
    charged: BTreeMap<(String, OutputKind), u64>,
    /// Destinations that read back as unavailable: a transient Manifold failure.
    pub(crate) unreadable: BTreeSet<String>,
    /// The bucket cannot be reached: objects headed there are refused by name.
    pub(crate) bucket_unreachable: bool,
    /// Stop taking objects after this many land in one call.
    pub(crate) stop_after: Option<usize>,
    /// Frame the operation, then fail with this text (the door may fail after framing).
    pub(crate) fail_after_framing: Option<String>,
    /// Clocks that move forward by `export_takes` on every call, so an export can be long.
    pub(crate) clocks: Vec<ManualClock>,
    /// Clocks that step BACK by `export_takes` on every call (a wall clock that was corrected).
    pub(crate) clocks_back: Vec<ManualClock>,
    /// The caller stalls this long between reading `at` and the door running: every clock moves
    /// before the bound is judged, with no step in any of them.
    pub(crate) stall_before_call: Secs,
    /// How long one call takes on those clocks.
    pub(crate) export_takes: Secs,
    /// How long listing the operations takes on those clocks.
    pub(crate) listing_takes: Secs,
    /// Calls that got past the clock bound.
    pub(crate) calls: u32,
    /// The monotonic limit every export call was made under, in order.
    pub(crate) limits: Vec<Secs>,
    /// The call that just ran took longer than its limit.
    ran_past_limit: bool,
    /// Objects that landed for the first time.
    pub(crate) puts: u32,
    /// Replace every kind's quota with this many bytes.
    pub(crate) quota_override: Option<u64>,
    /// Refuse every object with this name.
    pub(crate) refuse_all: Option<String>,
    /// The channel's counter is ahead of the row: answer this many calls as a spent receipt.
    pub(crate) force_spent: u32,
    /// Answer this many calls with the general spent-operation error.
    pub(crate) force_spent_error: u32,
    /// The channel's own clock runs this far from the node's.
    pub(crate) skew: Secs,
    /// Report a hash that is not the one the manifest has.
    pub(crate) lie_hash: bool,
    /// Leave these outputs out of both lists of the receipt: a defective channel that forgets
    /// to account for one.
    pub(crate) omit: BTreeSet<String>,
    /// Every request that reached the door, in order, with the credential it ran under.
    pub(crate) requests: Vec<(ExportRequest, Auth)>,
    /// The sentence the door says about bytes it did not collect, when it is not the usual one.
    pub(crate) undeclared_text: Option<String>,
}

impl FakeChannel {
    /// A channel over `files`, reading `clock` as its own.
    pub(crate) fn new(
        config: ChannelConfig,
        files: Box<dyn OutputFiles>,
        clock: ManualClock,
    ) -> Self {
        Self {
            config,
            files,
            clock,
            seeded: None,
            assignments: BTreeMap::new(),
            ops: Vec::new(),
            held: BTreeMap::new(),
            charged: BTreeMap::new(),
            unreadable: BTreeSet::new(),
            bucket_unreachable: false,
            stop_after: None,
            fail_after_framing: None,
            clocks: Vec::new(),
            clocks_back: Vec::new(),
            stall_before_call: 0,
            export_takes: 0,
            listing_takes: 0,
            calls: 0,
            limits: Vec::new(),
            ran_past_limit: false,
            puts: 0,
            quota_override: None,
            refuse_all: None,
            force_spent: 0,
            force_spent_error: 0,
            skew: 0,
            lie_hash: false,
            omit: BTreeSet::new(),
            requests: Vec::new(),
            undeclared_text: None,
        }
    }

    /// `mb init` and `mb assignment init`: the store's configuration. The cold home is the
    /// channel's configured one; asking for another is refused, as is a missing coordinator.
    pub(crate) fn init_store(
        &mut self,
        seed: StoreSeed,
        coordinator_lanes: Vec<(String, String)>,
        cold_home: &ColdHome,
    ) -> Result<(), String> {
        if *cold_home != self.config.cold_home {
            return Err("store-init-refused: the cold home differs from the channel's".to_owned());
        }
        self.seeded = Some((seed, coordinator_lanes));
        Ok(())
    }

    /// `mb assignment create`.
    pub(crate) fn create_assignment(
        &mut self,
        assignment_id: &str,
        declared: Vec<DeclaredOutput>,
    ) -> Result<(), String> {
        if self.seeded.is_none() {
            return Err("the store is not initialised".to_owned());
        }
        self.assignments
            .insert(assignment_id.to_owned(), Assignment { declared });
        Ok(())
    }

    /// The declarations the store holds for an assignment.
    pub(crate) fn read_assignment(&self, assignment_id: &str) -> Option<Vec<DeclaredOutput>> {
        self.assignments
            .get(assignment_id)
            .map(|assignment| assignment.declared.clone())
    }

    /// Drop the coordinator lanes the store was seeded with, so that no actor is authorized: the
    /// door then answers every call with `actor-not-authorized`.
    pub(crate) fn unauthorize_every_actor(&mut self) {
        if let Some((_, lanes)) = self.seeded.as_mut() {
            lanes.clear();
        }
    }

    /// The coordinator lanes the store was seeded with, when it was seeded.
    pub(crate) fn seeded_lanes(&self) -> Option<&[(String, String)]> {
        self.seeded.as_ref().map(|(_, lanes)| lanes.as_slice())
    }

    /// Lose the store, as a node whose checkout did not survive does.
    pub(crate) fn lose_store(&mut self) {
        self.seeded = None;
        self.assignments.clear();
        // The operation frames lived in the same store; the objects, in the cold home, did not.
        self.ops.clear();
    }

    /// Remove a destination from the cold store, as a prune does.
    pub(crate) fn prune(&mut self, locator: &str) {
        self.held
            .retain(|(_, held_locator), _| held_locator != locator);
    }

    /// Whether `op` was framed.
    pub(crate) fn framed(&self, op: &str) -> bool {
        self.ops.iter().any(|(id, _)| id == op)
    }

    pub(crate) fn destination_for(
        &self,
        kind: OutputKind,
        sha256: &str,
    ) -> Result<Destination, RefusedEntry> {
        let refuse = |name: &str, detail: &str| RefusedEntry {
            output_id: None,
            name: name.to_owned(),
            detail: detail.to_owned(),
        };
        match kind {
            OutputKind::CoordinationText => Ok(Destination {
                store: "tree".to_owned(),
                locator: format!("coordination/{sha256}"),
            }),
            OutputKind::SmallText => Err(refuse("kind-refused", "small text is not collected")),
            OutputKind::LargeEvidence | OutputKind::RescueBundle => match &self.config.cold_home {
                ColdHome::Local { cold_root } => Ok(Destination {
                    store: "local-only".to_owned(),
                    locator: format!("{cold_root}/{sha256}"),
                }),
                ColdHome::Manifold { bucket, prefix } => {
                    if !self.config.manifold_client {
                        Err(refuse(
                            "manifold-client-refused",
                            "no client lands cold objects",
                        ))
                    } else if self.bucket_unreachable {
                        Err(refuse("destination-unreachable", bucket))
                    } else {
                        Ok(Destination {
                            store: "manifold".to_owned(),
                            locator: format!("{bucket}/{prefix}/{sha256}"),
                        })
                    }
                }
            },
        }
    }

    fn quota_for(&self, kind: OutputKind) -> u64 {
        if let Some(limit) = self.quota_override {
            return limit;
        }
        let Some((seed, _)) = &self.seeded else {
            return 0;
        };
        match kind {
            OutputKind::RescueBundle => seed.quotas.salvage,
            OutputKind::CoordinationText | OutputKind::SmallText => seed.quotas.coordination,
            OutputKind::LargeEvidence => seed.quotas.evidence,
        }
    }

    fn still_held(&self, entry: &ExportedEntry) -> bool {
        !self.unreadable.contains(&entry.destination.locator)
            && self
                .held
                .contains_key(&(entry.sha256.clone(), entry.destination.locator.clone()))
    }

    fn report(&self, record: &OpRecord, op: &str) -> ExportStatusReport {
        let receipt = &record.receipt;
        let declared = self
            .assignments
            .get(&record.assignment_id)
            .map(|assignment| assignment.declared.clone())
            .unwrap_or_default();
        let exported: Vec<ExportedEntry> = receipt
            .exported
            .iter()
            .filter(|entry| self.still_held(entry))
            .cloned()
            .collect();
        let mut remaining: Vec<RefusedEntry> = Vec::new();
        for output in &declared {
            let held = exported
                .iter()
                .any(|entry| entry.output_id == output.output_id);
            let settled_empty =
                output.kind == OutputKind::RescueBundle && receipt.empty_rescue.is_some();
            if held || settled_empty {
                continue;
            }
            let earlier = receipt
                .refused
                .iter()
                .find(|entry| entry.output_id.as_deref() == Some(&output.output_id));
            remaining.push(earlier.cloned().unwrap_or(RefusedEntry {
                output_id: Some(output.output_id.clone()),
                name: "output-not-held".to_owned(),
                detail: "the destination no longer holds it".to_owned(),
            }));
        }
        for entry in &receipt.refused {
            if entry.output_id.is_none() && entry.name != SPENT_NAME {
                remaining.push(entry.clone());
            }
        }
        let status = match (
            remaining.is_empty(),
            exported.is_empty() && receipt.empty_rescue.is_none(),
        ) {
            (true, _) => ReceiptStatus::Exported,
            (false, true) => ReceiptStatus::Refused,
            (false, false) => ReceiptStatus::Partial,
        };
        ExportStatusReport {
            operation_id: op.to_owned(),
            assignment_id: Some(record.assignment_id.clone()),
            status,
            teardown_allowed: status == ReceiptStatus::Exported,
            exported,
            remaining,
            empty_rescue: receipt.empty_rescue.clone(),
            cold_storage: receipt.cold_storage.clone(),
        }
    }

    fn refused_receipt(
        &self,
        assignment_id: &str,
        request: &ExportRequest,
        refused: Vec<RefusedEntry>,
    ) -> ExportReceipt {
        ExportReceipt {
            assignment_id: assignment_id.to_owned(),
            operation_id: request.op.clone(),
            status: ReceiptStatus::Refused,
            teardown_allowed: false,
            exported: Vec::new(),
            refused,
            empty_rescue: None,
            deadline: Some(request.deadline()),
            undeclared: self
                .undeclared_text
                .clone()
                .unwrap_or_else(|| UNDECLARED.to_owned()),
            cold_storage: COLD_SENTENCE.to_owned(),
        }
    }
}

/// The receipt's sentence about bytes the outputs did not declare.
pub(crate) const UNDECLARED: &str = "undeclared bytes under the slot stay behind and die with it";
/// A sentence a check must never read: it can say "cold" about an object that is on the node.
pub(crate) const COLD_SENTENCE: &str = "objects are in cold storage";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl FakeChannel {
    /// An export with no client limit: for the tests of the door itself, which are not about
    /// how long a caller will wait.
    pub(crate) fn export(
        &mut self,
        auth: &Auth,
        assignment_id: &str,
        request: &ExportRequest,
    ) -> Result<ExportReceipt, ChannelError> {
        self.export_within(auth, assignment_id, request, Secs::MAX / 4)
    }

    /// A listing with no client limit.
    pub(crate) fn export_operations(
        &self,
        auth: &Auth,
        assignment_id: &str,
        op_prefix: &str,
    ) -> Result<OperationsReport, ChannelError> {
        self.export_operations_within(auth, assignment_id, op_prefix, Secs::MAX / 4)
    }
}

impl FakeChannel {
    /// The door's own work for one export, at full effect: the caller's limit only decides how
    /// long the call takes on the clocks and whether the client then gives up on it.
    fn export_inner(
        &mut self,
        auth: &Auth,
        assignment_id: &str,
        request: &ExportRequest,
        limit: Secs,
    ) -> Result<ExportReceipt, ChannelError> {
        // The client's limit runs from before the stall, so the stall is debited from it first.
        // A stall that eats the whole limit is a call the client killed before the door ran: the
        // clocks moved by the limit and nothing was framed or landed.
        let stall = self.stall_before_call;
        if stall > 0 && stall >= limit {
            for clock in &self.clocks {
                clock.advance(limit.max(0));
            }
            return Err(ChannelError::Abandoned);
        }
        for clock in &self.clocks {
            clock.advance(stall);
        }
        // The CLI's own bound comes first, before the store is touched.
        if (request.at - (self.clock.now() + self.skew)).abs() > AT_BOUND {
            return Err(ChannelError::AtOutsideClockBound);
        }
        self.calls += 1;
        self.requests.push((request.clone(), auth.clone()));
        // The call takes `export_takes` on every clock, or until the client's limit when that
        // comes first: it is killed there, with whatever it had done left done.
        let work_left = (limit - stall).max(0);
        let spent = self.export_takes.min(work_left);
        self.ran_past_limit = self.export_takes > work_left;
        // A call killed part-way had landed part of its work: the share of the outputs that the
        // time it had covers, in declaration order, and no more.
        let land_cap = self.ran_past_limit.then_some((spent, self.export_takes));
        for clock in &self.clocks {
            clock.advance(spent);
        }
        for clock in &self.clocks_back {
            clock.advance(-spent);
        }
        if self.clock.now() >= auth.expires {
            return Err(ChannelError::Other("credential-expired".to_owned()));
        }
        if !request.op.starts_with(&auth.scope())
            || assignment_id != auth.assignment_id
            || request.slot_root != auth.slot_root
        {
            return Err(ChannelError::Other("credential-out-of-scope".to_owned()));
        }
        let Some((_, lanes)) = &self.seeded else {
            return Err(ChannelError::UnknownAssignment(unknown_assignment_text(
                assignment_id,
            )));
        };
        let Some(assignment) = self.assignments.get(assignment_id) else {
            return Err(ChannelError::UnknownAssignment(unknown_assignment_text(
                assignment_id,
            )));
        };
        if !lanes.iter().any(|(registry, lane)| {
            *registry == request.actor.registry && *lane == request.actor.lane
        }) {
            return Err(ChannelError::Other("actor-not-authorized".to_owned()));
        }
        let declared = assignment.declared.clone();
        if self.force_spent_error > 0 {
            self.force_spent_error -= 1;
            return Err(ChannelError::SpentOperation(format!(
                "operation {} was already used with a different frame",
                request.op
            )));
        }
        if self.force_spent > 0 {
            self.force_spent -= 1;
            return Ok(self.refused_receipt(
                assignment_id,
                request,
                vec![RefusedEntry {
                    output_id: None,
                    name: SPENT_NAME.to_owned(),
                    detail: "the id was already used".to_owned(),
                }],
            ));
        }
        let fingerprint = request.fingerprint(assignment_id, &declared);
        if let Some((_, record)) = self.ops.iter().find(|(id, _)| *id == request.op) {
            if record.fingerprint != fingerprint {
                return Err(ChannelError::SpentOperation(format!(
                    "operation {} was already used with a different frame",
                    request.op
                )));
            }
            return Ok(self.refused_receipt(
                assignment_id,
                request,
                vec![RefusedEntry {
                    output_id: None,
                    name: SPENT_NAME.to_owned(),
                    detail: "the id was already used".to_owned(),
                }],
            ));
        }
        let receipt = self.collect(auth, assignment_id, request, &declared, land_cap);
        self.ops.push((
            request.op.clone(),
            OpRecord {
                assignment_id: assignment_id.to_owned(),
                fingerprint,
                receipt: receipt.clone(),
            },
        ));
        if let Some(text) = self.fail_after_framing.clone() {
            return Err(ChannelError::Other(text));
        }
        Ok(receipt)
    }
}

impl OutputsChannel for FakeChannel {
    fn export_within(
        &mut self,
        auth: &Auth,
        assignment_id: &str,
        request: &ExportRequest,
        limit: Secs,
    ) -> Result<ExportReceipt, ChannelError> {
        self.limits.push(limit);
        let result = self.export_inner(auth, assignment_id, request, limit);
        if std::mem::take(&mut self.ran_past_limit) {
            // The client killed the call at its limit. The door had begun: whatever it did stays
            // done, and the caller is told only that it gave up.
            return Err(ChannelError::Abandoned);
        }
        result
    }

    fn export_status(&self, auth: &Auth, op: &str) -> Result<ExportStatusReport, ChannelError> {
        if self.clock.now() >= auth.expires {
            return Err(ChannelError::Other("credential-expired".to_owned()));
        }
        if !op.starts_with(&auth.scope()) {
            return Err(ChannelError::Other("credential-out-of-scope".to_owned()));
        }
        Ok(match self.ops.iter().find(|(id, _)| id == op) {
            Some((_, record)) if record.assignment_id != auth.assignment_id => {
                return Err(ChannelError::Other("credential-out-of-scope".to_owned()));
            }
            Some((_, record)) => self.report(record, op),
            None => ExportStatusReport {
                operation_id: op.to_owned(),
                assignment_id: None,
                status: ReceiptStatus::Refused,
                teardown_allowed: false,
                exported: Vec::new(),
                remaining: Vec::new(),
                empty_rescue: None,
                cold_storage: COLD_SENTENCE.to_owned(),
            },
        })
    }

    fn export_operations_within(
        &self,
        auth: &Auth,
        assignment_id: &str,
        op_prefix: &str,
        limit: Secs,
    ) -> Result<OperationsReport, ChannelError> {
        for clock in &self.clocks {
            clock.advance(self.listing_takes.min(limit.max(0)));
        }
        if self.listing_takes > limit {
            return Err(ChannelError::Abandoned);
        }
        if self.clock.now() >= auth.expires {
            return Err(ChannelError::Other("credential-expired".to_owned()));
        }
        if !op_prefix.starts_with(&auth.scope()) || assignment_id != auth.assignment_id {
            return Err(ChannelError::Other("credential-out-of-scope".to_owned()));
        }
        if self.seeded.is_none() || !self.assignments.contains_key(assignment_id) {
            return Err(ChannelError::UnknownAssignment(unknown_assignment_text(
                assignment_id,
            )));
        }
        let operations = self
            .ops
            .iter()
            .filter(|(id, record)| {
                id.starts_with(op_prefix) && record.assignment_id == assignment_id
            })
            .map(|(id, record)| self.report(record, id))
            .collect();
        Ok(OperationsReport {
            assignment_id: assignment_id.to_owned(),
            op_prefix: op_prefix.to_owned(),
            operations,
        })
    }
}

impl FakeChannel {
    fn collect(
        &mut self,
        auth: &Auth,
        assignment_id: &str,
        request: &ExportRequest,
        declared: &[DeclaredOutput],
        killed_at: Option<(Secs, Secs)>,
    ) -> ExportReceipt {
        // A killed call lands `declared * done / takes` entries (rounded down) and then nothing.
        let cap = killed_at.map(|(done, takes)| {
            if takes > 0 {
                declared.len() * usize::try_from(done.max(0)).unwrap_or(0)
                    / usize::try_from(takes).unwrap_or(usize::MAX).max(1)
            } else {
                0
            }
        });
        let request_refusal = |name: &str, detail: &str| RefusedEntry {
            output_id: None,
            name: name.to_owned(),
            detail: detail.to_owned(),
        };
        if !self.files.root_exists(&request.slot_root) {
            return self.refused_receipt(
                assignment_id,
                request,
                vec![request_refusal("slot-root-missing", &request.slot_root)],
            );
        }
        // The rescue is a declared output the export cannot skip.
        let empty_accepted = request.empty_rescue.as_ref().is_some_and(|proof| {
            proof.unpushed_refs.is_empty()
                && proof.stash_entries == 0
                && proof.porcelain_status.is_empty()
                && proof.ahead == 0
                && request.t0 <= proof.quiesced_at
                && proof.quiesced_at <= proof.captured_at
                && proof.captured_at <= request.at
                && request.at <= request.deadline()
        });
        let mut exported: Vec<ExportedEntry> = Vec::new();
        let mut refused: Vec<RefusedEntry> = Vec::new();
        let mut landed = 0usize;
        let mut bundle_seen = false;
        for output in declared {
            if cap.is_some_and(|cap| exported.len() >= cap) {
                break;
            }
            let facts = self.files.facts(&request.slot_root, &output.path);
            if facts.as_ref().is_some_and(|facts| facts.escapes) {
                refused.push(RefusedEntry {
                    output_id: Some(output.output_id.clone()),
                    name: "output-escapes-slot".to_owned(),
                    detail: output.path.clone(),
                });
                continue;
            }
            let Some(facts) = facts else {
                if output.kind == OutputKind::RescueBundle {
                    continue; // judged below, with the proof
                }
                refused.push(RefusedEntry {
                    output_id: Some(output.output_id.clone()),
                    name: "output-missing".to_owned(),
                    detail: output.path.clone(),
                });
                continue;
            };
            if self.omit.contains(&output.output_id) {
                continue;
            }
            if output.kind == OutputKind::RescueBundle {
                bundle_seen = true;
                if facts.malformed {
                    refused.push(RefusedEntry {
                        output_id: Some(output.output_id.clone()),
                        name: "rescue-bundle-malformed".to_owned(),
                        detail: output.path.clone(),
                    });
                    continue;
                }
            }
            let mut entry_refusal = |name: &str, detail: String| {
                refused.push(RefusedEntry {
                    output_id: Some(output.output_id.clone()),
                    name: name.to_owned(),
                    detail,
                });
            };
            if let Some(name) = self.refuse_all.clone() {
                entry_refusal(&name, "refused for every object".to_owned());
                continue;
            }
            let destination = match self.destination_for(output.kind, &facts.sha256) {
                Ok(destination) => destination,
                Err(refusal) => {
                    entry_refusal(&refusal.name, refusal.detail);
                    continue;
                }
            };
            if destination.store != "tree" && !destination.locator.starts_with(&auth.object_prefix)
            {
                // The credential was minted for another object prefix than the one the channel
                // lands in now: it writes nothing there.
                entry_refusal("credential-out-of-scope", destination.locator.clone());
                continue;
            }
            let key = (facts.sha256.clone(), destination.locator.clone());
            let expires_at = if let Some(held) = self.held.get(&key) {
                // Deduplicated: the destination is re-read, and its expiry must cover ours.
                if self.unreadable.contains(&destination.locator) {
                    entry_refusal("destination-unreadable", destination.locator.clone());
                    continue;
                }
                if held.expires_at < request.expires_at {
                    entry_refusal(
                        "output-expiry-shorter-than-requested",
                        format!("held until {}", held.expires_at),
                    );
                    continue;
                }
                held.expires_at
            } else {
                if self.stop_after.is_some_and(|limit| landed >= limit) {
                    entry_refusal(
                        "channel-stopped",
                        "the channel stopped taking objects".to_owned(),
                    );
                    continue;
                }
                let account = (auth.incarnation.clone(), output.kind);
                let spent = self.charged.get(&account).copied().unwrap_or(0);
                if spent + facts.bytes > self.quota_for(output.kind) {
                    entry_refusal("quota-exceeded", format!("{:?}", output.kind));
                    continue;
                }
                *self.charged.entry(account).or_insert(0) += facts.bytes;
                self.held.insert(
                    key,
                    Held {
                        expires_at: request.expires_at,
                    },
                );
                landed += 1;
                self.puts += 1;
                request.expires_at
            };
            exported.push(ExportedEntry {
                output_id: output.output_id.clone(),
                kind: output.kind,
                commit: request.commit.clone(),
                sha256: if self.lie_hash {
                    format!("lie-{}", facts.sha256)
                } else {
                    facts.sha256
                },
                bytes: facts.bytes,
                destination,
                expires_at,
                owner: request.owner_record.clone(),
            });
        }
        let bundle_declared = declared
            .iter()
            .any(|output| output.kind == OutputKind::RescueBundle);
        let bundle_exported = exported
            .iter()
            .any(|entry| entry.kind == OutputKind::RescueBundle);
        let bundle_refused = declared.iter().any(|output| {
            output.kind == OutputKind::RescueBundle
                && refused
                    .iter()
                    .any(|entry| entry.output_id.as_deref() == Some(&output.output_id))
        });
        // A bundle that arrives wins over the record; with neither, the export is refused.
        let accepted_empty = empty_accepted && !bundle_seen;
        if request.rescue == RescueRequirement::Required
            && bundle_declared
            && !bundle_exported
            && !bundle_refused
            && !accepted_empty
        {
            let detail = if request.empty_rescue.is_some() {
                "the proof of an empty rescue is stale or not empty"
            } else {
                "neither a bundle nor the proof of an empty rescue"
            };
            refused.push(request_refusal("rescue-missing", detail));
        }
        // A killed call recorded no refusals and settled no rescue: what it holds is what landed.
        let (accepted_empty, refused) = if cap.is_some() {
            (false, Vec::new())
        } else {
            (accepted_empty, refused)
        };
        let status = if cap.is_some() {
            if exported.is_empty() {
                ReceiptStatus::Refused
            } else {
                ReceiptStatus::Partial
            }
        } else if refused.is_empty() {
            ReceiptStatus::Exported
        } else if exported.is_empty() && !accepted_empty {
            ReceiptStatus::Refused
        } else {
            ReceiptStatus::Partial
        };
        ExportReceipt {
            assignment_id: assignment_id.to_owned(),
            operation_id: request.op.clone(),
            status,
            teardown_allowed: status == ReceiptStatus::Exported,
            exported,
            refused,
            empty_rescue: accepted_empty
                .then(|| request.empty_rescue.clone())
                .flatten(),
            deadline: Some(request.deadline()),
            undeclared: self
                .undeclared_text
                .clone()
                .unwrap_or_else(|| UNDECLARED.to_owned()),
            cold_storage: COLD_SENTENCE.to_owned(),
        }
    }
}
