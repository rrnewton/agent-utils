//! The files of a node's contract directory: declaration, lease, manifest, the node's row and
//! the inbox. Their shapes are what the reaper trusts, so each loads fail-closed.

use super::census::{Allocation, Category, DiskState, Identity, Machine, NodeSections, Owner};
use super::channel::{Actor, DeclaredOutput};
use super::export::{ExportSection, Journal};
use super::lease::Lease;
use super::policy::PlacementPolicy;
use super::store::{Found, NodeStore};
use super::types::Secs;
use serde::{Deserialize, Serialize};

pub(crate) const DECLARATION: &str = "declaration.json";
pub(crate) const LEASE: &str = "lease.json";
pub(crate) const MANIFEST: &str = "manifest.json";
pub(crate) const ROW: &str = "row.json";
pub(crate) const NODE_CREDENTIAL: &str = "node.credential";
pub(crate) const HARVEST_CREDENTIAL: &str = "harvest.credential";
pub(crate) const INBOX: &str = "inbox";
pub(crate) const REJECTED: &str = "inbox/rejected";
/// The last request number issued, so a number is never reused after the inbox drains.
pub(crate) const INBOX_SEQ: &str = "inbox.seq";

/// What a lane may write and what each allocation is.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declaration {
    /// The incarnation this contract belongs to.
    pub(crate) incarnation: String,
    /// Who holds the bytes.
    pub(crate) owner: Owner,
    /// The issue, in words.
    pub(crate) purpose: String,
    /// Applied to the adopted checkout at `CreateSlot`.
    pub(crate) git_identity: String,
    /// The channel's key for this lane's declarations.
    pub(crate) assignment_id: String,
    /// The opaque name the lane's quota rides on; the same for every export.
    pub(crate) owner_record: String,
    /// Absolute: the directory that holds the checkout and the outputs allocation as siblings.
    pub(crate) incarnation_root: String,
    /// The reaper's identity at the channel.
    pub(crate) actor: Actor,
    /// The `output_id` of the declared handoff output.
    pub(crate) handoff: String,
    /// What the export collects, relative to the incarnation root.
    pub(crate) outputs: Vec<DeclaredOutput>,
    /// The harvest address, pinned at establish.
    pub(crate) journal: Journal,
    /// The policy the reaper runs on, pinned at establish: every budget, window, margin and
    /// retry rule it applies is read from here and from nowhere else, and the contract digest
    /// anchors it, so a changed policy shows as tamper rather than as different behaviour.
    pub(crate) policy: PlacementPolicy,
    /// One per allocation, with a path each.
    pub(crate) allocations: Vec<Allocation>,
}

impl Declaration {
    /// The checkout: the `slot` allocation's path.
    pub(crate) fn checkout(&self) -> String {
        self.allocations
            .iter()
            .find(|allocation| allocation.category == Category::Slot)
            .and_then(|allocation| allocation.path.clone())
            .expect("a declaration has a slot allocation")
    }

    /// A declared output's absolute path on the node.
    pub(crate) fn output_abs(&self, output_id: &str) -> String {
        let output = self
            .outputs
            .iter()
            .find(|output| output.output_id == output_id)
            .expect("the output is declared");
        format!("{}/{}", self.incarnation_root, output.path)
    }

    /// The declared rescue bundle.
    pub(crate) fn bundle(&self) -> &DeclaredOutput {
        self.outputs
            .iter()
            .find(|output| output.kind == super::channel::OutputKind::RescueBundle)
            .expect("a declaration has one rescue bundle")
    }
}

/// One lane root the reaper may delete.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestEntry {
    /// The node path.
    pub(crate) path: String,
    /// The platform's checkout, adopted rather than created.
    pub(crate) adopted: bool,
    /// Its identity, so deleting a path proves it is the one named.
    pub(crate) identity: Identity,
}

/// The lane roots creation intends, written before the first directory exists. The contract
/// directory and the node row are never in it, so deleting by manifest cannot delete the proof.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    /// Lane roots.
    pub(crate) entries: Vec<ManifestEntry>,
}

/// The channel's own narrow per-incarnation credential: it writes, reads back and re-reads
/// destinations under the object prefix. Expiring.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credential {
    /// The incarnation it is scoped to.
    pub(crate) incarnation: String,
    /// The assignment it is bound to.
    pub(crate) assignment_id: String,
    /// The slot root it collects under.
    pub(crate) slot_root: String,
    /// The object prefix it may land under.
    pub(crate) object_prefix: String,
    /// When it stops working, in the node clock.
    pub(crate) expires: Secs,
}

/// The harvest credential: create-only under one incarnation's journal prefix, with no read,
/// list or delete. Expiring.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HarvestCredential {
    /// The incarnation it is scoped to.
    pub(crate) incarnation: String,
    /// When it stops working, in the node clock.
    pub(crate) expires: Secs,
    /// The only destination it may create in.
    pub(crate) destination: String,
    /// The only prefix it may create under.
    pub(crate) prefix: String,
}

/// A request from the coordinator, applied and acknowledged by the node.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InboxRequest {
    /// Start teardown now.
    Stop,
    /// Extend `O`.
    Renew {
        /// The new `O`.
        new_ours: Secs,
    },
    /// Abandon a half-built slot.
    Refuse,
    /// Delivery may begin; ends sweep eligibility.
    Begin,
    /// A lease revision for a clock step.
    Revise {
        /// The new skew term.
        skew: Secs,
    },
}

/// A chain link staged for a lease that is about to be written: the link, and the digest of the
/// files it is over.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingLink {
    /// The new head, over the head before it and `files`.
    pub(crate) link: String,
    /// The digest of the declaration, manifest and the lease being written.
    pub(crate) files: String,
}

/// What the reaper keeps between fires, besides the node-owned sections.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NodeRow {
    /// The node-owned sections the coordinator merges.
    pub(crate) sections: NodeSections,
    /// When the contract was written, in the node clock.
    pub(crate) contract_written_at: Secs,
    /// Set when delivery may begin; ends sweep eligibility for good.
    pub(crate) begun_at: Option<Secs>,
    /// Terminal: the incarnation was swept, and late establish verbs refuse.
    pub(crate) swept: bool,
    /// The coordinator asked to abandon the slot.
    pub(crate) refused: bool,
    /// `T0` once teardown has begun.
    pub(crate) teardown_start: Option<Secs>,
    /// The lane was warned.
    pub(crate) warned: bool,
    /// Reaper bookkeeping.
    pub(crate) reaper: ReaperState,
    /// The chain head over the contract files, for tamper evidence.
    pub(crate) chain_head: String,
    /// The digest of the declaration, manifest and lease as the reaper last wrote them.
    #[serde(default)]
    pub(crate) files_digest: String,
    /// A link the reaper has staged for a lease it is about to write. It is in the row before the
    /// lease is written and beside the chain, not in it, so a tick that dies between the two
    /// leaves the disk at the digest the chain knows or at the one staged, and the next fire can
    /// tell which: the link lands if the lease did, and is dropped if it did not.
    #[serde(default)]
    pub(crate) pending_link: Option<PendingLink>,
    /// Every head of the chain since the contract was written, oldest first. A head is added
    /// only when the reaper itself changed the files; each is the hash of the one before it
    /// and the files' digest.
    #[serde(default)]
    pub(crate) chain_links: Vec<String>,
    /// The files were found other than as the reaper last wrote them. Sticky: the chain is
    /// never silently repaired.
    #[serde(default)]
    pub(crate) chain_broken: bool,
    /// The digest of the declaration and manifest as the node last read them.
    pub(crate) contract_digest: String,
    /// The last typed outcome a waiting `stop` can read.
    pub(crate) last_outcome: Option<String>,
    /// The evidence digest the staged rescue bundle was built from, so a later window presents
    /// it again only when this window's digest equals it.
    #[serde(default)]
    pub(crate) staged_rescue: Option<String>,
}

/// The reaper's own state.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReaperState {
    /// The scheduler entry exists.
    pub(crate) armed: bool,
    /// When the scheduler's period fires next.
    pub(crate) period: Secs,
    /// The last fire.
    pub(crate) last_fire: Secs,
    /// The next fire the last tick asked for.
    pub(crate) next_fire: Secs,
}

impl NodeRow {
    /// A row for a contract written at `now`, before the reaper has ever fired.
    pub(crate) fn fresh(now: Secs, sections: NodeSections) -> Self {
        Self {
            sections,
            contract_written_at: now,
            begun_at: None,
            swept: false,
            refused: false,
            teardown_start: None,
            warned: false,
            reaper: ReaperState {
                armed: false,
                period: 0,
                last_fire: 0,
                next_fire: 0,
            },
            chain_head: String::new(),
            files_digest: String::new(),
            pending_link: None,
            chain_links: Vec::new(),
            chain_broken: false,
            contract_digest: String::new(),
            last_outcome: None,
            staged_rescue: None,
        }
    }

    /// Sections with nothing observed yet.
    pub(crate) fn empty_sections(
        allocations: Vec<Allocation>,
        lease: Option<Lease>,
        export: ExportSection,
    ) -> NodeSections {
        NodeSections {
            lease,
            teardown_phase: super::census::TeardownPhase::None,
            export,
            teardown_disk: DiskState::NotStarted,
            allocations,
            machine: Machine::default(),
            observation: super::census::Observation::default(),
        }
    }
}

/// A digest over text parts, so tamper shows against an anchor.
pub(crate) fn digest(parts: &[Option<String>]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_deref().unwrap_or("").as_bytes());
        hasher.update([0]);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The digest of the two immutable contract files, as the coordinator wrote them. The node
/// recomputes it from the files every tick; a difference is tamper.
pub(crate) fn contract_digest_of(declaration: &Declaration, manifest: &Manifest) -> String {
    let pretty = |value: &dyn erased_pretty::Pretty| Some(value.pretty());
    digest(&[pretty(declaration), pretty(manifest)])
}

mod erased_pretty {
    use serde::Serialize;
    pub(super) trait Pretty {
        fn pretty(&self) -> String;
    }
    impl<T: Serialize> Pretty for T {
        fn pretty(&self) -> String {
            serde_json::to_string_pretty(self).expect("a node file serializes")
        }
    }
}

/// Read and parse a node file, fail-closed.
pub(crate) fn load<T: for<'de> Deserialize<'de>>(store: &dyn NodeStore, rel: &str) -> Option<T> {
    serde_json::from_str(&store.read(rel)?).ok()
}

/// Serialize and write a node file.
pub(crate) fn save<T: Serialize>(
    store: &mut dyn NodeStore,
    rel: &str,
    value: &T,
) -> Result<(), String> {
    store.write(
        rel,
        &serde_json::to_string_pretty(value).expect("a node file serializes"),
    )
}

/// Queue a request for the node. The name carries a sequence so requests apply in order, and
/// within one process no number is issued twice: the counter is written before the request, and
/// the file is created exclusively, so a name that is taken is skipped. This is a claim about ONE
/// writer. The kind is part of the name, so two processes that read the same counter can each
/// create a different-kind file under the same number; both then apply, in name order after the
/// number. The coordinator is the only writer, and a lane cannot write the inbox across the
/// boundary the contract names, so the fake does not serialize writers across processes.
pub(crate) fn push_request(
    store: &mut dyn NodeStore,
    request: &InboxRequest,
) -> Result<(), String> {
    // Numbers are never reused: the highest of what is queued, what was rejected and what was
    // last issued, so a drained inbox does not start again at one and overwrite a rejection.
    let highest = |dir: &str| {
        store
            .list(dir)
            .iter()
            .filter_map(|name| name.split('-').next()?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
    };
    // A counter that is there and cannot be read, or does not hold a number, is not a counter of
    // zero: a number issued before would be issued again. The request is not made.
    let issued = match store.inspect(INBOX_SEQ) {
        Found::Missing => 0,
        Found::Text(text) => text
            .trim()
            .parse::<u64>()
            .map_err(|_| "the request counter does not hold a number".to_owned())?,
        Found::NotText(_) => return Err("the request counter is not text".to_owned()),
        Found::Failed(error) => return Err(format!("the request counter is unreadable: {error}")),
    };
    let next = highest(INBOX).max(highest(REJECTED)).max(issued) + 1;
    let kind = match request {
        InboxRequest::Stop => "stop",
        InboxRequest::Renew { .. } => "renew",
        InboxRequest::Refuse => "refuse",
        InboxRequest::Begin => "begin",
        InboxRequest::Revise { .. } => "revise",
    };
    let text = serde_json::to_string_pretty(request).expect("a node file serializes");
    // The counter is written before the request exists, so a crash between the two leaves a gap
    // in the numbers and never a number that is issued twice; a counter that cannot be written
    // means the request is not made.
    let mut next = next;
    loop {
        store.write(INBOX_SEQ, &next.to_string())?;
        if store.create_new(&format!("{INBOX}/{next:08}-{kind}.json"), &text)? {
            return Ok(());
        }
        next += 1;
    }
}
