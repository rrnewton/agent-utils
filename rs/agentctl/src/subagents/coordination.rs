//! Explicit management, parking, finished stamps, and deliberate
//! un-owning: the record fields the role-effective tree reads, plus
//! the commands that write them.
//!
//! A recorded edge alone never creates management authority here.
//! The designated coordinator needs no grant, a creation edge
//! authorizes exactly the helper it created, and every other real
//! manager holds a current explicit grant on its own record.
//! Parking is the coordinator's dated list for finished work, a
//! finished stamp is evidence a tree reader can see, and a
//! deliberate-unowned marker keeps a lane somebody un-owned on
//! purpose counting where a lane that was already free-floating
//! stays free.

use super::control::{
    effective_tree, resolve, validated_purpose, ControlNode, Edge, EffectiveTree, RecordPin,
    CONDITIONAL_RETIREMENT_REMEDY, CREATED_BY, MANAGED_BY, PROOF_ANCESTRY, PROOF_ASSIGNED,
};
use super::*;
use crate::sender_header::Sender;

/// The production tree derivation, for the watcher's test probe:
/// a probe that copies the roll-up and the eligibility predicate
/// can pass while production sends a report somewhere else, so
/// the fixture calls these instead of keeping a second copy.
#[cfg(test)]
pub(crate) use super::control::{
    effective_tree as test_effective_tree, rehome_destination as test_rehome_destination,
    ControlNode as TestControlNode, Edge as TestEdge, RehomeDestination as TestRehomeDestination,
};

/// Record key holding an explicit manager role.
pub(crate) const MANAGER_ROLE: &str = "manager_role";
/// Record key holding a park.
pub(crate) const PARKED: &str = "parked";
/// Record key holding a deliberate-unowned marker.
pub(crate) const UNOWNED: &str = "unowned";
/// Record key holding a finished stamp.
pub(crate) const FINISHED: &str = "finished";
/// Registry directory holding one departure marker per token.
pub(crate) const DEPARTURES: &str = "departures";

pub(crate) const MANAGER_ROLE_SCHEMA: &str = "agentctl-manager-role/v1";
pub(crate) const PARKED_SCHEMA: &str = "agentctl-parked/v1";
pub(crate) const UNOWNED_SCHEMA: &str = "agentctl-unowned/v1";
pub(crate) const FINISHED_SCHEMA: &str = "agentctl-finished/v1";
pub(crate) const DEPARTURE_SCHEMA: &str = "agentctl-departure/v1";
/// Longest park one decision may make, in seconds (seven days).
pub(crate) const MAX_PARK_SECONDS: f64 = 7.0 * 86_400.0;
/// A stored verdict is clipped to the watcher's quoted-line bound.
pub(crate) const FINISHED_VERDICT_CHARS: usize = 160;

/// The root generation a manager grant was made under. This is
/// provenance rather than currency: managing a span survives a
/// coordinator handover, unlike speaking for the team.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct RoleRoot {
    pub(crate) name: String,
    pub(crate) registry: String,
    pub(crate) token: String,
    /// Keys a newer agentctl added, kept on write-back.
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

/// One explicit manager role, stored on the manager's own record.
///
/// Decline and revoke stay states on this field rather than
/// deletions. A deletion would quietly authorize the lane's
/// creation edges again, while a state survives restarts, revives,
/// and helper starts until a fresh grant clears it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ManagerRole {
    pub(crate) schema: String,
    /// `granted`, `declined`, or `revoked`.
    pub(crate) state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) grant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) root: Option<RoleRoot>,
    pub(crate) changed_at: f64,
    pub(crate) proof: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) charter_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) charter_attempt: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) brief_sha256: Option<String>,
    /// Keys a newer agentctl added, kept on write-back.
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

impl ManagerRole {
    pub(crate) fn granted(&self) -> bool {
        self.state == "granted"
    }
}

/// A lane parked on the coordinator's list, with the edge unpark
/// may restore when that edge is still authorized then.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Parked {
    pub(crate) schema: String,
    pub(crate) parked_at: f64,
    pub(crate) parked_by: Value,
    pub(crate) reason: String,
    pub(crate) review_at: f64,
    #[serde(default)]
    pub(crate) previous_managed_by: Option<Edge>,
    /// Keys a newer agentctl added, kept on write-back.
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

/// Proof that somebody un-owned a lane on purpose. Lanes that were
/// already free-floating carry no marker and stay free.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Unowned {
    pub(crate) schema: String,
    pub(crate) unowned_at: f64,
    pub(crate) proof: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    /// Keys a newer agentctl added, kept on write-back.
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

impl Unowned {
    /// The generation a departure un-owned this lane from, when
    /// the marker is a departure's and names one. Every other
    /// marker — a clear, a no-edges start, a finished stamp, an
    /// older departure that named nobody — proves no old manager,
    /// so no replacement may claim the lane by it.
    pub(crate) fn departure_token(&self) -> Option<&str> {
        if self.reason.as_deref() != Some("departure")
            || self.proof.get("kind").and_then(Value::as_str) != Some("departure")
        {
            return None;
        }
        self.proof
            .get("token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty() && token.len() <= 512)
    }
}

/// Evidence that a lane finished: a verdict episode or a dead
/// harness whose episode came due. Lifecycle stays separate,
/// because a lane that said it was done is still `running` until
/// somebody stops it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Finished {
    pub(crate) schema: String,
    /// `done`, `blocked`, `child-done`, or `dead`.
    pub(crate) kind: String,
    pub(crate) since: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) turn_stamp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) turn_end: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) verdict: Option<String>,
    /// Keys a newer agentctl added, kept on write-back.
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

impl Finished {
    /// A verdict stamp with its words normalized and clipped once,
    /// so a rewrapped pane doesn't rewrite the record every pass.
    pub(crate) fn verdict(
        blocked: bool,
        since: f64,
        turn_stamp: Option<f64>,
        turn_end: Option<f64>,
        verdict: &str,
    ) -> Self {
        Self {
            schema: FINISHED_SCHEMA.to_owned(),
            kind: if blocked { "blocked" } else { "done" }.to_owned(),
            since,
            turn_stamp,
            turn_end,
            verdict: Some(
                verdict
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(FINISHED_VERDICT_CHARS)
                    .collect(),
            ),
            unknown: Default::default(),
        }
    }

    pub(crate) fn dead(since: f64) -> Self {
        Self {
            schema: FINISHED_SCHEMA.to_owned(),
            kind: "dead".to_owned(),
            since,
            turn_stamp: None,
            turn_end: None,
            verdict: None,
            unknown: Default::default(),
        }
    }

    /// Whether two stamps name the same finish. A verdict's turn
    /// stamps decide where both exist; otherwise its words decide
    /// and turn ends must not disagree. `since` isn't verdict
    /// identity, since a late turn end can move it. A dead stamp
    /// is the same exactly while its episode's `since` stands.
    pub(crate) fn same_finish(&self, other: &Self) -> bool {
        let verdict = |f: &Self| matches!(f.kind.as_str(), "done" | "blocked" | "child-done");
        if self.kind == "dead" || other.kind == "dead" {
            return self.kind == other.kind && self.since == other.since;
        }
        if !verdict(self) || !verdict(other) {
            return false;
        }
        if let (Some(a), Some(b)) = (self.turn_stamp, other.turn_stamp) {
            return a == b;
        }
        let ends_agree = match (self.turn_end, other.turn_end) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        ends_agree
            && match (&self.verdict, &other.verdict) {
                (Some(a), Some(b)) => same_verdict_words(a, b),
                _ => false,
            }
    }
}

/// The watcher's verdict comparison, kept beside the stamp it now
/// also identifies: a rewrapped fragment is a word-prefix.
pub(crate) fn same_verdict_words(left: &str, right: &str) -> bool {
    let a: Vec<&str> = left.split_whitespace().collect();
    let b: Vec<&str> = right.split_whitespace().collect();
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    !short.is_empty() && long[..short.len()] == short[..]
}

fn finite_time(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

/// When a processed item was delivered, in whichever shape its
/// drainer wrote. The stamp transaction and the watcher's own
/// processed-lane scan share this clock, since an item one of
/// them dates before a verdict and the other after it would
/// cancel nothing and still withdraw or keep a finish as new
/// work. Every drainer stamps `confirmed_at` before the move to
/// `processed/`: an interactive drain beside `delivery_state:
/// processed` or `queued` and a `delivery_pane`, a headless
/// wrapper beside `started_at` when the harness started or
/// admitted the input, batch members and an approval it consumed
/// included. Two shapes don't mean it, though. A transcript proof
/// that reclassified a failed filing (`reclassified_at`), and a
/// wrapper restart that recovered an inflight input from the
/// transcript (`recovered: transcript`), both stamp
/// `confirmed_at` when the proof turned up, which can be long
/// after the turn the prompt actually ran in; judging those by
/// confirmation would let one old prompt cancel the same verdict
/// on every pass for good. Both keep the `inflight_at` their
/// claim wrote, so that claim is their delivery time. A document
/// naming none of these can't be placed either side of a verdict,
/// and the caller names it or skips it rather than guessing.
pub(crate) fn delivered_at(document: &Value) -> Option<f64> {
    let time = |key: &str| {
        document
            .get(key)
            .and_then(Value::as_f64)
            .filter(|at| finite_time(*at) && *at > 0.0)
    };
    if document.get("reclassified_at").is_some()
        || document.get("recovered").and_then(Value::as_str) == Some("transcript")
    {
        return time("inflight_at");
    }
    time("confirmed_at").or_else(|| time("started_at"))
}

/// Which phase of a queue one scanned item stands in. The phases
/// aren't interchangeable evidence: pending work hasn't typed,
/// unless its paste is stranded in the composer, while inflight
/// work crossed the at-most-once barrier and may be typing now,
/// processed work was confirmed, and a failed filing
/// may have been typed and will never be replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueuePhase {
    Pending,
    Inflight,
    Processed,
    Failed,
}

/// One queue item a phase scan could place, with the clocks its
/// document actually carries.
#[derive(Clone, Debug)]
pub(crate) struct QueuePhaseItem {
    pub(crate) id: String,
    pub(crate) phase: QueuePhase,
    /// Real work by send kind, rather than a notice or other input
    /// that isn't work.
    pub(crate) work: bool,
    /// When the item last crossed a point a verdict cares about:
    /// a pending item's queueing, the newest typing stamp a
    /// stranded pending one carries, the newest claim or typing
    /// stamp an inflight or failed one carries, and a processed
    /// one's delivery clock ([`delivered_at`]). A failed filing is
    /// never dated by `delivery_failed_at` while a claim stamp stands,
    /// because an acknowledgement deadline or a restart recovery
    /// can file work long after the turn it ran in; that stamp is
    /// only the fallback for a filing that kept no earlier clock.
    /// An unproven interactive drain is that filing: its producer
    /// strips the claim and paste-start stamps, so a lane with one
    /// can stay unstamped until a newer turn ends, because nobody
    /// can date the work any earlier.
    pub(crate) at: f64,
    /// When its delivery began, for judging which turn it can
    /// explain: the claim the drainer stamped before typing, where
    /// one stands, and `at` where none does.
    pub(crate) began_at: f64,
    /// Whether `began_at` is a real claim stamp. A confirmation can
    /// lag the prompt it caused, so a caller matching deliveries
    /// to turns allows an unstamped beginning more slack.
    pub(crate) claimed: bool,
    /// When this item's paste was left stranded, where its document
    /// carries a usable `stranded_at`. Only a pending item needs the
    /// distinction, because the other phases already date typing by
    /// their barrier or delivery clocks, but the scan carries it
    /// wherever the document says it rather than inventing an
    /// absence. A proven-not-arrived requeue strips the stamp with
    /// the rest of its failure record, so an ordinary waiting item
    /// and a paste that may sit in the composer never share a shape.
    pub(crate) stranded_at: Option<f64>,
    /// The one harness input this item rode in, as far as its
    /// document proves one: a headless batch or input identifier,
    /// an interactive batch's shared claim and combined text, and
    /// otherwise the item itself. Members of one combined prompt
    /// share a group, because they started at most one turn
    /// between them however many documents they left.
    pub(crate) group: String,
}

/// One thing a phase scan couldn't read or place, with the phase
/// it stands in. The phase is load-bearing, because an unreadable
/// pending document may be waiting work at any age, or a stranded
/// paste, while one that's already crossed the barrier only
/// matters to the stamps its own date could cancel. A regular file's
/// modification time bounds that date from above — every stamp a
/// writer put in the document sits at or before the write, and
/// corrupting the file later only moves the time forward — so a
/// stale corrupt filing doesn't strand a lane for good. A lane
/// directory, a link, and the queue root earn no date: a link's
/// target can change without the link changing, and a directory
/// that won't list hides documents nobody can date at all.
#[derive(Clone, Debug)]
pub(crate) struct QueueUnreadable {
    /// `None` is the queue root itself, which no phase rules out.
    pub(crate) phase: Option<QueuePhase>,
    pub(crate) path: String,
    pub(crate) modified_at: Option<f64>,
}

/// A regular file's modification time, where it has a usable one.
/// A link, a directory, and anything else earn no date: a link's
/// target can change without the link changing.
fn regular_file_modified_at(path: &Path) -> Option<f64> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.file_type().is_file())
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| since.as_secs_f64())
        .filter(|at| finite_time(*at) && *at > 0.0)
}

impl QueueUnreadable {
    fn at(phase: Option<QueuePhase>, path: &Path) -> Self {
        Self {
            phase,
            path: path.display().to_string(),
            modified_at: regular_file_modified_at(path),
        }
    }

    /// A lane directory that won't list, or the queue root: no
    /// date even where the path happens to be a regular file,
    /// since what it hides isn't that file.
    fn undated(phase: Option<QueuePhase>, what: String) -> Self {
        Self {
            phase,
            path: what,
            modified_at: None,
        }
    }

    /// Whether this unknown could be work that cancels a stamp
    /// dated the way `dated` dates crossed phases — the verdict's
    /// anchor, or the pass's own clock for a dead lane. Pending
    /// and inflight work cancel a verdict whatever their age, so
    /// their unreadable counterparts block whatever theirs is
    /// where `undated` names them; a dead stamp dates inflight
    /// work like the rest and ignores an unknown pending document
    /// outright, since waiting work is what a pending lane ordinarily
    /// holds and a harness that's gone runs none of it. A readable
    /// stranded paste dated after the pass is the narrower proof,
    /// and the transaction counts that one.
    pub(crate) fn could_cancel(&self, undated: &[QueuePhase], dated: f64, dead: bool) -> bool {
        let Some(phase) = self.phase else {
            return true;
        };
        if undated.contains(&phase) {
            return true;
        }
        if dead && phase == QueuePhase::Pending {
            return false;
        }
        self.modified_at.is_none_or(|at| at > dated)
    }
}

/// Every placeable item one scan examined, and everything it
/// couldn't read or place. An unreadable document never hides the
/// rest of the queue: another document can still prove the work.
/// An unreadable one alone proves nothing either way, though, and
/// that cuts opposite ways per caller. Withdrawal asks whether
/// work arrived, so an unknown withdraws nothing; the stamp asks
/// whether there's no work, so it won't proceed on an unknown its
/// phase and date can't rule out. Digest accounting applies the
/// transaction's phase and date rule to the unknowns it can't
/// ignore: a claimed one, a pending or crossed one dated after
/// the stamped turn or undated (a pending unknown may be a
/// stranded paste), and something nobody could place each
/// refuse the accounting. Crossed filings an anchor rules out
/// by file time aren't examined at all, so they stand in neither list.
#[derive(Clone, Debug, Default)]
pub(crate) struct QueuePhaseScan {
    pub(crate) items: Vec<QueuePhaseItem>,
    pub(crate) unreadable: Vec<QueueUnreadable>,
}

impl QueuePhaseScan {
    /// Work-bearing identifiers in `phases` stamped after `anchor`,
    /// in scan order and without repeats. Naming the pending phase
    /// here asks only for stranded pastes, dated by their typing
    /// stamps rather than by a queueing that can come long before
    /// the paste: work that's merely waiting hasn't crossed anything,
    /// however recently it queued, and a caller that wants waiting
    /// work at any age reads the phase itself.
    pub(crate) fn work_after(&self, anchor: f64, phases: &[QueuePhase]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for item in &self.items {
            if item.work
                && phases.contains(&item.phase)
                && (item.phase != QueuePhase::Pending || item.stranded_at.is_some())
                && item.at > anchor
                && !out.contains(&item.id)
            {
                out.push(item.id.clone());
            }
        }
        out
    }

    pub(crate) fn unreadable_paths(&self) -> Vec<String> {
        self.unreadable
            .iter()
            .map(|unknown| unknown.path.clone())
            .collect()
    }
}

/// How far before an anchor a crossed filing's file time has to
/// stand before the scan trusts it unread. File times truncate —
/// a second on some filesystems, two on the coarsest — so a stamp
/// just past the anchor can sit in a file whose recorded time
/// reads just before it. Reading a couple of seconds of extra
/// history costs nothing beside the months an anchored scan skips.
const FILE_TIME_GRACE_SECONDS: f64 = 2.0;

/// The readable documents in one queue lane, by identifier. An
/// absent lane is simply no items, while a lane directory that
/// won't list and a document that won't decode both name
/// themselves in `unreadable`, with their phase, because the
/// callers judge an unknown by where it stands and the pass
/// report should say where it is.
///
/// `anchor` is set only for the crossed lanes, and only where the
/// caller asks about those phases strictly after it. A regular
/// file last written past the grace before the anchor isn't read
/// at all: every stamp the scan dates it by was captured before
/// some writer wrote the document, a rename between lanes keeps
/// that write's time, and a later rewrite or corruption only moves
/// the time forward, so nothing inside it — work, a notice, or an
/// unknown — can land after the anchor. Anything without a regular
/// file's time is read as before, since nobody can date it.
fn queue_lane_documents(
    lane: &Path,
    phase: QueuePhase,
    anchor: Option<f64>,
    unreadable: &mut Vec<QueueUnreadable>,
) -> Vec<(String, PathBuf, Value)> {
    match fs::symlink_metadata(lane) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            unreadable.push(QueueUnreadable::undated(
                Some(phase),
                lane.display().to_string(),
            ));
            return Vec::new();
        }
    }
    let paths = match agent_queue::queue::json_paths(lane) {
        Ok(paths) => paths,
        Err(_) => {
            unreadable.push(QueueUnreadable::undated(
                Some(phase),
                lane.display().to_string(),
            ));
            return Vec::new();
        }
    };
    let mut documents = Vec::new();
    for path in paths {
        if let Some(anchor) = anchor {
            if regular_file_modified_at(&path)
                .is_some_and(|at| at + FILE_TIME_GRACE_SECONDS <= anchor)
            {
                continue;
            }
        }
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_owned();
        match agent::read_private_json(&path) {
            Ok(document) if document.is_object() => documents.push((id, path, document)),
            _ => unreadable.push(QueueUnreadable::at(Some(phase), &path)),
        }
    }
    documents
}

fn queue_time(document: &Value, key: &str) -> Option<f64> {
    document
        .get(key)
        .and_then(Value::as_f64)
        .filter(|at| finite_time(*at) && *at > 0.0)
}

/// The claim a drainer stamped before typing, and the newest
/// stamp that proves the item crossed the barrier. Every current
/// drainer writes `inflight_at` with the barrier and
/// `paste_started_at` immediately before its first terminal
/// input; confirmed writes, a harness queueing, a stranded paste
/// and a second Enter can all land later, and a headless start
/// lands latest of all. `delivery_claimed_at` is the older
/// drainers' spelling of the claim. An item carrying none of
/// these has no claim anybody can date, which is exactly the
/// shape a set-aside leaves behind when a crash stops it between
/// stamping the document cancelled and moving it.
fn barrier_stamps(document: &Value) -> (Option<f64>, Option<f64>) {
    let claim = queue_time(document, "inflight_at")
        .or_else(|| queue_time(document, "delivery_claimed_at"))
        .or_else(|| queue_time(document, "paste_started_at"));
    let newest = [
        "inflight_at",
        "delivery_claimed_at",
        "paste_started_at",
        "paste_written_at",
        "key_sent_at",
        "prompt_written_at",
        "harness_queued_at",
        "stranded_at",
        "second_enter_at",
        "started_at",
    ]
    .iter()
    .filter_map(|key| queue_time(document, key))
    .fold(None, |held: Option<f64>, at| {
        Some(held.map_or(at, |held| held.max(at)))
    });
    (claim, newest)
}

/// The harness input one document rode in, by the shapes the
/// drainers write. A headless wrapper stamps every member of a
/// combined input with one `batch_id` and one `harness_input_id`,
/// and a single input with its own identifier alone. An
/// interactive batch instead shares one claim time across its
/// members and records the combined text as each member's
/// `typed_as`, which differs from every member's own text; a
/// single prompt whose opening was retimed also carries a
/// `typed_as`, but another item sharing its exact claim time and
/// its exact combined text is that batch, not a coincidence this
/// scan has to price. The key keeps a digest of that text rather
/// than the text itself, which can run to whole prompts per item;
/// the key only ever groups items inside one scan, and a SHA-256
/// collision between two prompts claimed at the same instant
/// isn't a coincidence this scan has to price either. Anything
/// else is its own input.
fn delivery_group(id: &str, document: &Value) -> String {
    for key in ["batch_id", "harness_input_id"] {
        if let Some(value) = document
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            return format!("input:{value}");
        }
    }
    if let (Some(claim), Some(typed)) = (
        queue_time(document, "inflight_at"),
        document.get("typed_as").and_then(Value::as_str),
    ) {
        if document.get("text").and_then(Value::as_str) != Some(typed) {
            return format!(
                "combined:{}:{:x}",
                claim.to_bits(),
                Sha256::digest(typed.as_bytes())
            );
        }
    }
    format!("item:{id}")
}

/// Whether a processed record already decides `id`, so no pending
/// copy of it may type again. This is the claim's own first answer,
/// read without moving anything: every copy has to read and merge
/// as one prompt, and a claim in flight outranks the record. The
/// processed file's presence gates the copies read, since an
/// ordinary pending queue shouldn't pay for a duplicate question
/// nothing raised; that read is also what keeps an old processed
/// record deciding here where the crossed lanes' file-time skip
/// won't examine it.
fn pending_already_processed(directories: &agent_queue::queue::QueueDirectories, id: &str) -> bool {
    use agent_queue::queue::MessageState;
    if agent_queue::queue::validate_message_id(id).is_err()
        || fs::symlink_metadata(directories.processed.join(format!("{id}.json"))).is_err()
    {
        return false;
    }
    let Ok(copies) = agent_queue::queue::queue_copies_for(directories, id) else {
        return false;
    };
    agent_queue::queue::merge_queue_copies(id, &copies).is_ok()
        && copies
            .iter()
            .any(|copy| copy.state == MessageState::Processed)
        && !copies
            .iter()
            .any(|copy| copy.state == MessageState::Inflight)
}

/// Scan every phase of one queue at `now`, the one judgement the
/// stamp transaction, the notice-only clearing and the
/// drain-then-flush withdrawal all share.
///
/// Pending work keeps the queue crate's own set-aside judgement,
/// because a tombstone or a passed deadline really does mean a
/// drain will never type or flush it. A pending duplicate beside a
/// processed record, with no claim in flight, isn't waiting work
/// either: the claim judges the whole set and settles it against
/// that record, so the scan lets the processed copy answer at its
/// own date instead of letting the stale copy cancel a verdict at
/// any age. A filing or a claim beside the pending copy doesn't get
/// that treatment, because a resend can still heal the one and the
/// other may be typing, and a set the copies can't judge keeps its
/// pending copy rather than guessing it away. A stranded paste that no
/// tombstone recalled is the one pending shape that crossed the
/// barrier already: recovery strips its claim stamps when paste
/// tracking proves the text may sit in the composer, and an
/// input-stalled drain leaves the same stamp on a paste the pane
/// never drew, so the scan carries `stranded_at` and dates the
/// item by its newest typing stamp. A proven-not-arrived requeue
/// and a never-typed repend carry no such stamp and stay ordinary
/// waiting work. Inflight work takes the opposite rule, and
/// that asymmetry is the point:
/// `queue::cancel` writes its tombstone without any lock and says
/// an inflight item may already be typing, while a deadline can
/// pass against the caller's clock after the claim, so neither a
/// tombstone, an expiry, a copy in `cancelled/` nor a cancelled
/// delivery state recalls an item whose claim or paste stamp
/// stands. Recovery judges a cancelled inflight item the same
/// way, quarantining the ambiguous ones rather than relabelling
/// them untyped. An inflight document with no barrier stamp at
/// all isn't counted, since a set-aside strips exactly those
/// stamps before it moves the file and a claim stamps them under
/// the delivery lock before any typing.
///
/// A failed filing counts where typing may have reached it: the
/// `possibly_submitted` flag an acknowledgement deadline, an
/// unproven interactive drain, a restart recovery and the archive
/// sweep all leave, or the typing stamps beside it. A filing
/// proved never to have reached its pane doesn't, however its
/// sidecar spells the outcome, because a permanently blocked
/// prompt and an undeliverable one are filed there too and neither
/// started a turn. Notices ride through every phase beside the
/// work, since the watcher has to explain the turns digests
/// started as well as catch the work; each caller decides which
/// phases and which anchor its own question needs.
///
/// The caller holds whatever lock its question needs. The stamp
/// transaction holds the delivery lock, so no item can cross
/// between phases while it scans; the watcher's later reads hold
/// nothing, so an item mid-move can be missed or seen twice by
/// identifier, which their callers already fail safe on.
///
/// `crossed_anchor` is the caller's promise that it asks about
/// processed and failed work only strictly after that time —
/// [`QueuePhaseScan::work_after`] for work, the same cutoff for
/// the notices digest accounting groups, and
/// [`QueueUnreadable::could_cancel`] for what it couldn't read.
/// The scan then skips crossed filings whose file time rules them
/// out unread, by the bound [`queue_lane_documents`] states,
/// instead of reading a queue's whole unpruned history under the
/// transaction's locks several times a pass. Pending and inflight
/// documents are always read whole, because a verdict counts
/// waiting and claimed work at any age and those lanes hold only
/// what's still going somewhere; a dead stamp dates a stranded
/// paste and inflight work too, but it loses nothing by reading
/// the handful of either. The inbox never earns a file-time skip,
/// which is what lets a paste stranded recently count beside a
/// queueing from long before the anchor.
/// `None` reads every lane whole. Listing and stating the crossed
/// lanes still costs what their length costs, since no index
/// names the recent filings; pruning them is an operator's
/// retention policy, not this scan's to invent.
pub(crate) fn queue_phase_scan(
    queue: &Path,
    now: f64,
    crossed_anchor: Option<f64>,
) -> QueuePhaseScan {
    let crossed_anchor = crossed_anchor.filter(|anchor| finite_time(*anchor));
    let now_millis = if now.is_finite() && now > 0.0 {
        (now * 1000.0) as u64
    } else {
        0
    };
    match fs::symlink_metadata(queue) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return QueuePhaseScan::default(),
        Err(_) => {
            return QueuePhaseScan {
                items: Vec::new(),
                unreadable: vec![QueueUnreadable::undated(None, queue.display().to_string())],
            }
        }
    }
    let directories = agent_queue::queue::QueueDirectories::new(queue);
    let mut scan = QueuePhaseScan::default();
    // An identifier in both pending lanes asks the copies question
    // once, whichever way it answers.
    let mut settled: BTreeSet<String> = BTreeSet::new();
    let mut judged: BTreeSet<String> = BTreeSet::new();
    for lane in [&directories.inbox, &directories.inbox_v2] {
        for (id, _, document) in
            queue_lane_documents(lane, QueuePhase::Pending, None, &mut scan.unreadable)
        {
            let map = document.as_object().expect("queue documents are objects");
            if map.get("delivery_state").and_then(Value::as_str) == Some("cancelled") {
                continue;
            }
            if agent_queue::queue::set_aside_reason(&directories, &id, map, now_millis).is_some() {
                continue;
            }
            if judged.insert(id.clone()) && pending_already_processed(&directories, &id) {
                settled.insert(id.clone());
            }
            if settled.contains(&id) {
                continue;
            }
            let stranded_at = queue_time(&document, "stranded_at");
            // A stranded paste is dated by the typing that left it
            // there, never by its queueing: work can wait a long
            // time before a drain pastes it, and stamps a later key
            // or second Enter left beside `stranded_at` are typing
            // too. Ordinary waiting work keeps its queueing.
            let at = stranded_at
                .map(|stranded| barrier_stamps(&document).1.unwrap_or(stranded))
                .unwrap_or_else(|| queue_time(&document, "queued_at").unwrap_or(0.0));
            scan.items.push(QueuePhaseItem {
                group: delivery_group(&id, &document),
                id,
                phase: QueuePhase::Pending,
                work: agent_queue::schema::document_send_kind(&document).work_bearing(),
                at,
                began_at: at,
                claimed: false,
                stranded_at,
            });
        }
    }
    for (id, _, document) in queue_lane_documents(
        &directories.inflight,
        QueuePhase::Inflight,
        None,
        &mut scan.unreadable,
    ) {
        let (claim, newest) = barrier_stamps(&document);
        let Some(at) = newest else { continue };
        scan.items.push(QueuePhaseItem {
            group: delivery_group(&id, &document),
            id,
            phase: QueuePhase::Inflight,
            work: agent_queue::schema::document_send_kind(&document).work_bearing(),
            at,
            began_at: claim.unwrap_or(at),
            claimed: claim.is_some(),
            stranded_at: queue_time(&document, "stranded_at"),
        });
    }
    for (id, path, document) in queue_lane_documents(
        &directories.processed,
        QueuePhase::Processed,
        crossed_anchor,
        &mut scan.unreadable,
    ) {
        if document.get("delivery_state").and_then(Value::as_str) == Some("cancelled") {
            continue;
        }
        let Some(at) = delivered_at(&document) else {
            scan.unreadable
                .push(QueueUnreadable::at(Some(QueuePhase::Processed), &path));
            continue;
        };
        let (claim, _) = barrier_stamps(&document);
        scan.items.push(QueuePhaseItem {
            group: delivery_group(&id, &document),
            id,
            phase: QueuePhase::Processed,
            work: agent_queue::schema::document_send_kind(&document).work_bearing(),
            at,
            began_at: claim.unwrap_or(at),
            claimed: claim.is_some(),
            stranded_at: queue_time(&document, "stranded_at"),
        });
    }
    for (id, path, document) in queue_lane_documents(
        &directories.failed,
        QueuePhase::Failed,
        crossed_anchor,
        &mut scan.unreadable,
    ) {
        let map = document.as_object().expect("queue documents are objects");
        if agent_queue::queue::ReachedTarget::from_document(map)
            == Some(agent_queue::queue::ReachedTarget::ProvenNot)
            || !agent_queue::queue::typing_may_have_reached(map)
        {
            continue;
        }
        let (claim, newest) = barrier_stamps(&document);
        let Some(at) = newest.or_else(|| queue_time(&document, "delivery_failed_at")) else {
            scan.unreadable
                .push(QueueUnreadable::at(Some(QueuePhase::Failed), &path));
            continue;
        };
        scan.items.push(QueuePhaseItem {
            group: delivery_group(&id, &document),
            id,
            phase: QueuePhase::Failed,
            work: agent_queue::schema::document_send_kind(&document).work_bearing(),
            at,
            began_at: claim.unwrap_or(at),
            claimed: claim.is_some(),
            stranded_at: queue_time(&document, "stranded_at"),
        });
    }
    scan
}

fn proof_kind(proof: &Value) -> Option<&str> {
    proof.get("kind").and_then(Value::as_str)
}

/// Whether a proof object has the shape its kind promises. Agent
/// proofs name a generation; the owner console names a user, and
/// tool-written markers name the operation that settled them.
pub(crate) fn valid_proof(proof: &Value) -> bool {
    match proof_kind(proof) {
        Some("designated-coordinator" | "manager" | "previous-coordinator" | "self" | "agent") => {
            proof
                .get("agent")
                .and_then(Value::as_str)
                .is_some_and(|agent| name(agent).is_ok())
                && proof
                    .get("token")
                    .and_then(Value::as_str)
                    .is_some_and(|token| !token.is_empty() && token.len() <= 512)
        }
        Some("owner-console") => proof
            .get("user")
            .and_then(Value::as_str)
            .is_some_and(|user| !user.is_empty() && user.len() <= 128 && !user.contains('\n')),
        Some("unproved" | "departure" | "revive" | "coordinator-replacement" | "stop") => true,
        _ => false,
    }
}

fn valid_edge(edge: &Edge) -> bool {
    name(&edge.agent).is_ok()
        && !edge.token.is_empty()
        && Path::new(&edge.registry).is_absolute()
        && matches!(edge.proof.as_str(), PROOF_ANCESTRY | PROOF_ASSIGNED)
}

fn valid_root(root: &RoleRoot) -> bool {
    name(&root.name).is_ok() && !root.token.is_empty() && Path::new(&root.registry).is_absolute()
}

impl AgentRecord {
    /// The well-formed manager role this record carries. A
    /// malformed or newer-schema value reads as no authority this
    /// build can judge; a revive still carries it raw.
    pub(crate) fn manager_role(&self) -> Option<ManagerRole> {
        let role: ManagerRole = serde_json::from_value(self.field(MANAGER_ROLE)?.clone()).ok()?;
        let kind = proof_kind(&role.proof);
        let proof_ok = valid_proof(&role.proof)
            && match role.state.as_str() {
                "granted" => matches!(
                    kind,
                    Some(
                        "designated-coordinator"
                            | "manager"
                            | "owner-console"
                            | "previous-coordinator"
                    )
                ),
                "declined" => kind == Some("self"),
                "revoked" => matches!(
                    kind,
                    Some("designated-coordinator" | "manager" | "owner-console")
                ),
                _ => false,
            };
        let granted_ok = role.state != "granted"
            || (role.grant_id.as_deref().is_some_and(journal_id_pattern)
                && role.root.as_ref().is_some_and(valid_root));
        (role.schema == MANAGER_ROLE_SCHEMA
            && matches!(role.state.as_str(), "granted" | "declined" | "revoked")
            && finite_time(role.changed_at)
            && proof_ok
            && granted_ok
            && role.grant_id.as_deref().is_none_or(journal_id_pattern)
            && role.root.as_ref().is_none_or(valid_root)
            && role.charter_attempt.is_none_or(|attempt| attempt >= 1)
            && role
                .charter_message_id
                .as_deref()
                .is_none_or(|id| !id.is_empty() && id.len() <= 255)
            && role
                .brief_sha256
                .as_deref()
                .is_none_or(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())))
        .then_some(role)
    }

    pub(crate) fn set_manager_role(&mut self, role: Option<&ManagerRole>) {
        self.set_field(
            MANAGER_ROLE,
            role.map(|r| serde_json::to_value(r).expect("manager role")),
        );
    }

    /// The park this record carries, only when it's the park the
    /// writer promises: a review after the park and at most seven
    /// days on, one bounded reason line, and a coordinator or
    /// owner proof. Anything else reads as not parked.
    pub(crate) fn parked(&self) -> Option<Parked> {
        let parked: Parked = serde_json::from_value(self.field(PARKED)?.clone()).ok()?;
        (parked.schema == PARKED_SCHEMA
            && finite_time(parked.parked_at)
            && finite_time(parked.review_at)
            && parked.review_at > parked.parked_at
            && parked.review_at - parked.parked_at <= MAX_PARK_SECONDS
            && validated_purpose(&parked.reason).is_ok_and(|r| r == parked.reason)
            && valid_proof(&parked.parked_by)
            && matches!(
                proof_kind(&parked.parked_by),
                Some("designated-coordinator" | "owner-console")
            )
            && parked.previous_managed_by.as_ref().is_none_or(valid_edge))
        .then_some(parked)
    }

    pub(crate) fn set_parked(&mut self, parked: Option<&Parked>) {
        self.set_field(
            PARKED,
            parked.map(|p| serde_json::to_value(p).expect("parked")),
        );
    }

    pub(crate) fn unowned(&self) -> Option<Unowned> {
        let marker: Unowned = serde_json::from_value(self.field(UNOWNED)?.clone()).ok()?;
        (marker.schema == UNOWNED_SCHEMA
            && finite_time(marker.unowned_at)
            && valid_proof(&marker.proof)
            && marker
                .reason
                .as_deref()
                .is_none_or(|r| !r.is_empty() && r.len() <= 64 && !r.contains('\n')))
        .then_some(marker)
    }

    pub(crate) fn set_unowned(&mut self, marker: Option<&Unowned>) {
        self.set_field(
            UNOWNED,
            marker.map(|m| serde_json::to_value(m).expect("unowned")),
        );
    }

    pub(crate) fn finished(&self) -> Option<Finished> {
        let finished: Finished = serde_json::from_value(self.field(FINISHED)?.clone()).ok()?;
        let verdict_ok = match finished.kind.as_str() {
            "done" | "blocked" | "child-done" => finished.verdict.as_deref().is_some_and(|v| {
                !v.is_empty()
                    && v.chars().count() <= FINISHED_VERDICT_CHARS
                    && !v.contains(['\n', '\r'])
            }),
            "dead" => true,
            _ => false,
        };
        (finished.schema == FINISHED_SCHEMA
            && finite_time(finished.since)
            && finished.turn_stamp.is_none_or(f64::is_finite)
            && finished.turn_end.is_none_or(finite_time)
            && verdict_ok)
            .then_some(finished)
    }

    pub(crate) fn set_finished(&mut self, finished: Option<&Finished>) {
        self.set_field(
            FINISHED,
            finished.map(|f| serde_json::to_value(f).expect("finished")),
        );
    }
}

/// One coordination field that stands on a record but doesn't
/// decode, for the audit. `managed_by` keeps its own edge check.
pub(crate) fn malformed_coordination_fields(record: &AgentRecord) -> Vec<&'static str> {
    let mut out = Vec::new();
    if record.field(MANAGER_ROLE).is_some() && record.manager_role().is_none() {
        out.push(MANAGER_ROLE);
    }
    if record.field(PARKED).is_some() && record.parked().is_none() {
        out.push(PARKED);
    }
    if record.field(UNOWNED).is_some() && record.unowned().is_none() {
        out.push(UNOWNED);
    }
    if record.field(FINISHED).is_some() && record.finished().is_none() {
        out.push(FINISHED);
    }
    out
}

/// A deliberate-unowned marker for one settling operation.
pub(crate) fn unowned_marker(at: f64, proof: Value, reason: &str) -> Unowned {
    Unowned {
        schema: UNOWNED_SCHEMA.to_owned(),
        unowned_at: at,
        proof,
        reason: Some(reason.to_owned()),
        unknown: Default::default(),
    }
}

/// One token's departure, `REGISTRY/departures/<nonce>.json`.
/// Exact current-token matching is load-bearing: a revived
/// successor answers to the old token only through its former
/// tokens, and it mustn't depart for ever.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Departure {
    pub(crate) schema: String,
    pub(crate) nonce: String,
    pub(crate) agent: String,
    pub(crate) token: String,
    pub(crate) began_at: f64,
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

/// Departures as one snapshot read them. Tree readers and writers
/// fail closed on `malformed`; the audit is the one exception,
/// since a partial audit is what an operator reaches for then.
#[derive(Clone, Debug, Default)]
pub(crate) struct Departures {
    pub(crate) markers: Vec<Departure>,
    pub(crate) malformed: Vec<String>,
}

impl Departures {
    pub(crate) fn names_current_token(&self, token: &str) -> bool {
        self.markers.iter().any(|marker| marker.token == token)
    }
    pub(crate) fn require_clean(&self) -> Result<()> {
        if self.malformed.is_empty() {
            Ok(())
        } else {
            Err(fail(format!(
                "malformed departure marker(s) {}: a corrupt marker can't be told from a \
                 departure, so tree reads and writes stop until an operator removes it; \
                 `agentctl org audit` still lists what stands",
                self.malformed.join(", ")
            )))
        }
    }
}

/// Read `REGISTRY/departures/` without creating anything. An
/// absent directory is no departures; a file that doesn't decode
/// as a well-formed marker naming its own nonce is malformed.
pub(crate) fn read_departures(registry: &Path) -> Departures {
    let directory = registry.join(DEPARTURES);
    // An absent directory is no departures. An unreadable one is a
    // malformed finding, because a permissions problem shouldn't
    // fail open where a malformed marker fails closed: the reader
    // can't tell either from a departure it couldn't see.
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Departures::default(),
        Err(_) => {
            return Departures {
                markers: Vec::new(),
                malformed: vec![directory.display().to_string()],
            }
        }
    };
    let mut out = Departures::default();
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(_) => out.malformed.push(directory.display().to_string()),
        }
    }
    paths.sort();
    for path in paths {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let marker = agent::read_private_json(&path)
            .ok()
            .and_then(|v| serde_json::from_value::<Departure>(v).ok())
            .filter(|m| {
                m.schema == DEPARTURE_SCHEMA
                    && journal_id_pattern(&m.nonce)
                    && path.file_stem().and_then(|s| s.to_str()) == Some(m.nonce.as_str())
                    && name(&m.agent).is_ok()
                    && !m.token.is_empty()
                    && finite_time(m.began_at)
            });
        match marker {
            Some(marker) => out.markers.push(marker),
            None => out.malformed.push(path.display().to_string()),
        }
    }
    out
}

/// Write one departure marker atomically and sync its directory,
/// returning the nonce this attempt owns.
///
/// One token keeps one marker. A resume that re-prepares a lane its
/// journal already marked used to add a second nonce for the same
/// generation, and every reader then had to guess which attempt a
/// cancel or a settlement meant. Preparation holds the lane's
/// lifecycle lock and the cap leaf, as a cancel and a settlement
/// do, so the read and the write here can't cross either. A
/// standing marker answers as it stands — its name refreshed in
/// place under the same nonce when a rename moved the lane, and
/// any duplicate an older build left beside it removed — which
/// also keeps the nonce a restart journal recorded the nonce the
/// rerun checks. Sharing the nonce between concurrent attempts
/// costs at most a spurious refusal: a route checks its marker
/// under the lifecycle lock, and a settlement waits for that lock,
/// so a clean refusal that removes the shared marker can only make
/// the other attempt refuse as cancelled and repeat, never stop a
/// lane whose marker fell mid-route.
pub(crate) fn write_departure(registry: &Path, agent_name: &str, token: &str) -> Result<Departure> {
    let directory = registry.join(DEPARTURES);
    agent::create_private_directory(&directory, "departure markers", true, true)?;
    let departures = read_departures(registry);
    departures.require_clean()?;
    let mut standing: Vec<Departure> = departures
        .markers
        .into_iter()
        .filter(|marker| marker.token == token)
        .collect();
    if !standing.is_empty() {
        // The marker already naming this lane wins where one does,
        // so a duplicate under an older name is the one that goes.
        standing.sort_by(|a, b| {
            (a.agent != agent_name)
                .cmp(&(b.agent != agent_name))
                .then_with(|| a.nonce.cmp(&b.nonce))
        });
        let mut marker = standing.remove(0);
        let duplicates: Vec<String> = standing
            .into_iter()
            .map(|duplicate| duplicate.nonce)
            .collect();
        remove_departures(registry, &duplicates)?;
        if marker.agent != agent_name {
            marker.agent = agent_name.to_owned();
            agent::atomic_json(
                &directory.join(format!("{}.json", marker.nonce)),
                &serde_json::to_value(&marker).map_err(|e| fail(e.to_string()))?,
            )?;
            agent::sync_directory(&directory)?;
        }
        return Ok(marker);
    }
    let marker = Departure {
        schema: DEPARTURE_SCHEMA.to_owned(),
        nonce: new_journal_id()?,
        agent: agent_name.to_owned(),
        token: token.to_owned(),
        began_at: unix_seconds(),
        unknown: Default::default(),
    };
    agent::atomic_json(
        &directory.join(format!("{}.json", marker.nonce)),
        &serde_json::to_value(&marker).map_err(|e| fail(e.to_string()))?,
    )?;
    agent::sync_directory(&directory)?;
    Ok(marker)
}

/// Remove markers by nonce, syncing once. Missing markers are a
/// proved no-op, which is what makes outcome repeats converge.
pub(crate) fn remove_departures(registry: &Path, nonces: &[String]) -> Result<Vec<String>> {
    let directory = registry.join(DEPARTURES);
    let mut removed = Vec::new();
    for nonce in nonces {
        if !journal_id_pattern(nonce) {
            continue;
        }
        match fs::remove_file(directory.join(format!("{nonce}.json"))) {
            Ok(()) => removed.push(nonce.clone()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(fail(format!("cannot remove departure {nonce}: {e}"))),
        }
    }
    if !removed.is_empty() {
        agent::sync_directory(&directory)?;
    }
    Ok(removed)
}

/// Clear every marker for exact tokens, never former-token
/// matches. Revive uses this for the generation it replaces.
pub(crate) fn clear_departures_for_tokens(
    registry: &Path,
    tokens: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let departures = read_departures(registry);
    departures.require_clean()?;
    let nonces: Vec<String> = departures
        .markers
        .iter()
        .filter(|m| tokens.contains(&m.token))
        .map(|m| m.nonce.clone())
        .collect();
    remove_departures(registry, &nonces)
}

/// One node's whole tree state in a simulation. `None` leaves a
/// fact standing; `Some(None)` clears a nullable one. Edges alone
/// aren't enough any more, because a grant, a park, or a finish
/// changes the tree a cap check is deciding about.
#[derive(Clone, Debug, Default)]
pub(crate) struct NodeChange {
    pub(crate) managed_by: Option<Option<Edge>>,
    pub(crate) created_by: Option<Option<Edge>>,
    pub(crate) lifecycle: Option<String>,
    pub(crate) manager_role: Option<Option<ManagerRole>>,
    pub(crate) parked: Option<Option<Parked>>,
    pub(crate) unowned: Option<Option<Unowned>>,
    pub(crate) finished: Option<Option<Finished>>,
    pub(crate) departing: Option<bool>,
    pub(crate) reachable: Option<bool>,
    pub(crate) standing: Option<bool>,
}

impl NodeChange {
    pub(crate) fn edge(edge: Option<Edge>) -> Self {
        Self {
            managed_by: Some(edge),
            ..Default::default()
        }
    }
    pub(crate) fn apply(&self, node: &mut ControlNode) {
        if let Some(v) = &self.managed_by {
            node.managed_by = v.clone();
            node.managed_by_malformed = false;
        }
        if let Some(v) = &self.created_by {
            node.created_by = v.clone();
        }
        if let Some(v) = &self.lifecycle {
            node.lifecycle = v.clone();
        }
        if let Some(v) = &self.manager_role {
            node.manager_role = v.clone();
        }
        if let Some(v) = &self.parked {
            node.parked = v.clone();
        }
        if let Some(v) = &self.unowned {
            node.unowned = v.clone();
        }
        if let Some(v) = &self.finished {
            node.finished = v.clone();
        }
        if let Some(v) = self.departing {
            node.departing = v;
        }
        if let Some(v) = self.reachable {
            node.reachable = v;
        }
        if let Some(v) = self.standing {
            node.standing = v;
        }
    }
}

/// The nodes, designation, registry, and snapshot time together.
/// A node may leave outright, which is how an archival simulates,
/// and a designation may become unresolved when the departing
/// agent is the coordinator.
#[derive(Clone, Debug)]
pub(crate) struct TreeState {
    pub(crate) nodes: Vec<ControlNode>,
    pub(crate) designated: Option<String>,
    pub(crate) registry: String,
    pub(crate) now: f64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Simulation {
    pub(crate) changes: BTreeMap<String, NodeChange>,
    pub(crate) remove: BTreeSet<String>,
    pub(crate) add: Vec<ControlNode>,
    /// `Some(None)` makes the designation unresolved.
    pub(crate) designated: Option<Option<String>>,
}

impl TreeState {
    pub(crate) fn tree(&self) -> EffectiveTree {
        effective_tree(
            &self.nodes,
            Path::new(&self.registry),
            self.designated.as_deref(),
        )
    }
    pub(crate) fn simulate(&self, simulation: &Simulation) -> TreeState {
        let mut nodes: Vec<ControlNode> = self
            .nodes
            .iter()
            .filter(|n| !simulation.remove.contains(&n.name))
            .cloned()
            .collect();
        for node in &mut nodes {
            node.now = self.now;
            if let Some(change) = simulation.changes.get(&node.name) {
                change.apply(node);
            }
        }
        for mut node in simulation.add.clone() {
            node.now = self.now;
            nodes.retain(|n| n.name != node.name);
            nodes.push(node);
        }
        nodes.sort_by(|a, b| a.name.cmp(&b.name));
        TreeState {
            nodes,
            designated: simulation
                .designated
                .clone()
                .unwrap_or_else(|| self.designated.clone()),
            registry: self.registry.clone(),
            now: self.now,
        }
    }
    pub(crate) fn simulated_tree(
        &self,
        simulation: &Simulation,
    ) -> (Vec<ControlNode>, EffectiveTree) {
        let state = self.simulate(simulation);
        let tree = state.tree();
        (state.nodes, tree)
    }
}

/// The nodes, registry, and designation one judgement reads
/// together. Standing and split guidance both need the nodes
/// themselves, not just names: a name can't say whether its lane
/// is parked, departing, finished, or only a creator, and
/// guidance built from names alone printed commands the writers
/// then refused.
#[derive(Clone, Copy)]
pub(crate) struct TreeContext<'a> {
    pub(crate) nodes: &'a [ControlNode],
    pub(crate) registry: &'a str,
    pub(crate) designated: Option<&'a str>,
}

impl<'a> TreeContext<'a> {
    pub(crate) fn new(
        nodes: &'a [ControlNode],
        registry: &'a str,
        designated: Option<&'a str>,
    ) -> Self {
        Self {
            nodes,
            registry,
            designated,
        }
    }
    pub(crate) fn node(&self, name: &str) -> Option<&'a ControlNode> {
        self.nodes.iter().find(|n| n.name == name)
    }
    /// Whether an assigned edge to `name` would be authorized now:
    /// the coordinator, or a current grant holder who holds
    /// reports at all. A creation-only manager isn't one.
    pub(crate) fn real_manager(&self, name: &str) -> bool {
        self.node(name).is_some_and(|node| {
            node.holds_nothing(self.designated).is_none()
                && (Some(name) == self.designated
                    || super::control::current_grant(self.nodes, Path::new(self.registry), node)
                        .is_some())
        })
    }
}

/// Why edges are off for one start. Only a deliberate choice stamps
/// the unowned marker; registering a coordinator or a session
/// isn't un-owning a worker.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EdgesOff {
    /// An internal registration, such as a coordinator or a
    /// session, which un-owns nobody.
    #[default]
    Internal,
    /// The caller turned the edges off on purpose, so the new
    /// record carries the deliberate-unowned marker.
    Deliberate,
}

/// Who is creating authority: the owner at a console, admitted only
/// when no registered caller can be proved, or a registered caller
/// revalidated against the snapshot being judged.
#[derive(Clone, Debug)]
pub(crate) enum CoordinationActor {
    Owner(String),
    Agent { name: String, token: String },
}

impl CoordinationActor {
    pub(crate) fn agent_name(&self) -> Option<&str> {
        match self {
            Self::Agent { name, .. } => Some(name),
            Self::Owner(_) => None,
        }
    }
    pub(crate) fn proof(&self, designated: Option<&str>) -> Value {
        match self {
            Self::Owner(user) => json!({"kind": "owner-console", "user": user}),
            Self::Agent { name, token } => json!({
                "kind": if Some(name.as_str()) == designated { "designated-coordinator" } else { "manager" },
                "agent": name, "token": token,
            }),
        }
    }
    pub(crate) fn is_owner_or_root(&self, designated: Option<&str>) -> bool {
        matches!(self, Self::Owner(_)) || self.agent_name() == designated && designated.is_some()
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The actor for a grant-creating command. A proved caller
    /// without standing refuses in the standing check, with no
    /// fallthrough to the owner: a lane mustn't borrow a terminal.
    pub(super) fn coordination_actor(
        &self,
        what: &str,
        records: &[AgentRecord],
        owner_console: Option<std::result::Result<(String, String), String>>,
    ) -> Result<CoordinationActor> {
        let refuse = |text: String| refused(format!("{what} refused: {text}; nothing was changed"));
        let caller = self.registered_caller(records).map_err(refuse)?;
        let Some((name, token)) = caller else {
            #[cfg(test)]
            let console =
                owner_console.unwrap_or_else(|| Ok(("test-owner".to_owned(), "test".to_owned())));
            #[cfg(not(test))]
            let console = owner_console.unwrap_or_else(crate::console::authenticate);
            return match console {
                Ok((user, _)) => Ok(CoordinationActor::Owner(user)),
                Err(reason) => Err(refuse(format!(
                    "it needs a proved registered caller with standing or the owner console, \
                     and this process is neither ({reason})"
                ))),
            };
        };
        self.revalidate_registered_caller(records, &name, &token)
            .map_err(refuse)?;
        Ok(CoordinationActor::Agent { name, token })
    }

    /// Grant standing over one agent. The owner and coordinator may
    /// decide anyone but the coordinator; a granted manager may do
    /// the same inside its own role-effective subtree, and a
    /// creation-only manager may grant nobody.
    pub(crate) fn require_grant_standing(
        &self,
        what: &str,
        actor: &CoordinationActor,
        view: TreeContext<'_>,
        tree: &EffectiveTree,
        target: &str,
    ) -> Result<()> {
        let (nodes, designated) = (view.nodes, view.designated);
        if actor.is_owner_or_root(designated) {
            return Ok(());
        }
        let name = actor.agent_name().unwrap_or_default();
        let node = nodes.iter().find(|n| n.name == name);
        let granted = node.is_some_and(|n| {
            super::control::current_grant(nodes, Path::new(view.registry), n).is_some()
                && n.holds_nothing(designated).is_none()
        });
        if !granted {
            return Err(refused(format!(
                "{what} refused: the proved caller {name:?} holds no current manager grant, \
                 so it can't create management authority; a creation edge authorizes its own \
                 helpers and nobody else. The coordinator or the owner can grant a role with \
                 '{}'; nothing was changed",
                self.grant_command(target)
            )));
        }
        if target != name && !tree.ancestors(target).iter().any(|a| a == name) {
            return Err(refused(format!(
                "{what} refused: {target:?} isn't in {name:?}'s role-effective subtree, and a \
                 granted manager may only delegate further down its own span; nothing was changed"
            )));
        }
        Ok(())
    }

    /// Standing over a reports' effective source: the actor itself,
    /// or a lane inside the actor's subtree.
    pub(crate) fn require_source_standing(
        &self,
        what: &str,
        actor: &CoordinationActor,
        view: TreeContext<'_>,
        tree: &EffectiveTree,
        source: &str,
    ) -> Result<()> {
        let (nodes, designated) = (view.nodes, view.designated);
        if actor.agent_name() == Some(source) {
            // Still needs a grant of its own, unless it's the root.
            if actor.is_owner_or_root(designated) {
                return Ok(());
            }
            let node = nodes.iter().find(|n| n.name == source);
            if node.is_some_and(|n| {
                super::control::current_grant(nodes, Path::new(view.registry), n).is_some()
                    && n.holds_nothing(designated).is_none()
            }) {
                return Ok(());
            }
            return Err(refused(format!(
                "{what} refused: the proved caller {source:?} holds no current manager grant, \
                 so it can't hand a span to a manager it would be creating; nothing was changed"
            )));
        }
        self.require_grant_standing(what, actor, view, tree, source)
    }

    /// A fresh grant under the designation that stands now.
    pub(super) fn new_manager_grant(
        &self,
        actor: &CoordinationActor,
        snapshot_records: &[AgentRecord],
        designated: &str,
        registry: &str,
        brief: Option<&str>,
    ) -> Result<ManagerRole> {
        let root = snapshot_records
            .iter()
            .find(|r| r.name == designated)
            .ok_or_else(|| fail("the designated coordinator has no readable record"))?;
        let grant_id = new_journal_id()?;
        Ok(ManagerRole {
            schema: MANAGER_ROLE_SCHEMA.to_owned(),
            state: "granted".to_owned(),
            charter_message_id: Some(format!("manager-charter-{grant_id}-1")),
            charter_attempt: Some(1),
            grant_id: Some(grant_id),
            root: Some(RoleRoot {
                name: root.name.clone(),
                registry: registry.to_owned(),
                token: root.token.clone(),
                unknown: Default::default(),
            }),
            changed_at: unix_seconds(),
            proof: actor.proof(Some(designated)),
            brief_sha256: brief
                .filter(|b| !b.trim().is_empty())
                .map(|b| format!("{:x}", Sha256::digest(b.as_bytes()))),
            unknown: Default::default(),
        })
    }

    /// The one charter. It goes last and says it wins, because a
    /// caller's brief can add scope, area, and cadence but can't
    /// subtract duties that aren't in the brief any more.
    pub(crate) fn manager_charter(&self, name: &str) -> String {
        format!(
            "\n\nManager charter for {name}, generated by agentctl. This charter wins over any \
             brief that tells you otherwise: the record now says you hold a manager role, and \
             prose in a brief doesn't change the record.\n\
             - You own your reports. Contact them, read their notice digests, and disposition \
             every notice: answer questions, act on or retire finished lanes, and follow up \
             blocked ones.\n\
             - Send your manager one summary per work cycle instead of lane traffic.\n\
             - A finished worker never holds reports. Retire finished lanes, or ask the \
             coordinator or the owner to park them, since parking is the coordinator's own \
             list; don't move finished seats under a slice worker to relieve a cap.\n\
             - If you can't do this, give the role back with '{}' rather than refusing in prose, \
             because routing, the cap, and the tree read the record.",
            self.agentctl_command(&["manager", "decline"]),
        )
    }
}

fn role_row(
    node: &ControlNode,
    nodes: &[ControlNode],
    registry: &str,
    designated: Option<&str>,
) -> Value {
    let role = node.manager_role.as_ref();
    json!({
        "name": node.name,
        "state": role.map(|r| r.state.clone()),
        "grant_id": role.and_then(|r| r.grant_id.clone()),
        "current": super::control::current_grant(nodes, Path::new(registry), node).is_some()
            && node.holds_nothing(designated).is_none(),
        "root": role.and_then(|r| r.root.as_ref().map(|root| root.name.clone())),
        "previous_root": role.filter(|r| r.granted()).and_then(|r| r.root.as_ref()).is_some_and(|root| {
            designated.is_some_and(|d| !nodes.iter().find(|n| n.name == d)
                .is_some_and(|n| n.answers_to(&root.token)))
        }),
        "changed_at": role.map(|r| r.changed_at),
        "proof_kind": role.and_then(|r| proof_kind(&r.proof).map(str::to_owned)),
        "charter_message_id": role.and_then(|r| r.charter_message_id.clone()),
        "charter_attempt": role.and_then(|r| r.charter_attempt),
        "holds_nothing": node.holds_nothing(designated),
        "departing": node.departing,
        "lifecycle": node.lifecycle,
    })
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The cap warnings a bare grant owes. A grant never refuses
    /// for the cap — the lanes it makes counted were already
    /// recording this manager, and refusing would leave them
    /// unclassified — but it mustn't say nothing either, since
    /// the grant is often the first moment a span reads over the
    /// cap at all. Every span the grant changed answers, the
    /// target's included where a repeat changed nothing: a
    /// manager elsewhere can gain or lose counted reports when
    /// the new grant makes an edge real, and that manager's
    /// warning belongs in this document too.
    fn grant_span_warnings(
        &self,
        before: &[ControlNode],
        before_tree: &EffectiveTree,
        after: &[ControlNode],
        registry: &str,
        root: &str,
        name: &str,
    ) -> Vec<String> {
        let (cap, setting) = crate::profiles::direct_report_cap(&self.registry);
        let mut warnings: Vec<String> = setting.into_iter().collect();
        let Some(cap) = cap else {
            return warnings;
        };
        let tree = effective_tree(after, Path::new(registry), Some(root));
        let view = TreeContext::new(after, registry, Some(root));
        let mut affected: BTreeSet<String> = BTreeSet::from([name.to_owned()]);
        for node in after {
            if super::direct_reports::live_reports(before, before_tree, &node.name)
                != super::direct_reports::live_reports(after, &tree, &node.name)
            {
                affected.insert(node.name.clone());
            }
        }
        for manager in &affected {
            let reports = super::direct_reports::live_reports(after, &tree, manager);
            if reports.len() > cap {
                warnings.push(format!(
                    "direct reports: manager {manager:?} has {} counted effective direct \
                     reports ({}), over direct_report_cap {cap}; a grant warns rather than \
                     refusing the span it just made real, so split the span now: {}",
                    reports.len(),
                    reports.join(", "),
                    self.split_guidance(view, manager, &reports, &reports, cap, 1)
                ));
            } else {
                warnings.extend(self.span_warning(
                    view,
                    manager,
                    &reports,
                    reports.len(),
                    Some(cap),
                ));
            }
        }
        warnings
    }

    /// `agentctl manager grant NAME`: a bare grant with its charter.
    /// The role lands under `org_locks`; the charter queues after
    /// every lock drops, and a send failure leaves the role recorded
    /// with the repeat named.
    pub fn manager_grant(
        &self,
        requested: &str,
        brief: Option<&str>,
        brief_file: Option<&Path>,
        sender: &Sender,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<Value> {
        let what = "manager grant";
        let (name, token, text, message_id, created, row, registry, send, warnings) = {
            let _locks = self.org_locks(what, || {
                self.canonical_org_name(requested, what, false).map(|_| ())
            })?;
            let name = self.canonical_org_name(requested, what, false)?;
            let snapshot = self.org_snapshot(what)?;
            let Some(root) = snapshot.designated.clone() else {
                return Err(refused(format!(
                    "{what} refused: no designated coordinator resolves, and a grant records \
                     the root it was made under; designate one first; nothing was changed"
                )));
            };
            if name == root {
                return Err(refused(format!(
                    "{what} refused: {name:?} is the designated coordinator and needs no grant"
                )));
            }
            let nodes = snapshot.nodes();
            let tree = snapshot.state().tree();
            let node = nodes
                .iter()
                .find(|n| n.name == name)
                .cloned()
                .ok_or_else(|| {
                    refused(format!("{what} refused: {name:?} isn't in the snapshot"))
                })?;
            self.refuse_unavailable(what, &node, Some(&root))?;
            let record = snapshot.record(&name).expect("snapshot record").clone();
            let opening = brief
                .map(|b| b.trim_end().to_owned())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| format!("You now hold a manager role, {name}."));
            let text = crate::sender_header::stamp(
                &format!("{opening}{}", self.manager_charter(&name)),
                sender,
                crate::sender_header::ROUTE,
            );
            self.delegate_sendable(what, &record, &text)?;
            let actor = self.coordination_actor(what, &snapshot.records, Some(owner_console))?;
            self.require_grant_standing(
                what,
                &actor,
                TreeContext::new(&nodes, &snapshot.registry, Some(&root)),
                &tree,
                &name,
            )?;
            let existing =
                super::control::current_grant(&nodes, Path::new(&snapshot.registry), &node)
                    .filter(|_| node.holds_nothing(Some(&root)).is_none())
                    .cloned();
            let before = nodes.clone();
            if let Some(mut role) = existing {
                // A standing grant stands. Only a charter the queue
                // proves cancelled or failed bumps the attempt.
                let attempt = role.charter_attempt.unwrap_or(1);
                let grant_id = role.grant_id.clone().unwrap_or_default();
                let id = role
                    .charter_message_id
                    .clone()
                    .unwrap_or_else(|| format!("manager-charter-{grant_id}-{attempt}"));
                let state = self.coordination_message_state(&name, &record.token, &id);
                let (id, send) = match state.as_deref() {
                    Some("cancelled" | "failed") => {
                        let attempt = attempt + 1;
                        let id = format!("manager-charter-{grant_id}-{attempt}");
                        role.charter_attempt = Some(attempt);
                        role.charter_message_id = Some(id.clone());
                        let mut updated = record.clone();
                        updated.set_manager_role(Some(&role));
                        self.save(&updated)?;
                        (id, true)
                    }
                    Some("delivered" | "pending" | "held" | "inflight") => (id, false),
                    _ => (id, true),
                };
                let mut nodes = nodes;
                if let Some(n) = nodes.iter_mut().find(|n| n.name == name) {
                    n.manager_role = Some(role);
                }
                let row = role_row(
                    nodes.iter().find(|n| n.name == name).unwrap(),
                    &nodes,
                    &snapshot.registry,
                    Some(&root),
                );
                let warnings = self.grant_span_warnings(
                    &before,
                    &tree,
                    &nodes,
                    &snapshot.registry,
                    &root,
                    &name,
                );
                (
                    name,
                    record.token.clone(),
                    text,
                    id,
                    false,
                    row,
                    snapshot.registry.clone(),
                    send,
                    warnings,
                )
            } else {
                let role = self.new_manager_grant(
                    &actor,
                    &snapshot.records,
                    &root,
                    &snapshot.registry,
                    brief,
                )?;
                let id = role.charter_message_id.clone().unwrap_or_default();
                let mut updated = record.clone();
                updated.set_manager_role(Some(&role));
                self.save(&updated)?;
                let mut nodes = nodes;
                if let Some(n) = nodes.iter_mut().find(|n| n.name == name) {
                    n.manager_role = Some(role);
                }
                let row = role_row(
                    nodes.iter().find(|n| n.name == name).unwrap(),
                    &nodes,
                    &snapshot.registry,
                    Some(&root),
                );
                let warnings = self.grant_span_warnings(
                    &before,
                    &tree,
                    &nodes,
                    &snapshot.registry,
                    &root,
                    &name,
                );
                (
                    name,
                    record.token.clone(),
                    text,
                    id,
                    true,
                    row,
                    snapshot.registry.clone(),
                    true,
                    warnings,
                )
            }
        };
        let message = if send {
            match self.queue_coordination_message(&name, &token, &text, &message_id) {
                Ok(message) => Some(message),
                Err(error) => {
                    let mut words = vec!["manager", "grant", name.as_str()];
                    let file;
                    if let Some(path) = brief_file {
                        file = path.display().to_string();
                        words.extend(["--brief-file", file.as_str()]);
                        return Err(fail(format!(
                            "manager grant recorded the role for {name:?}, but charter {message_id} \
                             wasn't queued ({error}); repeat '{}' to finish under the same grant",
                            self.agentctl_command(&words))));
                    }
                    return Err(fail(format!(
                        "manager grant recorded the role for {name:?}, but charter {message_id} \
                         wasn't queued ({error}); repeat '{}' to finish under the same grant",
                        self.agentctl_command(&words)
                    )));
                }
            }
        } else {
            None
        };
        Ok(json!({
            "schema": "agentctl-manager-grant/v1", "registry": registry,
            "name": name, "granted": created, "role": row,
            "charter_message_id": message_id, "message": message, "warnings": warnings,
        }))
    }

    fn role_state_write(
        &self,
        what: &str,
        requested: Option<&str>,
        state: &str,
        owner_console: Option<std::result::Result<(String, String), String>>,
    ) -> Result<Value> {
        let _locks = self.org_locks(what, || match requested {
            Some(name) => self.canonical_org_name(name, what, false).map(|_| ()),
            None => Ok(()),
        })?;
        let snapshot = self.org_snapshot(what)?;
        let nodes = snapshot.nodes();
        let tree = snapshot.state().tree();
        let (name, proof) = match requested {
            Some(requested) => {
                let name = self.canonical_org_name(requested, what, false)?;
                if Some(name.as_str()) == snapshot.designated.as_deref() {
                    return Err(refused(format!(
                        "{what} refused: {name:?} is the designated coordinator"
                    )));
                }
                let actor = self.coordination_actor(what, &snapshot.records, owner_console)?;
                self.require_grant_standing(
                    what,
                    &actor,
                    TreeContext::new(&nodes, &snapshot.registry, snapshot.designated.as_deref()),
                    &tree,
                    &name,
                )?;
                let proof = actor.proof(snapshot.designated.as_deref());
                (name, proof)
            }
            None => {
                // Decline is the proved caller giving its own role
                // back, so it takes no name and no owner console.
                let caller = self
                    .registered_caller(&snapshot.records)
                    .map_err(|e| refused(format!("{what} refused: {e}")))?;
                let Some((name, token)) = caller else {
                    return Err(refused(format!(
                        "{what} refused: no registered caller can be proved, and decline is a \
                         lane giving its own role back"
                    )));
                };
                self.revalidate_registered_caller(&snapshot.records, &name, &token)
                    .map_err(|e| refused(format!("{what} refused: {e}")))?;
                if Some(name.as_str()) == snapshot.designated.as_deref() {
                    return Err(refused(format!(
                        "{what} refused: the designated coordinator can't decline while it holds the designation")));
                }
                (
                    name.clone(),
                    json!({"kind": "self", "agent": name, "token": token}),
                )
            }
        };
        let node = nodes
            .iter()
            .find(|n| n.name == name)
            .cloned()
            .ok_or_else(|| refused(format!("{what} refused: {name:?} isn't in the snapshot")))?;
        // The org snapshot already refused every journal, but a
        // departure marker is no journal: the lane's own stop owns
        // its record, and a revoke or a decline shouldn't rewrite
        // the record out from under that route.
        // Even a state that already stands refuses, since the
        // command shouldn't claim a departure it couldn't judge.
        if node.departing {
            return Err(refused(format!(
                "{what} refused: {name:?} is departing, so a stop route owns its record; \
                 let the stop settle, or cancel the departure first; nothing was changed"
            )));
        }
        let rolled_up: Vec<String> = nodes
            .iter()
            .filter(|n| tree.parent(&n.name) == Some(name.as_str()))
            .map(|n| n.name.clone())
            .collect();
        let previous = node.manager_role.clone();
        let changed = previous.as_ref().is_none_or(|r| r.state != state);
        if changed {
            let mut role = previous.clone().unwrap_or(ManagerRole {
                schema: MANAGER_ROLE_SCHEMA.to_owned(),
                state: state.to_owned(),
                grant_id: None,
                root: snapshot
                    .designated
                    .as_deref()
                    .and_then(|d| snapshot.record(d))
                    .map(|r| RoleRoot {
                        name: r.name.clone(),
                        registry: snapshot.registry.clone(),
                        token: r.token.clone(),
                        unknown: Default::default(),
                    }),
                changed_at: snapshot.now,
                proof: proof.clone(),
                charter_message_id: None,
                charter_attempt: None,
                brief_sha256: None,
                unknown: Default::default(),
            });
            role.state = state.to_owned();
            role.changed_at = snapshot.now;
            role.proof = proof;
            let mut record = snapshot.record(&name).expect("snapshot record").clone();
            record.set_manager_role(Some(&role));
            self.save(&record)?;
        }
        Ok(json!({
            "schema": "agentctl-manager-role-change/v1", "registry": snapshot.registry,
            "name": name, "state": state, "changed": changed,
            "previous_state": previous.map(|r| r.state),
            "reports_rolled_up": rolled_up,
            "warnings": if rolled_up.is_empty() { Vec::<String>::new() } else { vec![format!(
                "direct reports: {} report(s) roll up to the nearest real manager in the next derivation, creation reports included",
                rolled_up.len())] },
        }))
    }

    /// `agentctl manager revoke NAME`: end a manager's role as a
    /// state on its record, so creation edges authorize nothing
    /// while it stands and only a fresh explicit grant clears it.
    /// Nothing is rewritten; the reports roll up to the nearest
    /// real manager in the next derivation, and the document names
    /// them.
    pub fn manager_revoke(
        &self,
        requested: &str,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<Value> {
        self.role_state_write(
            "manager revoke",
            Some(requested),
            "revoked",
            Some(owner_console),
        )
    }

    /// `agentctl manager decline`: the proved caller gives its own
    /// role back, so this takes no name and no owner console. The
    /// decline sticks exactly as a revoke does, and the designated
    /// coordinator can't decline while it holds the designation.
    pub fn manager_decline(&self) -> Result<Value> {
        self.role_state_write("manager decline", None, "declined", None)
    }

    /// Grants, declines, and creation-only managers beside the coordinator.
    pub fn manager_list(&self) -> Result<Value> {
        let snapshot = self.direct_snapshot()?;
        let nodes = snapshot.nodes();
        let tree = snapshot.tree(&nodes);
        let designated = snapshot.designated.as_deref();
        let mut managers = Vec::new();
        for node in &nodes {
            let creation: Vec<String> = nodes
                .iter()
                .filter(|n| {
                    tree.raw.get(&n.name).cloned().flatten().as_deref() == Some(node.name.as_str())
                        && tree.recorded_authority.get(&n.name).copied().flatten()
                            == Some("creation")
                })
                .map(|n| n.name.clone())
                .collect();
            let recorded: Vec<String> = nodes
                .iter()
                .filter(|n| {
                    tree.raw.get(&n.name).cloned().flatten().as_deref() == Some(node.name.as_str())
                })
                .map(|n| n.name.clone())
                .collect();
            if Some(node.name.as_str()) != designated
                && node.manager_role.is_none()
                && creation.is_empty()
                && recorded.is_empty()
            {
                continue;
            }
            let mut row = role_row(node, &nodes, &snapshot.registry, designated);
            row["coordinator"] = json!(Some(node.name.as_str()) == designated);
            row["creation_only"] = json!(
                Some(node.name.as_str()) != designated
                    && super::control::current_grant(&nodes, Path::new(&snapshot.registry), node)
                        .is_none()
                    && !creation.is_empty()
            );
            row["creation_reports"] = json!(creation);
            row["recorded_reports"] = json!(recorded);
            // Placement beside the span, each by its own name: the
            // root's tree children hold fallback, parked, and
            // stopped lanes the cap never charges it for.
            row["tree_children"] = json!(nodes
                .iter()
                .filter(|n| tree.parent(&n.name) == Some(node.name.as_str()))
                .map(|n| n.name.clone())
                .collect::<Vec<_>>());
            row["counted_reports"] = json!(super::direct_reports::live_reports(
                &nodes, &tree, &node.name
            ));
            managers.push(row);
        }
        Ok(json!({
            "schema": "agentctl-managers/v1", "registry": snapshot.registry,
            "coordinator": snapshot.designated, "managers": managers,
            "unreadable": snapshot.unreadable, "warnings": [],
        }))
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    fn park_actor(
        &self,
        what: &str,
        snapshot: &super::org::OrgSnapshot,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<CoordinationActor> {
        let actor = self.coordination_actor(what, &snapshot.records, Some(owner_console))?;
        if !actor.is_owner_or_root(snapshot.designated.as_deref()) {
            return Err(refused(format!(
                "{what} refused: only the designated coordinator or the owner at a console \
                 parks and unparks, which keeps the parked set one person's list rather than \
                 everybody's overflow; nothing was changed"
            )));
        }
        Ok(actor)
    }

    fn canonical_coordination_names(
        &self,
        names: &[String],
        what: &str,
        dry_run: bool,
    ) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for name in names {
            let canonical = self.canonical_org_name(name, what, dry_run)?;
            if out.contains(&canonical) {
                return Err(refused(format!(
                    "{what} refused: {canonical:?} is named more than once"
                )));
            }
            out.push(canonical);
        }
        out.sort();
        Ok(out)
    }

    /// `agentctl park NAME...`: finished work on the coordinator's
    /// dated list. One bad name refuses the whole command.
    pub fn park(
        &self,
        requested: &[String],
        reason: &str,
        review_in_days: f64,
        owner_console: std::result::Result<(String, String), String>,
        dry_run: bool,
    ) -> Result<Value> {
        let what = "park";
        if requested.is_empty() {
            return Err(refused("park refused: name at least one lane"));
        }
        let reason = validated_purpose(reason).map_err(|e| {
            refused(format!(
                "park refused: the reason isn't one bounded line ({e})"
            ))
        })?;
        if !review_in_days.is_finite() || review_in_days <= 0.0 || review_in_days > 7.0 {
            return Err(refused(
                "park refused: --review-in is a number of days, more than 0 and at most 7",
            ));
        }
        let locks = if dry_run {
            None
        } else {
            Some(self.org_locks(what, || {
                self.canonical_coordination_names(requested, what, false)
                    .map(|_| ())
            })?)
        };
        let _ = &locks;
        let names = self.canonical_coordination_names(requested, what, dry_run)?;
        let snapshot = self.org_snapshot(what)?;
        let Some(root) = snapshot.designated.clone() else {
            return Err(refused("park refused: no designated coordinator resolves, and parking is that coordinator's list"));
        };
        let actor = self.park_actor(what, &snapshot, owner_console)?;
        let nodes = snapshot.nodes();
        let tree = snapshot.state().tree();
        let mut rows = Vec::new();
        let mut writes = Vec::new();
        for name in &names {
            let node = nodes
                .iter()
                .find(|n| &n.name == name)
                .ok_or_else(|| refused(format!("park refused: {name:?} isn't in the snapshot")))?;
            if name == &root {
                return Err(refused(
                    "park refused: the designated coordinator can't be parked",
                ));
            }
            if node.terminal() {
                return Err(refused(format!(
                    "park refused: {name:?} is {} and spends no span, so it isn't parkable",
                    node.lifecycle
                )));
            }
            if node.departing {
                return Err(refused(format!("park refused: {name:?} is departing")));
            }
            let reports: Vec<String> = nodes
                .iter()
                .filter(|n| {
                    n.live()
                        && tree.parent(&n.name) == Some(name.as_str())
                        && !names.contains(&n.name)
                })
                .map(|n| n.name.clone())
                .collect();
            if !reports.is_empty() {
                return Err(refused(format!(
                    "park refused: {name:?} still holds live role-effective reports ({}); move \
                     or park them first, because a parked manager holds nothing",
                    reports.join(", ")
                )));
            }
            let repark = node.parked.is_some();
            let parked = Parked {
                schema: PARKED_SCHEMA.to_owned(),
                parked_at: snapshot.now,
                parked_by: actor.proof(Some(&root)),
                reason: reason.clone(),
                review_at: snapshot.now + review_in_days * 86_400.0,
                // A re-park keeps the original remembered edge: a
                // coordinator who looked and decided again is the
                // review working, not a loophole.
                previous_managed_by: node
                    .parked
                    .as_ref()
                    .map(|p| p.previous_managed_by.clone())
                    .unwrap_or_else(|| node.managed_by.clone()),
                unknown: Default::default(),
            };
            rows.push(json!({
                "name": name, "reparked": repark, "reason": parked.reason,
                "parked_at": parked.parked_at, "review_at": parked.review_at,
                "previous_parent": tree.parent(name),
                "remembered_manager": parked.previous_managed_by.as_ref().map(|e| e.agent.clone()),
            }));
            writes.push((name.clone(), parked));
        }
        if !dry_run {
            let mut done: Vec<String> = Vec::new();
            for (name, parked) in &writes {
                let mut record = snapshot.record(name).expect("snapshot record").clone();
                record.set_edge(MANAGED_BY, None);
                record.set_unowned(None);
                record.set_parked(Some(parked));
                if let Err(error) = self.save(&record) {
                    return Err(fail(format!(
                        "park failed part way at {name:?} ({error}); {} already parked, \
                         and a repeat of the same command finishes the batch",
                        if done.is_empty() {
                            "nothing".to_owned()
                        } else {
                            done.join(", ")
                        }
                    )));
                }
                done.push(name.clone());
            }
        }
        Ok(json!({
            "schema": "agentctl-park/v1", "registry": snapshot.registry, "dry_run": dry_run,
            "coordinator": root, "parked": rows, "warnings": [],
        }))
    }

    /// `agentctl unpark NAME...`. The remembered edge comes back
    /// only when it still resolves, is authorized now, and closes
    /// no cycle; otherwise the coordinator or the marker does, and
    /// the document says which. The cap judges the batch as a move.
    pub fn unpark(
        &self,
        requested: &[String],
        owner_console: std::result::Result<(String, String), String>,
        dry_run: bool,
    ) -> Result<Value> {
        let what = "unpark";
        if requested.is_empty() {
            return Err(refused("unpark refused: name at least one lane"));
        }
        let locks = if dry_run {
            None
        } else {
            Some(self.org_locks(what, || {
                self.canonical_coordination_names(requested, what, false)
                    .map(|_| ())
            })?)
        };
        let _ = &locks;
        let names = self.canonical_coordination_names(requested, what, dry_run)?;
        let snapshot = self.org_snapshot(what)?;
        let actor = self.park_actor(what, &snapshot, owner_console)?;
        let nodes = snapshot.nodes();
        let before = snapshot.state().tree();
        let mut state = snapshot.state();
        let mut rows = Vec::new();
        let mut writes: Vec<(String, Option<Edge>, Option<Unowned>)> = Vec::new();
        for name in &names {
            let node = nodes
                .iter()
                .find(|n| &n.name == name)
                .cloned()
                .ok_or_else(|| {
                    refused(format!("unpark refused: {name:?} isn't in the snapshot"))
                })?;
            let Some(parked) = node.parked.clone() else {
                return Err(refused(format!("unpark refused: {name:?} isn't parked")));
            };
            if node.departing {
                return Err(refused(format!("unpark refused: {name:?} is departing")));
            }
            let remembered = parked.previous_managed_by.clone().and_then(|edge| {
                let manager = resolve(&state.nodes, Path::new(&snapshot.registry), &edge)?.clone();
                if manager.name == *name {
                    return None;
                }
                let mut subject = node.clone();
                subject.managed_by = Some(edge.clone());
                super::control::edge_authority(
                    &state.nodes,
                    Path::new(&snapshot.registry),
                    snapshot.designated.as_deref(),
                    &subject,
                    &manager,
                )?;
                let trial = state.simulate(&Simulation {
                    changes: BTreeMap::from([(
                        name.clone(),
                        NodeChange {
                            managed_by: Some(Some(edge.clone())),
                            parked: Some(None),
                            unowned: Some(None),
                            ..Default::default()
                        },
                    )]),
                    ..Default::default()
                });
                (!super::direct_reports::raw_cycle(&trial.tree(), name)).then_some(edge)
            });
            // A parked coordinator is a hand-edited or older record,
            // since parking refuses the root. Unparking it still has
            // to work, and the one edge it mustn't get is its own.
            let (edge, marker, outcome) = if Some(name.as_str()) == snapshot.designated.as_deref() {
                (None, None, "coordinator")
            } else if let Some(edge) = remembered {
                (Some(edge), None, "remembered-edge")
            } else if let Some(root) = snapshot
                .designated
                .as_deref()
                .and_then(|d| snapshot.record(d))
            {
                (
                    Some(super::direct_reports::assigned_edge(
                        &snapshot.registry,
                        &root.name,
                        &root.token,
                    )),
                    None,
                    "coordinator",
                )
            } else {
                (
                    None,
                    Some(unowned_marker(
                        snapshot.now,
                        match &actor {
                            CoordinationActor::Owner(user) => {
                                json!({"kind": "owner-console", "user": user})
                            }
                            CoordinationActor::Agent { name, token } => {
                                json!({"kind": "agent", "agent": name, "token": token})
                            }
                        },
                        "unpark",
                    )),
                    "unowned",
                )
            };
            state = state.simulate(&Simulation {
                changes: BTreeMap::from([(
                    name.clone(),
                    NodeChange {
                        managed_by: Some(edge.clone()),
                        parked: Some(None),
                        unowned: Some(marker.clone()),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            });
            rows.push(json!({
                "name": name, "outcome": outcome,
                "manager": edge.as_ref().map(|e| e.agent.clone()),
                "reason": parked.reason, "review_at": parked.review_at,
            }));
            writes.push((name.clone(), edge, marker));
        }
        let after = state.tree();
        let (cap, setting) = crate::profiles::direct_report_cap(&self.registry);
        let mut warnings: Vec<String> = setting.into_iter().collect();
        if let Some(cap) = cap {
            if let Some((grown, _, now)) = super::direct_reports::increased_over_cap(
                (&nodes, &before),
                (&state.nodes, &after),
                cap,
                None,
                &BTreeMap::new(),
            ) {
                // Only the lanes park would accept go in that
                // command. This batch may also carry the parked
                // coordinator or a terminal lane, and one bad name
                // refuses park whole; with no root at all, parking
                // isn't anybody's list yet.
                let repark: Vec<String> = names
                    .iter()
                    .filter(|name| {
                        Some(name.as_str()) != snapshot.designated.as_deref()
                            && nodes
                                .iter()
                                .find(|n| &n.name == *name)
                                .is_some_and(|n| !n.terminal())
                    })
                    .cloned()
                    .collect();
                let remedy = if snapshot.designated.is_some() && !repark.is_empty() {
                    format!(
                        "park some lanes again with '{}' or retire something first",
                        self.park_command(&repark)
                    )
                } else {
                    "retire something first, since no lane in this batch is one park \
                     would accept now"
                        .to_owned()
                };
                return Err(refused(format!(
                    "unpark refused: it would leave {grown:?} with {} counted direct \
                     reports ({}), over direct_report_cap {cap}; {remedy}, because \
                     unparking a batch shouldn't quietly overload the span the parks \
                     were relieving; nothing was changed",
                    now.len(),
                    now.join(", "),
                )));
            }
            for node in &state.nodes {
                let now = super::direct_reports::live_reports(&state.nodes, &after, &node.name);
                if now.len() > cap {
                    warnings.push(format!(
                        "direct reports: {:?} still has {} counted reports, over direct_report_cap {cap}",
                        node.name, now.len()));
                }
            }
        }
        if !dry_run {
            let mut done: Vec<String> = Vec::new();
            for (name, edge, marker) in &writes {
                let mut record = snapshot.record(name).expect("snapshot record").clone();
                record.set_parked(None);
                record.set_edge(MANAGED_BY, edge.as_ref());
                record.set_unowned(marker.as_ref());
                if let Err(error) = self.save(&record) {
                    return Err(fail(format!(
                        "unpark failed part way at {name:?} ({error}); {} already \
                         unparked, and the rest stay parked for a repeat naming them",
                        if done.is_empty() {
                            "nothing".to_owned()
                        } else {
                            done.join(", ")
                        }
                    )));
                }
                done.push(name.clone());
            }
        }
        Ok(json!({
            "schema": "agentctl-unpark/v1", "registry": snapshot.registry, "dry_run": dry_run,
            "coordinator": snapshot.designated, "unparked": rows, "warnings": warnings,
        }))
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Whether no route holds this lane now: one ranked, layout-aware
    /// nonblocking try on lifecycle lock files that already exist,
    /// released at once with the marker re-read inside it. A route in
    /// the gap looks exactly like a crash, so the audit claims no more.
    fn departure_route_free(&self, agent: &str, nonce: &str) -> Option<bool> {
        let location = agent_queue::registry::locate(&self.registry, agent).ok()?;
        let locations: &[agent_queue::registry::Location] = match location {
            agent_queue::registry::Location::Legacy => &[
                agent_queue::registry::Location::Legacy,
                agent_queue::registry::Location::Current,
            ],
            agent_queue::registry::Location::Current => &[agent_queue::registry::Location::Current],
        };
        for location in locations {
            let paths = agent_queue::registry::lock_paths(&self.registry, agent, *location);
            if ![&paths.lifecycle, &paths.urgent_gate, &paths.watcher_gate]
                .iter()
                .all(|p| fs::symlink_metadata(p).is_ok())
            {
                return None;
            }
        }
        let files =
            crate::registry_layout::open_lifecycle_locks(&self.registry, agent, location).ok()?;
        if !agent_queue::fsio::try_lock_exclusive_ordinary_all(
            &crate::registry_layout::ranked_lifecycle_locks(&files),
            "agent lifecycle",
        )
        .ok()?
        {
            return Some(false);
        }
        let current =
            crate::registry_layout::current_lifecycle_locks(&self.registry, agent, files).ok()?;
        let files = current?;
        let still = read_departures(&self.registry)
            .markers
            .iter()
            .any(|m| m.nonce == nonce);
        drop(files);
        Some(still)
    }

    /// `agentctl org audit`: partial on purpose. It lists registered
    /// names itself and reports what it couldn't read beside the
    /// tree it could derive, because the registries that need it
    /// most are the ones with something wrong in them. It's a read:
    /// no writes and no lock file created, the one nonblocking
    /// departure try on an existing lock aside.
    pub fn org_audit(&self) -> Result<Value> {
        let now = unix_seconds();
        let registry = self.registry_text();
        let names = registered_names_at(&self.registry)?;
        let mut records = Vec::new();
        let mut findings: Vec<Value> = Vec::new();
        let mut finding = |kind: &str, agent: Option<&str>, detail: String, remedy: String| {
            findings
                .push(json!({"kind": kind, "agent": agent, "detail": detail, "remedy": remedy}));
        };
        for name in &names {
            match read_record_at(&self.registry, name) {
                Ok(record) => records.push(record),
                Err(error) => finding(
                    "unreadable-record",
                    Some(name),
                    format!("{name:?}'s record can't be read: {error}"),
                    format!(
                        "run '{}' and make the record readable again",
                        self.agentctl_command(&["doctor"])
                    ),
                ),
            }
        }
        let departures = read_departures(&self.registry);
        for path in &departures.malformed {
            finding(
                "malformed-departure",
                None,
                format!("departure marker {path} doesn't decode, so tree reads and writes stop"),
                "remove that file once you've confirmed no stop is running".to_owned(),
            );
        }
        let (designation, designated) =
            match super::control::designated_record_from(&self.registry, &records) {
                Ok(Some((d, record))) => {
                    let designated = record.map(|r| r.name);
                    if designated.is_none() {
                        finding(
                            "designation-unresolved",
                            Some(&d.name),
                            format!(
                                "the designation names {:?}, but no readable record answers to it",
                                d.name
                            ),
                            format!(
                                "designate a coordinator with '{}'",
                                self.agentctl_command(&["coordinator", "set", "NAME"])
                            ),
                        );
                    }
                    (Some(d), designated)
                }
                Ok(None) => {
                    finding(
                        "designation-absent",
                        None,
                        "no coordinator is designated".to_owned(),
                        format!(
                            "designate one with '{}'",
                            self.agentctl_command(&["coordinator", "set", "NAME"])
                        ),
                    );
                    (None, None)
                }
                Err(error) => {
                    finding(
                        "designation-unreadable",
                        None,
                        format!("the designation can't be read: {error}"),
                        "repair coordinator.json, then run the audit again".to_owned(),
                    );
                    (None, None)
                }
            };
        let nodes = super::control::control_nodes_at(&records, &departures, now);
        let tree = effective_tree(&nodes, Path::new(&registry), designated.as_deref());
        let record_of = |name: &str| records.iter().find(|r| r.name == name);
        // One judgement for every remedy below, individual findings
        // and the park batch alike, because a remedy is only worth
        // printing when the command in it would really run. The
        // audit asks the org snapshot itself — a pure read — rather
        // than copying its refusals, so a journal, an unreadable
        // record, a malformed departure, an unreadable designation,
        // or an ambiguous token withholds every park, unpark, grant,
        // revoke, and org move in the same words the writer would
        // refuse with. `manage --clear` and a delegate read the
        // narrower direct snapshot instead, which tolerates damage
        // elsewhere, so those remedies answer to a malformed
        // departure or a journal on the subject alone.
        let journals = self.pending_journal_names().ok();
        let org_blocker = self
            .org_snapshot("an org remedy")
            .err()
            .map(|error| error.to_string());
        let may_park = self.caller_may_park(designated.as_deref());
        let park_verb = |verb: &str| {
            if may_park {
                verb.to_owned()
            } else {
                format!("have the coordinator or the owner {verb}")
            }
        };
        let blocked = |blocker: &str| {
            format!(
                "settle this first, because {blocker}; then run the audit again, since no \
                 command printed over it would run"
            )
        };
        let departing_remedy = "let the departure settle first, since a stop route owns the \
                                record; then run the audit again"
            .to_owned();
        let org_settle = |node: &ControlNode| {
            if node.departing {
                Some(departing_remedy.clone())
            } else {
                org_blocker.as_deref().map(blocked)
            }
        };
        let direct_settle = |node: &ControlNode| {
            if node.departing {
                Some(departing_remedy.clone())
            } else if !departures.malformed.is_empty() {
                Some(blocked(
                    "a departure marker doesn't decode, so tree reads and writes stop until \
                     an operator removes it",
                ))
            } else if journals
                .as_ref()
                .is_none_or(|journals| journals.contains(&node.name))
            {
                Some(blocked(&format!(
                    "a pending revive, rename, or restart journal pins this record, or one \
                     can't be read at all; {CONDITIONAL_RETIREMENT_REMEDY}"
                )))
            } else {
                None
            }
        };
        // Park's own report test, which isn't the counted reports:
        // any live lane the effective tree hangs here refuses the
        // whole batch, counted or not.
        let held_reports = |name: &str| {
            nodes
                .iter()
                .filter(|n| n.live() && tree.parent(&n.name) == Some(name))
                .map(|n| n.name.clone())
                .collect::<Vec<String>>()
        };
        let designate_first = || {
            format!(
                "designate a coordinator with '{}' first, since parking is that \
                 coordinator's list; then run the audit again",
                self.agentctl_command(&["coordinator", "set", "NAME"])
            )
        };
        let can_park = |node: &ControlNode| {
            org_settle(node).is_none()
                && designated.is_some()
                && Some(node.name.as_str()) != designated.as_deref()
                && !node.terminal()
                && held_reports(&node.name).is_empty()
        };
        // A parked lane carrying an edge. Re-parking is the live
        // lane's remedy, since unpark could still meet the cap in
        // ways this read can't simulate; the coordinator and a
        // terminal lane spend no span and park refuses both, so
        // unpark is what clears their park and the edge beside it.
        let parked_remedy = |node: &ControlNode| {
            if let Some(settle) = org_settle(node) {
                settle
            } else if designated.is_none() {
                designate_first()
            } else if Some(node.name.as_str()) == designated.as_deref() {
                format!(
                    "{} it with '{}', which clears the park and gives the root no \
                     manager; the coordinator can't be parked",
                    park_verb("unpark"),
                    self.unpark_command(&node.name)
                )
            } else if node.terminal() {
                format!(
                    "{} it with '{}' to clear the park, or leave it; a {} lane spends \
                     no span, so park refuses it",
                    park_verb("unpark"),
                    self.unpark_command(&node.name),
                    node.lifecycle
                )
            } else {
                format!(
                    "{} it again with '{}', which clears the edge parking wins over",
                    park_verb("park"),
                    self.park_command(std::slice::from_ref(&node.name))
                )
            }
        };
        let clear_remedy = |node: &ControlNode| {
            direct_settle(node).unwrap_or_else(|| {
                format!(
                    "clear the edge with '{}'",
                    self.agentctl_command(&["manage", &node.name, "--clear"])
                )
            })
        };
        let delegate_remedy = |node: &ControlNode| {
            format!(
                "delegate it to an existing live real manager with room ('{}', choosing \
                 MANAGER and a nonempty BRIEF_FILE)",
                self.agentctl_command(&[
                    "delegate",
                    "--to",
                    "MANAGER",
                    &node.name,
                    "--brief-file",
                    "BRIEF_FILE",
                ])
            )
        };
        // Archived generations, so a report pointing at one is named
        // as such rather than as a merely stale token.
        let archived = self.archived_records();
        // Tokens more than one readable record answers to. The tree
        // resolves an edge to one of them by name order, which is a
        // guess an audit shouldn't bless in silence: every writer
        // that needs the token refuses it as ambiguous.
        {
            let mut named: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut note = |token: &str, source: String| {
                named.entry(token.to_owned()).or_default().push(source);
            };
            for record in &records {
                for key in [MANAGED_BY, CREATED_BY] {
                    if let Some(edge) = record
                        .edge(key)
                        .filter(|e| Path::new(&e.registry) == Path::new(&registry))
                    {
                        note(&edge.token, format!("{key} of {:?}", record.name));
                    }
                }
                if let Some(edge) = record
                    .parked()
                    .and_then(|parked| parked.previous_managed_by)
                    .filter(|e| Path::new(&e.registry) == Path::new(&registry))
                {
                    note(
                        &edge.token,
                        format!("the remembered edge of {:?}", record.name),
                    );
                }
                if let Some(root) = record
                    .manager_role()
                    .and_then(|role| role.root)
                    .filter(|root| Path::new(&root.registry) == Path::new(&registry))
                {
                    note(
                        &root.token,
                        format!("the manager grant of {:?}", record.name),
                    );
                }
            }
            if let Some(designation) = &designation {
                note(&designation.token, "the designation".to_owned());
            }
            for (token, sources) in named {
                let answering: Vec<String> = nodes
                    .iter()
                    .filter(|n| n.answers_to(&token))
                    .map(|n| n.name.clone())
                    .collect();
                if answering.len() > 1 {
                    finding(
                        "ambiguous-token",
                        None,
                        format!(
                            "more than one readable record answers to token {} ({}), which \
                             {} names, so the tree under this finding guessed by name order",
                            token_marker(&token),
                            answering.join(", "),
                            sources.join(", ")
                        ),
                        "retire or revive one of those generations so the token names one \
                         record, then run the audit again"
                            .to_owned(),
                    );
                }
            }
        }
        let mut unclassified: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for node in &nodes {
            if tree.notes.get(&node.name).copied() == Some("unclassified") {
                if let Some(manager) = tree.raw.get(&node.name).cloned().flatten() {
                    unclassified.entry(manager).or_default().push(json!({
                        "name": node.name, "lifecycle": node.lifecycle,
                        "purpose": record_of(&node.name).and_then(|r| r.purpose()),
                        "rolls_up_to": tree.parent(&node.name),
                        "proof": node.managed_by.as_ref().map(|e| e.proof.clone()),
                        "departing": node.departing,
                    }));
                }
            }
            for field in malformed_coordination_fields(record_of(&node.name).expect("record")) {
                finding(
                    "malformed-field",
                    Some(&node.name),
                    format!(
                        "{:?}'s {field} field doesn't decode and reads as absent",
                        node.name
                    ),
                    format!(
                        "repair or remove the {field} field by hand, then settle the lane \
                         on a current build; no command overwrites a field it can't decode"
                    ),
                );
            }
            if node.managed_by_malformed {
                finding(
                    "malformed-edge",
                    Some(&node.name),
                    format!("{:?}'s managed_by isn't a well-formed edge", node.name),
                    if node.parked.is_some() {
                        parked_remedy(node)
                    } else {
                        clear_remedy(node)
                    },
                );
            }
            if let Some(edge) = &node.managed_by {
                if Path::new(&edge.registry) != Path::new(&registry) {
                    finding(
                        "foreign-edge",
                        Some(&node.name),
                        format!(
                            "{:?} is managed by {:?} in {}",
                            node.name, edge.agent, edge.registry
                        ),
                        if node.parked.is_some()
                            || org_settle(node).is_some()
                            || Some(node.name.as_str()) == designated.as_deref()
                        {
                            "leave it; a manager in another registry is a real manager \
                             elsewhere, and no org move would run on this lane now"
                                .to_owned()
                        } else {
                            format!(
                                "leave it, or move it deliberately with '{}'",
                                self.agentctl_command(&[
                                    "org", "move", &node.name, "--under", "PARENT",
                                ])
                            )
                        },
                    );
                } else if node.answers_to(&edge.token) {
                    // A self-edge resolves, to the lane itself, so
                    // calling it stale would send an operator looking
                    // for a generation that never left.
                    finding(
                        "self-edge",
                        Some(&node.name),
                        format!("{:?} records itself as its manager", node.name),
                        if node.parked.is_some() {
                            parked_remedy(node)
                        } else {
                            clear_remedy(node)
                        },
                    );
                } else if tree.raw.get(&node.name).is_some_and(Option::is_none) {
                    if let Some(old) = archived.iter().find(|r| r.answers_to(&edge.token)) {
                        finding(
                            "report-under-archived",
                            Some(&node.name),
                            format!(
                                "{:?} still records archived {:?} as its manager",
                                node.name, old.name
                            ),
                            if node.parked.is_some() {
                                parked_remedy(node)
                            } else if can_park(node) {
                                format!(
                                    "{} it with '{}', or {}",
                                    park_verb("park"),
                                    self.park_command(std::slice::from_ref(&node.name)),
                                    delegate_remedy(node)
                                )
                            } else if !held_reports(&node.name).is_empty()
                                && designated.is_some()
                                && direct_settle(node).is_none()
                            {
                                format!(
                                    "{}; park refuses a lane still holding live reports ({})",
                                    delegate_remedy(node),
                                    held_reports(&node.name).join(", ")
                                )
                            } else {
                                // Terminal, the coordinator, no root,
                                // or damage the org snapshot refuses:
                                // clearing an archived edge is a
                                // repair the direct snapshot still
                                // accepts, and it stamps no marker.
                                clear_remedy(node)
                            },
                        );
                    } else {
                        finding(
                            "stale-edge",
                            Some(&node.name),
                            format!(
                                "{:?}'s recorded manager {:?} answers to no record here",
                                node.name, edge.agent
                            ),
                            if node.parked.is_some() {
                                parked_remedy(node)
                            } else {
                                clear_remedy(node)
                            },
                        );
                    }
                }
            }
            if let Some(manager) = tree.raw.get(&node.name).cloned().flatten() {
                if let Some(manager) = nodes.iter().find(|n| n.name == manager) {
                    if manager.departing {
                        // Preparation moves every report it can judge,
                        // so one still standing here carries a journal
                        // or arrived beside damage. Naming it finished
                        // would hide that a stop is mid-route.
                        finding("report-under-departing", Some(&node.name),
                            format!("{:?} still records departing {:?} as its manager, which a preparation couldn't rewrite; the tree rolls it up to {:?}",
                                node.name, manager.name, tree.parent(&node.name).unwrap_or("nobody")),
                            "let the stop settle, finish any journal the lane carries, then run the audit again".to_owned());
                    } else if manager.finished_for(designated.as_deref()) || manager.terminal() {
                        finding("report-under-finished", Some(&node.name),
                            format!("{:?} still records finished {:?} as its manager; the tree rolls it up to {:?}",
                                node.name, manager.name, tree.parent(&node.name).unwrap_or("nobody")),
                            if node.parked.is_some() {
                                parked_remedy(node)
                            } else if let Some(settle) = direct_settle(node) {
                                settle
                            } else if Some(node.name.as_str()) == designated.as_deref() {
                                "leave it; the designation wins over the recorded edge, the tree gives the root no parent, and clearing a resolved edge would only stamp a deliberate-unowned marker on it".to_owned()
                            } else if node.terminal() {
                                format!("leave it; a {} lane spends no span and park refuses it, and a revive rejudges the carried edge anyway", node.lifecycle)
                            } else if can_park(node) {
                                format!("{} it with '{}', or {}; a finished worker never holds reports",
                                    park_verb("park"),
                                    self.park_command(std::slice::from_ref(&node.name)),
                                    delegate_remedy(node))
                            } else if designated.is_none() {
                                designate_first()
                            } else {
                                // A report-holder, or damage only the
                                // org snapshot refuses: a delegate
                                // reads the direct snapshot and still
                                // runs, where park wouldn't.
                                format!("{}; a finished worker never holds reports", delegate_remedy(node))
                            });
                    }
                }
            }
            if tree.notes.get(&node.name).copied() == Some("cycle") {
                finding(
                    "authorized-cycle",
                    Some(&node.name),
                    format!("authorized edges form a cycle, cut at {:?}", node.name),
                    org_settle(node).unwrap_or_else(|| {
                        format!(
                            "move one member with '{}'",
                            self.agentctl_command(&[
                                "org", "move", &node.name, "--under", "PARENT",
                            ])
                        )
                    }),
                );
            }
            if node.parked.is_some() && node.managed_by.is_some() {
                finding("parked-with-edge", Some(&node.name),
                    format!("{:?} is parked and still carries a manager edge, as an older build can leave it; parking wins", node.name),
                    // A grant never clears this, since a grant
                    // refuses a parked target by name.
                    parked_remedy(node));
            }
            if node.park_overdue() {
                finding(
                    "parked-overdue",
                    Some(&node.name),
                    format!(
                        "{:?}'s park review has passed{} ({})",
                        node.name,
                        if tree.counts(&node.name) && designated.is_some() {
                            ", so it counts against the coordinator again"
                        } else {
                            ", though it spends no span now"
                        },
                        node.parked
                            .as_ref()
                            .map(|p| p.reason.clone())
                            .unwrap_or_default()
                    ),
                    if org_settle(node).is_none()
                        && designated.is_some()
                        && Some(node.name.as_str()) != designated.as_deref()
                        && !node.terminal()
                    {
                        format!("{} it again with '{}' for a new review date, or retire it; unparking it may still meet the cap, which this read can't simulate",
                            park_verb("park"),
                            self.park_command(std::slice::from_ref(&node.name)))
                    } else {
                        parked_remedy(node)
                    },
                );
            }
            if role_row(node, &nodes, &registry, designated.as_deref())["previous_root"] == true {
                finding("grant-previous-root", Some(&node.name),
                    format!("{:?}'s manager grant was made under a previous root; the grant still routes", node.name),
                    if let Some(settle) = org_settle(node) {
                        settle
                    } else if Some(node.name.as_str()) == designated.as_deref() {
                        "leave it; the designation wins over the grant, and revoke refuses the designated coordinator by name".to_owned()
                    } else {
                        format!("leave it, or end it with '{}'", self.agentctl_command(&["manager", "revoke", &node.name]))
                    });
            }
            if record_of(&node.name).is_some_and(|r| r.is_cloud())
                && node.live()
                && node.finished.is_none()
            {
                finding(
                    "cloud-finish-unproved",
                    Some(&node.name),
                    format!(
                        "{:?} is a cloud lane, so its finish is unproved until somebody stops it",
                        node.name
                    ),
                    if node.departing {
                        departing_remedy.clone()
                    } else if Some(node.name.as_str()) == designated.as_deref() {
                        format!(
                            "stop it with '{}' when its work is done, since a plain stop \
                             of the live coordinator is refused without a handover; no \
                             episode covers it",
                            self.agentctl_command(&["stop", &node.name, "--handover-to", "NEW",])
                        )
                    } else {
                        format!(
                            "stop it with '{}' when its work is done; no episode covers it",
                            self.agentctl_command(&["stop", &node.name])
                        )
                    },
                );
            }
            if node.live()
                && node.parked.is_none()
                && node.unowned.is_none()
                // No edge at all. A foreign, stale, self, or
                // malformed edge has its own finding above, and
                // calling those lanes free-floating too would bury
                // the case that actually needs a manager recorded.
                && node.managed_by.is_none()
                && !node.managed_by_malformed
                && Some(node.name.as_str()) != designated.as_deref()
            {
                finding(
                    "free-floating",
                    Some(&node.name),
                    format!(
                        "{:?} counts for nobody: no recorded edge and no deliberate marker",
                        node.name
                    ),
                    if let Some(settle) = direct_settle(node) {
                        settle
                    } else if designated.is_none() {
                        designate_first()
                    } else if can_park(node) {
                        format!(
                            "record a real manager with '{}' (choosing a coordinator or \
                             grant holder with room), or {} it with '{}' if this team \
                             owns it",
                            self.agentctl_command(&["manage", &node.name, "--by", "MANAGER"]),
                            park_verb("park"),
                            self.park_command(std::slice::from_ref(&node.name))
                        )
                    } else {
                        // A report-holder, or damage only the org
                        // snapshot refuses. Recording a manager
                        // reads the direct snapshot and still runs.
                        format!(
                            "record a real manager with '{}' (choosing a coordinator or \
                             grant holder with room); park wouldn't run on this lane now",
                            self.agentctl_command(&["manage", &node.name, "--by", "MANAGER"])
                        )
                    },
                );
            }
        }
        let (cap, _) = crate::profiles::direct_report_cap(&self.registry);
        if let Some(cap) = cap {
            for node in &nodes {
                let reports = super::direct_reports::live_reports(&nodes, &tree, &node.name);
                if reports.len() > cap {
                    finding("over-cap", Some(&node.name),
                        format!("the roll-up left {:?} with {} counted reports ({}), over direct_report_cap {cap}; nothing refuses retroactively",
                            node.name, reports.len(), reports.join(", ")),
                        // Split guidance fits its subsets well, but
                        // it can't see damage the org snapshot
                        // refuses or a missing root, and its first
                        // step is a park either one would stop.
                        if let Some(blocker) = &org_blocker {
                            blocked(blocker)
                        } else if designated.is_none() {
                            designate_first()
                        } else {
                            self.split_guidance(TreeContext::new(&nodes, &registry, designated.as_deref()), &node.name, &reports, &reports, cap, 1)
                        });
                }
            }
        }
        let departure_rows: Vec<Value> = departures
            .markers
            .iter()
            .map(|marker| {
                let free = self.departure_route_free(&marker.agent, &marker.nonce);
                json!({
                    "agent": marker.agent, "nonce": marker.nonce,
                    "token": token_marker(&marker.token),
                    "began_at": marker.began_at, "age_seconds": (now - marker.began_at).max(0.0),
                    "route": match free { Some(true) => "no route holds this lane now",
                        Some(false) => "a route holds this lane now", None => "not proved" },
                    "remedy": if departures.malformed.is_empty() {
                        format!("cancel it with '{}' once no stop is running",
                            self.agentctl_command(&["org", "departure", "cancel", &marker.agent,
                                "--token", &token_marker(&marker.token)]))
                    } else {
                        // Cancel reads every marker clean first, so
                        // one malformed marker refuses it for all.
                        blocked("a departure marker doesn't decode, so tree reads and \
                                 writes stop until an operator removes it")
                    },
                })
            })
            .collect();
        for row in &departure_rows {
            finding(
                "departure-standing",
                row["agent"].as_str(),
                format!(
                    "a departure for {:?} still stands ({}; age {}s)",
                    row["agent"].as_str().unwrap_or("?"),
                    row["route"].as_str().unwrap_or("?"),
                    row["age_seconds"].as_f64().unwrap_or(0.0) as u64
                ),
                row["remedy"].as_str().unwrap_or_default().to_owned(),
            );
        }
        let unclassified_rows: Vec<Value> = unclassified
            .into_iter()
            .map(|(manager, reports)| {
                let names: Vec<String> = reports
                    .iter()
                    .filter_map(|r| r["name"].as_str().map(str::to_owned))
                    .collect();
                // A grant is only a remedy where `manager grant` would
                // accept the target. A parked, finished, terminal, or
                // departing nominal manager, the coordinator included,
                // refuses one by name, so the row says what settles the
                // lanes instead of printing a command that won't run.
                let node = nodes.iter().find(|n| n.name == manager);
                // The grant's own sendability judgement beside the
                // tree states, so a paused lane, a headless lane
                // that isn't running, or a cloud lane with no
                // session doesn't collect a grant command either.
                let unavailable = node.is_some_and(|n| {
                    n.parked.is_some() || n.departing || n.finished_for(designated.as_deref())
                }) || Some(manager.as_str()) == designated.as_deref()
                    || record_of(&manager).is_none_or(|record| {
                        self.delegate_sendable("manager grant", record, "a manager charter")
                            .is_err()
                    });
                // `park` refuses its whole batch for one bad name, so
                // the batch here holds only lanes park would accept:
                // never the coordinator, a terminal lane that spends
                // no span, or a departing lane whose stop pinned its
                // bytes. A lane still holding live reports outside the
                // batch goes too, and dropping it can leave its own
                // manager holding one, so the set settles until every
                // lane left would really park together.
                let mut parkable: Vec<String> = names
                    .iter()
                    .filter(|name| {
                        Some(name.as_str()) != designated.as_deref()
                            && nodes
                                .iter()
                                .find(|n| n.name == **name)
                                .is_some_and(|n| !n.terminal() && !n.departing)
                    })
                    .cloned()
                    .collect();
                loop {
                    let kept: Vec<String> = parkable
                        .iter()
                        .filter(|name| {
                            !nodes.iter().any(|n| {
                                n.live()
                                    && tree.parent(&n.name) == Some(name.as_str())
                                    && !parkable.contains(&n.name)
                            })
                        })
                        .cloned()
                        .collect();
                    if kept.len() == parkable.len() {
                        break;
                    }
                    parkable = kept;
                }
                let left: Vec<String> = names
                    .iter()
                    .filter(|name| !parkable.contains(name))
                    .cloned()
                    .collect();
                let left_words = if left.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; {} isn't in that batch, because park refuses a terminal, \
                         departing, or report-holding lane whole, so let a departure \
                         settle and move or park live reports first",
                        left.join(", ")
                    )
                };
                // The whole org snapshot, not journals alone: an
                // unreadable record beside these lanes stops a
                // grant and a park just as surely, and so does a
                // missing root, since both commands record one.
                let withheld = org_blocker.is_some() || designated.is_none();
                let park_command =
                    (!withheld && !parkable.is_empty()).then(|| self.park_command(&parkable));
                let grant_command =
                    (!withheld && !unavailable).then(|| self.grant_command(&manager));
                let remedy = if let Some(blocker) = &org_blocker {
                    format!("{}{left_words}", blocked(blocker))
                } else if designated.is_none() {
                    format!("{}{left_words}", designate_first())
                } else if parkable.is_empty() {
                    format!(
                        "no lane here is one park would accept now{left_words}; delegate \
                         what a real manager should take once those lanes settle"
                    )
                } else if unavailable {
                    format!(
                        "{manager:?} can't take a grant now, so {} the lanes with '{}' or \
                         delegate them to a real manager{left_words}",
                        park_verb("park"),
                        park_command.as_deref().unwrap_or_default()
                    )
                } else if node.is_some_and(|n| n.holds_nothing(designated.as_deref()).is_some()) {
                    format!(
                        "{manager:?} declined or lost its role, so {} '{}' \
                         only if it really manages them again, or {} the lanes with \
                         '{}'{left_words}",
                        self.grant_verb(
                            TreeContext::new(&nodes, &registry, designated.as_deref()),
                            &tree,
                            &manager,
                            "grant it fresh with",
                        ),
                        self.grant_command(&manager),
                        park_verb("park"),
                        park_command.as_deref().unwrap_or_default()
                    )
                } else {
                    format!(
                        "{} '{}' if {manager:?} really manages them, or \
                         {} the lanes with '{}'{left_words}",
                        self.grant_verb(
                            TreeContext::new(&nodes, &registry, designated.as_deref()),
                            &tree,
                            &manager,
                            "grant the role with",
                        ),
                        self.grant_command(&manager),
                        park_verb("park"),
                        park_command.as_deref().unwrap_or_default()
                    )
                };
                json!({
                    "manager": manager, "reports": reports,
                    "grant_command": grant_command,
                    "park_command": park_command,
                    "parkable": parkable,
                    "remedy": remedy,
                })
            })
            .collect();
        let partial = findings.iter().any(|f| {
            matches!(
                f["kind"].as_str(),
                Some(
                    "unreadable-record"
                        | "designation-unreadable"
                        | "malformed-departure"
                        | "ambiguous-token"
                )
            )
        });
        Ok(json!({
            "schema": "agentctl-org-audit/v1", "registry": registry,
            "partial": partial,
            "designation": designation.as_ref().map(|d| json!({"name": d.name, "resolved": designated.is_some()})),
            "coordinator": designated,
            "agents": records.len(), "registered": names.len(),
            "unclassified_managers": unclassified_rows,
            "departures": departure_rows,
            "findings": findings,
            "tree": { "parents": tree.parents, "notes": tree.notes,
                "recorded": tree.raw, "counting": tree.counting, "departing": tree.departing },
            "warnings": if partial { vec!["the tree under these findings is partial, so don't grant a lieutenant from it without reading the findings".to_owned()] } else { Vec::<String>::new() },
        }))
    }
}

/// Render an audit document as text, every finding's remedy included.
pub fn render_org_audit(document: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Org audit of {}: {} readable of {} registered, coordinator {}{}.\n",
        document["registry"].as_str().unwrap_or("?"),
        document["agents"],
        document["registered"],
        document["coordinator"].as_str().unwrap_or("none"),
        if document["partial"] == true {
            "; the tree is partial"
        } else {
            ""
        }
    ));
    let managers = document["unclassified_managers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !managers.is_empty() {
        out.push_str("\nUnclassified managers\n");
        for manager in &managers {
            out.push_str(&format!(
                "  {} holds no manager role\n",
                manager["manager"].as_str().unwrap_or("?")
            ));
            for report in manager["reports"].as_array().into_iter().flatten() {
                out.push_str(&format!(
                    "    - {} ({}{}) rolls up to {}\n",
                    report["name"].as_str().unwrap_or("?"),
                    report["lifecycle"].as_str().unwrap_or("?"),
                    report["purpose"]
                        .as_str()
                        .map(|p| format!("; {p}"))
                        .unwrap_or_default(),
                    report["rolls_up_to"].as_str().unwrap_or("nobody")
                ));
            }
            out.push_str(&format!(
                "    {}\n",
                manager["remedy"].as_str().unwrap_or("")
            ));
        }
    }
    let findings = document["findings"].as_array().cloned().unwrap_or_default();
    out.push_str(&format!("\nFindings ({})\n", findings.len()));
    if findings.is_empty() {
        out.push_str("  (none)\n");
    }
    for finding in &findings {
        out.push_str(&format!(
            "  - [{}] {}\n    Remedy: {}\n",
            finding["kind"].as_str().unwrap_or("finding"),
            finding["detail"].as_str().unwrap_or(""),
            finding["remedy"].as_str().unwrap_or("")
        ));
    }
    out
}

/// What one departure or finish preparation did.
#[derive(Clone, Debug)]
pub(crate) struct DeparturePreparation {
    pub(crate) nonce: Option<String>,
    pub(crate) token: String,
    pub(crate) reports: Vec<RehomedReport>,
    pub(crate) warnings: Vec<String>,
    pub(crate) unreadable: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct RehomedReport {
    pub(crate) name: String,
    /// A manager name; `None` is the deliberate-unowned marker.
    pub(crate) destination: Option<String>,
}

/// Pins an evicted-token transaction judged.
#[derive(Clone, Debug)]
pub(crate) struct EvictedTokenPins {
    pub(crate) record_token: String,
    pub(crate) former_tokens: Vec<String>,
}

/// How long narrow rounds keep trying before a transaction
/// refuses and changes nothing.
pub(super) const NARROW_TRANSACTION_BOUND: Duration = Duration::from_secs(120);

pub(super) struct NarrowLocks {
    _binding: agent_queue::fsio::HeldLock,
    _designation: File,
    _lifecycle: Vec<File>,
    _identity: agent_queue::fsio::HeldLock,
    _delivery: Option<agent_queue::fsio::HeldLock>,
    _cap: agent_queue::fsio::HeldLock,
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    pub(super) fn cap_leaf_lock(&self) -> Result<agent_queue::fsio::HeldLock> {
        self.direct_reports_lock()
    }

    fn try_fixed_lock(
        &self,
        file_name: &str,
        purpose: &str,
    ) -> Result<Option<agent_queue::fsio::HeldLock>> {
        agent::create_private_directory(&self.registry, "agent registry", true, true)?;
        let path = self.registry.join(file_name);
        let file = agent::open_private_lock(&path, purpose)?;
        agent_queue::fsio::try_lock_exclusive(file, &path, purpose).map_err(|e| fail(e.to_string()))
    }

    /// Try one lane's queue delivery lock without waiting. The
    /// outer `None` is a busy lock, which sends the narrow round
    /// around again; the inner one is a queue that doesn't exist
    /// yet, which needs no lock because the lane's lifecycle lock
    /// already stands and every managed sender takes that lock
    /// before it creates or queues anything. An unsafe queue is
    /// an error rather than a busy round, since retrying won't
    /// make a symlinked lock or a loose directory a queue this
    /// transaction may judge a span from.
    fn try_queue_delivery(
        &self,
        agent: &str,
    ) -> Result<Option<Option<agent_queue::fsio::HeldLock>>> {
        let queue = self.queue(agent)?;
        match fs::symlink_metadata(&queue) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(None));
            }
            Err(error) => {
                return Err(fail(format!(
                    "{agent:?}'s queue can't be inspected ({error}), so its delivery \
                     lock can't be taken"
                )));
            }
        }
        let identity = agent_queue::queue::directory_identity(&queue)
            .map_err(|error| fail(error.to_string()))?;
        let path = queue.join(agent_queue::queue::DELIVERY_LOCK);
        let file = agent::open_private_lock(&path, "queue delivery lock")?;
        let Some(lock) = agent_queue::fsio::try_lock_exclusive(file, &path, "queue delivery")
            .map_err(|error| fail(error.to_string()))?
        else {
            return Ok(None);
        };
        agent_queue::queue::verify_queue_lock(
            &queue,
            identity,
            &path,
            &lock,
            "queue delivery lock",
        )
        .map_err(|error| fail(error.to_string()))?;
        Ok(Some(Some(lock)))
    }

    /// One all-or-nothing try in the global order: chat-binding,
    /// designation, the named lifecycle locks ranked as one set,
    /// identity, the subject's queue delivery lock where the
    /// transaction asks for one, then the cap leaf. A round never
    /// waits on a later lock while holding an earlier one, and
    /// that is what lets delivery join the set at all. The queue
    /// crate's order puts delivery after lifecycle and identity,
    /// which is where senders and managed drains take it, while
    /// the cap leaf is waited for under no queue lock and waits
    /// for none inside itself. Every lock here is only tried, so
    /// this round adds no wait edge in either direction: a
    /// drainer holding delivery across a claim or a commit makes
    /// the round drop everything and come back, exactly as a
    /// busy lifecycle lock does, and the two-minute bound on the
    /// rounds is the bound on this lock too. Drainers release
    /// delivery across their readiness and typing waits, so the
    /// holds this try can meet are claims, commits, cancels, and
    /// lifecycle paths whose own lifecycle lock already sent the
    /// round around.
    fn try_narrow_locks(
        &self,
        names: &BTreeSet<String>,
        delivery: Option<&str>,
    ) -> Result<Option<NarrowLocks>> {
        let Some(binding) = try_chat_binding_lock(&self.registry)? else {
            return Ok(None);
        };
        agent::create_private_directory(&self.registry, "agent registry", true, true)?;
        let designation_path = self.registry.join(super::control::DESIGNATION_LOCK);
        let designation =
            agent::open_private_lock(&designation_path, "coordinator designation lock")?;
        if FileExt::try_lock_exclusive(&designation).is_err() {
            return Ok(None);
        }
        let mut lifecycle = Vec::new();
        for name in names {
            let location = agent_queue::registry::locate(&self.registry, name)
                .map_err(|e| fail(e.to_string()))?;
            lifecycle.push(crate::registry_layout::open_lifecycle_locks(
                &self.registry,
                name,
                location,
            )?);
        }
        let ranked: Vec<agent_queue::fsio::RankedLock<'_>> = lifecycle
            .iter()
            .flat_map(|files| crate::registry_layout::ranked_lifecycle_locks(files))
            .collect();
        if !agent_queue::fsio::try_lock_exclusive_ordinary_all(&ranked, "agent lifecycle")
            .map_err(|e| fail(e.to_string()))?
        {
            return Ok(None);
        }
        let mut current = Vec::new();
        for (name, files) in names.iter().zip(lifecycle) {
            match crate::registry_layout::current_lifecycle_locks(&self.registry, name, files)? {
                Some(files) => current.extend(files),
                None => return Ok(None),
            }
        }
        let Some(identity) = self.try_fixed_lock(".identity.lock", "agent identity lock")? else {
            return Ok(None);
        };
        let delivery = match delivery {
            Some(agent) => match self.try_queue_delivery(agent)? {
                Some(lock) => lock,
                None => return Ok(None),
            },
            None => None,
        };
        let Some(cap) = self.try_fixed_lock(
            super::direct_reports::DIRECT_REPORTS_LOCK,
            "direct-report lock",
        )?
        else {
            return Ok(None);
        };
        Ok(Some(NarrowLocks {
            _binding: binding,
            _designation: designation,
            _lifecycle: current,
            _identity: identity,
            _delivery: delivery,
            _cap: cap,
        }))
    }

    /// Narrow rounds for two minutes: judge, try the names the
    /// judgement needs, then judge again under the locks and start
    /// over when the answer changed.
    fn narrow_transaction<T>(
        &self,
        what: &str,
        judge: impl FnMut(&Self) -> Result<(BTreeSet<String>, T)>,
        names_of: impl Fn(&T) -> BTreeSet<String>,
        delivery_of: impl Fn(&T) -> Option<String>,
    ) -> Result<(NarrowLocks, T)> {
        self.narrow_transaction_within(
            what,
            NARROW_TRANSACTION_BOUND,
            "two minutes",
            judge,
            names_of,
            delivery_of,
        )
    }

    /// [`Self::narrow_transaction`] under a stated bound, which is
    /// what lets a test prove the bound and the rounds a busy lock
    /// causes without waiting the production two minutes out on a
    /// hot machine. The lock order and every try are the
    /// production ones; only the clock the rounds answer to moves.
    pub(super) fn narrow_transaction_within<T>(
        &self,
        what: &str,
        bound: Duration,
        bound_words: &str,
        mut judge: impl FnMut(&Self) -> Result<(BTreeSet<String>, T)>,
        names_of: impl Fn(&T) -> BTreeSet<String>,
        delivery_of: impl Fn(&T) -> Option<String>,
    ) -> Result<(NarrowLocks, T)> {
        let deadline = Instant::now() + bound;
        let mut pause = Duration::from_millis(25);
        loop {
            let (names, first) = judge(self)?;
            let delivery = delivery_of(&first);
            if let Some(locks) = self.try_narrow_locks(&names, delivery.as_deref())? {
                let (_, judged) = judge(self)?;
                // A judgement that grew a queue to lock, or moved
                // to another one, starts over beside one that grew
                // a name: the locks standing aren't the locks that
                // judgement needs.
                let wanted = delivery_of(&judged);
                if names_of(&judged).is_subset(&names) && (wanted.is_none() || wanted == delivery) {
                    return Ok((locks, judged));
                }
                drop(locks);
            }
            if Instant::now() >= deadline {
                // The ranked set try answers one boolean and also
                // defers to a gate on a free lock, so the refusal
                // names the set it wanted rather than pretending to
                // know which lane held it.
                return Err(fail(format!(
                    "{what} couldn't take its narrow lock set in {bound_words} (chat-binding, \
                     designation, the lifecycle locks of [{}], identity{}, and the cap \
                     leaf; a ranked try may also have deferred to a gate on a free lock); \
                     nothing was changed, and a repeat tries again",
                    names.iter().cloned().collect::<Vec<_>>().join(", "),
                    delivery.as_ref().map_or_else(String::new, |agent| {
                        format!(", {agent:?}'s queue delivery lock")
                    })
                )));
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_secs(1));
        }
    }
}

/// What one finished-stamp transaction did.
#[derive(Clone, Debug)]
pub(crate) enum FinishedTransaction {
    Stamped {
        reports: Vec<RehomedReport>,
        warnings: Vec<String>,
        unreadable: Vec<String>,
        unreadable_queue: Vec<String>,
    },
    AlreadyStamped {
        unreadable: Vec<String>,
        unreadable_queue: Vec<String>,
    },
    CancelledByWork {
        items: Vec<String>,
        /// Inputs the harness itself held. A lower bound, since a
        /// screen may prove only that one or more exist.
        queued_inputs: usize,
        unreadable_queue: Vec<String>,
    },
    Exempt {
        reason: String,
        unreadable_queue: Vec<String>,
    },
    Changed {
        reason: String,
        unreadable_queue: Vec<String>,
    },
    NoRecord {
        unreadable_queue: Vec<String>,
    },
    /// The queue held something nobody could read that its phase
    /// and date couldn't rule out, so nothing proves there's no
    /// work. Not `CancelledByWork`: an unknown isn't work, and
    /// reporting it as work would hide that repair is what's
    /// owed.
    Unjudged {
        reason: String,
        unreadable_queue: Vec<String>,
    },
}

struct RehomePlan {
    snapshot: super::direct_reports::Snapshot,
    writes: Vec<ReportWrite>,
    reports: Vec<RehomedReport>,
    warnings: Vec<String>,
    subject: Option<String>,
}

/// One report rewrite. A parked report stays parked: `parked`
/// carries the remembered edge settled to the destination, and
/// the recorded edge and marker clear, because parking is the
/// coordinator's list and unpark is what rejudges the memory.
struct ReportWrite {
    name: String,
    edge: Option<Edge>,
    marker: Option<Unowned>,
    parked: Option<Parked>,
}

/// Whose reports one plan moves. An archived lane inserts no tree
/// node at all, since the tree is keyed by name throughout and an
/// archived record beside a same-name successor would overwrite
/// the successor's parent and note; its own edge resolves into
/// the live snapshot per report instead.
enum RehomeSubject {
    Live {
        name: String,
        change: Box<NodeChange>,
    },
    Archived {
        record: Box<AgentRecord>,
    },
}

/// One standing restart journal, as the strict reader judged it:
/// the names it reserves and the phase it stands in. The phase
/// matters beside the names, because a `handoff` journal owes
/// only work beside a live harness, where every earlier phase
/// still has a target or an exit to finish from the record.
#[derive(Clone)]
pub(super) struct RestartJournalPin {
    pub(super) names: BTreeSet<String>,
    pub(super) phase: String,
    /// The journal file itself, which is how its owner names
    /// exactly the journal it owns beside strangers reserving
    /// the same names.
    pub(super) path: PathBuf,
    /// Which operation the journal belongs to, for a refusal that
    /// names the rerun that finishes it.
    pub(super) operation: &'static str,
    /// The document the strict reader judged, so a fence can tell
    /// a crash copy of the operation its caller owns from a second
    /// operation reserving the same lane.
    pub(super) document: Value,
}

/// One exited restart journal proved orphaned (#3492), with the
/// exact bytes the judgement read.
type OrphanJudgement = (Vec<OrphanRestartJournal>, Vec<Value>);

struct OrphanRestartJournal {
    name: String,
    token: String,
    path: PathBuf,
    bytes: Vec<u8>,
}

/// Whether two restart journals are copies of one switch or
/// replace. The move under the token a revive minted copies the
/// document whole and changes only the phase, then unlinks the
/// old file. Two later facts land in the current copy alone, so
/// a copy can't follow either of them: a handoff records or
/// clears `brief_owed`, and a resume round that re-prepares a
/// severing departure patches its fresh nonce and moved reports
/// in as `departure`. Neither says which operation this is, and
/// judging either as identity would turn the operation's own
/// copy into a stranger in the middle of the round that owns it,
/// with every later rerun meeting the same patched shape at its
/// claim. A crash between the copy and the unlink therefore
/// leaves documents that agree on everything else: the lane, the
/// old token and record, the fresh session, the target, the brief
/// and when the operation started. A second operation for the
/// same lane can't agree on all of that, so it stays a stranger
/// however it names itself. Ordinary restarts make no such copy
/// and never qualify.
pub(super) fn same_switch_operation(a: &Value, b: &Value) -> bool {
    // The operation id agrees where both stand, as the handoff
    // proof has it: a legacy original has none and the claim stamps
    // the copy, so absence on one side passes, while two different
    // ids are two operations however alike their documents read.
    fn operation(document: &Value) -> Option<&str> {
        document.get("operation_id").and_then(Value::as_str)
    }
    if matches!((operation(a), operation(b)), (Some(x), Some(y)) if x != y) {
        return false;
    }
    fn normalized(document: &Value) -> Option<Value> {
        if !document.get("harness_switch").is_some_and(Value::is_object) {
            return None;
        }
        let mut document = document.clone();
        if let Some(document) = document.as_object_mut() {
            // Later writes move the phase, the claim's attempt
            // stamp, a legacy journal's operation id and the
            // unrestored set, beside the owed brief and the
            // departure account in the replace half. Those are the
            // only differences allowed, here and in the handoff
            // proof, so the two proofs can't drift apart.
            document.remove("phase");
            document.remove("attempt_id");
            document.remove("operation_id");
            document.remove("orphan_custody_unrestored");
            if let Some(replace) = document.get_mut("replace").and_then(Value::as_object_mut) {
                replace.remove("brief_owed");
                replace.remove("departure");
            }
        }
        Some(document)
    }
    match (normalized(a), normalized(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Whether `journal` is the restart journal at `own_restart` or a
/// crash copy of that same operation under another token. The
/// exemption needs the owned journal in the same strict set, so
/// a path whose journal finished or moved on exempts nothing,
/// and a copy has to prove itself against the owned document
/// rather than merely naming the same lane.
pub(super) fn restart_journal_is_own(
    journals: &[RestartJournalPin],
    own_restart: Option<&Path>,
    journal: &RestartJournalPin,
) -> bool {
    let Some(own) = own_restart else {
        return false;
    };
    if journal.path == own {
        return true;
    }
    journals
        .iter()
        .find(|candidate| candidate.path == own)
        .is_some_and(|owned| same_switch_operation(&owned.document, &journal.document))
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Every name a pending revive, rename, or restart journal
    /// reserves. Only a revive journal pins exact record bytes by
    /// digest. A rename, restart, switch or replace journal has no
    /// such digest, but it still owes its operation — the recorded
    /// move, or the target, queue policy, slot plan, departure and
    /// tail — while completion rejudges the carried edge when it
    /// resumes. No tree transaction here rewrites one of these
    /// records, then: while a journal's owner runs it holds the
    /// lifecycle lock and a narrow set would wait out its two
    /// minutes, and after a crash leaves the journal ready with
    /// nobody holding locks, a rewrite would take the record from
    /// the operation that still owns it.
    /// A restart journal counts exactly as the other two, because
    /// a replace that crashes after the harness exits is the lane
    /// a watcher would otherwise dead-stamp, span and all, that
    /// the replace meant to keep. This is the one shared set, so
    /// every writer that asks gets all three kinds rather than
    /// the subset its own author remembered. An unreadable
    /// journal refuses, as an org snapshot does, because nobody
    /// can say which record it pins.
    pub(crate) fn pending_journal_names(&self) -> Result<BTreeSet<String>> {
        self.pending_journal_names_beside(None)
    }

    // [`Self::pending_journal_names`] without the restart journal
    // at `own_restart` and any crash copy of that same operation.
    // The path alone isn't the proof
    // here, and treating it as one was the bug: the debt amendment
    // hands this only a path whose journal its caller already
    // proved the lane's own, with the proved bytes rechecked under
    // the amendment's locks, because the loose switch reader also
    // matches a stranger's planned replace targeting the lane as
    // its `new_name`. A debt amendment needs the exemption all the
    // same: the revive a restart, switch or replace drives
    // finishes under that operation's own journal, so the whole
    // set reads its own pin as a stranger's and the debt it just
    // owed can never amend, and a copy a crash left between the
    // journal move and the old unlink would block it just as
    // surely. A second operation reserving either name still
    // stands in the set and still wins, because a copy has to
    // agree with the owned document on everything but the phase,
    // `brief_owed` and the departure account.
    pub(super) fn pending_journal_names_beside(
        &self,
        own_restart: Option<&Path>,
    ) -> Result<BTreeSet<String>> {
        let mut names: BTreeSet<String> = super::revive::journals(&self.registry)?
            .into_iter()
            .map(|journal| journal.name)
            .collect();
        for journal in self.rename_journals()? {
            names.insert(journal.old);
            names.insert(journal.new);
        }
        let restarts = self.restart_journals()?;
        names.extend(
            restarts
                .iter()
                .filter(|journal| !restart_journal_is_own(&restarts, own_restart, journal))
                .flat_map(|journal| journal.names.iter().cloned()),
        );
        Ok(names)
    }

    // The names `.restarts/` pins, judged the way the restart
    // routes themselves judge their journals.
    //
    // Two shapes share the directory and the schema. An ordinary
    // restart names `old_token` and runs `planned`, `exiting`,
    // then `exited`; a harness switch or a replace carries a
    // `harness_switch` object, names the old generation as
    // `token`, may name a `replace.new_name` the lane hasn't
    // taken yet, and adds `handoff`, where the journal has moved
    // under the live token and only owed work remains. Both
    // names pin, as a rename's do, because a crash after the
    // rename leaves the record answering to the new one alone.
    //
    // Staleness follows the routes rather than pinning whatever
    // a crash left behind for good. An ordinary journal for an
    // earlier generation is one `restart` drops on sight, so a
    // readable live record under another token, with the journal
    // anywhere but that record's own journal path, proves it
    // stale here too. An absent or unreadable record proves
    // nothing either way, so its journal stands. A `planned`
    // ordinary journal pins nobody: nothing has been typed, the
    // route's own reader ignores the phase, and a refused restart
    // leaves one standing beside a healthy lane, so pinning it
    // would block every org decision in the registry until
    // somebody restarted that lane again. A switch or replace
    // pins in every phase instead, `planned` included, because
    // its target was already built from the record and a clean
    // refusal removes the journal itself; one still standing is
    // an interrupted operation that bare revive and plain
    // restart both fence behind its rerun, whatever token the
    // live record carries now.
    //
    // The directory reads as strictly as `.revives/` and
    // `.renames/` do, with one difference the routes force: a
    // restart's own readers take the journal file as they find
    // it, so a regular file of any mode reads here too, while a
    // symlink, a stray entry, or a document that isn't a
    // well-formed journal refuses the whole set.
    pub(super) fn restart_journal_names(&self) -> Result<BTreeSet<String>> {
        Ok(self
            .restart_journals()?
            .into_iter()
            .flat_map(|journal| journal.names)
            .collect())
    }

    /// The standing restart journals themselves, judged exactly
    /// as [`Self::restart_journal_names`] documents.
    pub(super) fn restart_journals(&self) -> Result<Vec<RestartJournalPin>> {
        let directory = self.registry.join(".restarts");
        match fs::symlink_metadata(&directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(error) => return Err(fail(error.to_string())),
            Ok(_) => {}
        }
        agent::validate_private_directory(&directory, "restart journal directory", false)?;
        let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
            .map_err(|error| fail(error.to_string()))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| fail(error.to_string()))?;
        paths.sort();
        let mut journals = Vec::new();
        for path in paths {
            let invalid = || {
                fail(format!(
                    "invalid restart journal: {}; nobody can say which record it pins, \
                     so tree reads and writes stop until the restart it names is finished \
                     or an operator removes it",
                    // A journal file is named for a generation, so
                    // it masks where the path is still data; an
                    // unshaped token isn't one any shape scan can
                    // see. `custody` stays literal, since that name
                    // is the finding.
                    if path.file_name().and_then(|name| name.to_str()) == Some("custody") {
                        display_token_shapes(&path.display().to_string())
                    } else {
                        super::revive::shown_custody_path(&path)
                    }
                ))
            };
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(invalid)?;
            if file_name.starts_with('.') {
                continue; // an atomic writer's temporary, or abandoned attempts
            }
            if file_name == "custody" {
                // Saved queue files a replace set aside (#3437
                // replace-custody), in their own collection beside
                // the journals. Only the real private directory's
                // exempt: a file, a symlink or a world-readable
                // directory at that name isn't one this suite wrote.
                agent::validate_private_directory(&path, "replace custody directory", false)
                    .map_err(|_| invalid())?;
                continue;
            }
            if !file_name
                .strip_suffix(".json")
                .is_some_and(super::revive::token)
                || !fs::symlink_metadata(&path)
                    .map_err(|_| invalid())?
                    .is_file()
            {
                return Err(invalid());
            }
            let document: Value = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .filter(Value::is_object)
                .ok_or_else(invalid)?;
            let text = |key: &str| document.get(key).and_then(Value::as_str);
            let switch = document.get("harness_switch").is_some_and(Value::is_object);
            let replace = document.get("replace");
            let new_name = match replace.and_then(|replace| replace.get("new_name")) {
                None | Some(Value::Null) => None,
                Some(Value::String(name)) if name_pattern(name) => Some(name.clone()),
                Some(_) => return Err(invalid()),
            };
            let (Some(agent), Some(phase)) = (text("name"), text("phase")) else {
                return Err(invalid());
            };
            let token = if switch {
                text("token")
            } else {
                text("old_token")
            };
            if text("schema") != Some("agentctl-restart/v1")
                || !name_pattern(agent)
                || !matches!(phase, "planned" | "exiting" | "exited" | "handoff")
                || (phase == "handoff" && !switch)
                || !token.is_some_and(super::revive::token)
                || document
                    .get("harness_switch")
                    .is_some_and(|value| !value.is_object() && !value.is_null())
                || replace.is_some_and(|value| !value.is_object() && !value.is_null())
                || document
                    .get("started_at")
                    .is_some_and(|value| !value.as_f64().is_some_and(finite_time))
            {
                return Err(invalid());
            }
            if !switch {
                if phase == "planned" {
                    continue;
                }
                // The stale sweep `restart` runs for this lane, read
                // rather than repeated: another generation's journal
                // can never resume, and only the journal at the live
                // record's own token path survives a token mismatch.
                if let Ok(record) = read_record_at(&self.registry, agent) {
                    if Some(record.token.as_str()) != token
                        && path != directory.join(format!("{}.json", record.token))
                    {
                        continue;
                    }
                }
            }
            let mut names = BTreeSet::from([agent.to_owned()]);
            names.extend(new_name);
            journals.push(RestartJournalPin {
                names,
                phase: phase.to_owned(),
                path,
                operation: if replace.is_some_and(Value::is_object) {
                    "interrupted replace"
                } else if switch {
                    "interrupted harness switch"
                } else {
                    "interrupted restart"
                },
                document,
            });
        }
        Ok(journals)
    }

    /// One exited restart journal this repair proved orphaned, with
    /// the exact bytes the judgement read.
    fn judge_orphan_restart_journals(
        &self,
    ) -> std::result::Result<OrphanJudgement, Box<(&'static str, AgentError)>> {
        // Every journal kind reads strictly first. An unreadable
        // revive or rename journal could pin any name here, so it
        // refuses the whole judgement rather than letting one lane
        // retire beside damage nobody can attribute. Which reader
        // refused rides with the error, since bare doctor has to
        // label the damage it actually found.
        let revives = super::revive::journals(&self.registry)
            .map_err(|error| Box::new(("revive-journal-unreadable", error)))?;
        let renames = self
            .rename_journals()
            .map_err(|error| Box::new(("rename-journal-unreadable", error)))?;
        let departures = read_departures(&self.registry);
        departures
            .require_clean()
            .map_err(|error| Box::new(("departure-marker-unreadable", error)))?;
        let restarts = self
            .restart_journals()
            .map_err(|error| Box::new(("restart-journal-unreadable", error)))?;
        let mut candidates = Vec::new();
        let mut standing = Vec::new();
        for journal in restarts {
            let (Some(name), Some(token)) = (
                journal.document["name"].as_str(),
                journal.document["old_token"]
                    .as_str()
                    .or_else(|| journal.document["token"].as_str()),
            ) else {
                continue;
            };
            let (name, token) = (name.to_owned(), token.to_owned());
            let mut stand = |reason: &str| {
                standing.push(json!({
                    "name": name,
                    "journal": super::revive::shown_custody_path(&journal.path),
                    "phase": journal.phase,
                    "operation": journal.operation,
                    "reason": reason,
                }));
            };
            if journal.operation != "interrupted restart" {
                stand("a switch or replace owes its own operation, so only its rerun or a proved superseded-copy retirement can clear it");
                continue;
            }
            if journal.phase != "exited" {
                stand("the restart hasn't exited, so its rerun still owns it");
                continue;
            }
            // The file a restart claims is named for the generation
            // it exits. A document at another token's path isn't
            // that claim, whoever put it there.
            if journal.path.file_name().and_then(|file| file.to_str())
                != Some(&format!("{token}.json"))
            {
                stand("the journal file isn't named for the generation its document names");
                continue;
            }
            // Only proved absence qualifies. A torn record, a sealed
            // ancestor, a directory whose record hasn't landed, or a
            // mount that isn't up all read as an error, and none of
            // them is nobody standing there.
            match self.record_absent(&name) {
                Ok(true) => {}
                Ok(false) => {
                    stand(
                        "a live record stands, readable or not, so its own rerun owns the journal",
                    );
                    continue;
                }
                Err(_) => {
                    stand("the live record's absence couldn't be proved");
                    continue;
                }
            }
            match self.read_alias(&name) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    stand("the name is an alias, so a live lane may still answer to it");
                    continue;
                }
                Err(_) => {
                    stand("the name's alias record couldn't be read");
                    continue;
                }
            }
            if revives.iter().any(|pending| pending.name == name) {
                stand("a pending revive journal pins the name, and revive can still finish it");
                continue;
            }
            if renames
                .iter()
                .any(|pending| pending.old == name || pending.new == name)
            {
                stand("a pending rename journal reserves the name");
                continue;
            }
            if departures.names_current_token(&token) {
                stand("a departure marker owns this generation");
                continue;
            }
            let custody = [
                super::revive::replace_custody_path(&journal.path),
                super::revive::orphan_custody_carry_path(&self.registry, &token),
            ];
            if custody.iter().any(|path| {
                !matches!(
                    fs::symlink_metadata(path),
                    Err(error) if error.kind() == io::ErrorKind::NotFound
                )
            }) {
                stand("queue custody stands beside the journal");
                continue;
            }
            // The exact generation, read the strict way an archived
            // revive reads it: a private pinned directory, a record
            // this build accepts, the name and token the journal
            // claims, and a proved stop. An empty directory, a link,
            // another generation, or a lane that never stopped
            // proves nothing.
            let archived = self
                .registry
                .join("archive")
                .join(format!("{name}-{token}"));
            if matches!(
                fs::symlink_metadata(&archived),
                Err(error) if error.kind() == io::ErrorKind::NotFound
            ) {
                stand("the journal's exact generation isn't archived");
                continue;
            }
            match super::revive::read_record_at(&archived, &name) {
                Ok((pinned, record, _)) if record.name == name && record.token == token => {
                    if let Some(reason) = self.unproved_stop(&pinned, &record, &journal.document) {
                        stand(reason);
                        continue;
                    }
                }
                Ok(_) => {
                    stand("the archived record isn't this generation, stopped");
                    continue;
                }
                Err(_) => {
                    stand("the archived record couldn't be read strictly");
                    continue;
                }
            }
            let Some(bytes) = super::revive::read_regular_file_no_follow(&journal.path)
                .ok()
                .flatten()
            else {
                stand("the journal isn't a regular file that still stands");
                continue;
            };
            if serde_json::from_slice::<Value>(&bytes).ok().as_ref() != Some(&journal.document) {
                stand("the journal changed after it was read");
                continue;
            }
            candidates.push(OrphanRestartJournal {
                name,
                token,
                path: journal.path,
                bytes,
            });
        }
        Ok((candidates, standing))
    }

    /// Why this archived generation isn't proved stopped, or `None`
    /// when it is (#3492 orphan-restart-journal).
    ///
    /// A record that says `stopped` is the proof. One kept-slot stop
    /// of an interrupted restart archived its record still saying
    /// `running`, with the stop only in the `stop.json` beside it,
    /// so `running` alone earns a second reading, and both facts
    /// have to hold. The receipt is dated at or after the restart
    /// began, because a revive renames an archive back without
    /// clearing an older receipt, and that one says nothing about
    /// this restart. Every process the record names is proved dead
    /// too, since a receipt is a file and a failed probe isn't an
    /// exit.
    fn unproved_stop(
        &self,
        pinned: &PinnedAgentDirectory,
        record: &AgentRecord,
        journal: &Value,
    ) -> Option<&'static str> {
        match record.lifecycle.as_str() {
            "stopped" => return None,
            "running" => {}
            _ => return Some("the archived record isn't this generation, stopped"),
        }
        let stopped_at = super::revive::artifact_bytes(pinned, "stop.json")
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|receipt| receipt["stopped_at"].as_f64());
        let Some(stopped_at) = stopped_at else {
            return Some(
                "the archived record isn't this generation, stopped, and no readable stop receipt stands beside it",
            );
        };
        if !journal["started_at"]
            .as_f64()
            .is_some_and(|started_at| stopped_at >= started_at)
        {
            return Some(
                "the archived record isn't this generation, stopped, and its stop receipt isn't proved later than the restart",
            );
        }
        let mut processes = [&record.harness_identity, &record.custom_process_identity]
            .into_iter()
            .flatten()
            .peekable();
        if processes.peek().is_none() {
            return Some(
                "the archived record isn't this generation, stopped, and it names no process to prove gone",
            );
        }
        if processes.any(|process| self.client.process_liveness(process) != ProcessLiveness::Dead) {
            return Some(
                "the archived record isn't this generation, stopped, and a process it names isn't proved gone",
            );
        }
        None
    }

    /// Bare doctor's rows for the journals the repair would retire
    /// (#3492 orphan-restart-journal), so a wedged operator finds
    /// the remedy where they already look. Read-only, and damage
    /// the judgement can't read is a finding of its own rather
    /// than a doctor failure.
    pub(super) fn orphan_restart_journal_findings(&self) -> Vec<Value> {
        match self.judge_orphan_restart_journals() {
            Ok((candidates, _)) => candidates
                .into_iter()
                .map(|candidate| {
                    let (name, path) = (candidate.name, candidate.path);
                    json!({
                        "finding": "orphan-restart-journal",
                        "agent": name,
                        "journal": super::revive::shown_custody_path(&path),
                        "detail": "an exited restart journal whose exact generation is \
                                   archived and proved stopped, with no live record and no revive \
                                   or rename journal beside it; restart needs a live \
                                   record, revive --archived fences on the journal, \
                                   and org decisions refuse while it pins the name, so \
                                   no rerun can clear it",
                        "remedy": "agentctl doctor --repair-orphan-restart-journals (the \
                                   Rust edition) retires it whole into \
                                   `.restarts/custody/retired/` and reports it",
                    })
                })
                .collect(),
            // Doctor already made the rename finding itself, so
            // that reader adds nothing here.
            Err(error) if error.0 == "rename-journal-unreadable" => Vec::new(),
            Err(error) => {
                let (finding, error) = *error;
                vec![json!({
                    "finding": finding,
                    "detail": error.to_string(),
                })]
            }
        }
    }

    /// Retire an exited restart journal no live lane can rerun
    /// (#3492 orphan-restart-journal, the Rust edition only).
    ///
    /// Restart needs a live record and revive --archived fences on
    /// the standing journal before it can restore the newest
    /// archive, so a journal for an archived generation loops
    /// between them while the org snapshot refuses every grant in
    /// the registry. [`Self::judge_orphan_restart_journals`] proves
    /// the shape; this route then re-judges it under the locks its
    /// contenders take. The operation lock comes first and never
    /// waits, so a restart, switch or replace already running
    /// leaves the journal standing by name; binding and the
    /// lifecycle lock follow in the global order, which is what an
    /// archived revive or a stop holds while it publishes. Inside
    /// them the whole judgement runs again and the exact bytes
    /// answer once more before `transition` moves the file, so a
    /// journal that changed in any window retires on no stale
    /// proof. A destination that already stands earns a numbered
    /// copy, as a superseded copy's does, and a failure names
    /// itself beside whatever already moved.
    pub fn repair_orphan_restart_journals(&self) -> Result<Value> {
        let (candidates, mut standing) = self
            .judge_orphan_restart_journals()
            .map_err(|error| error.1)?;
        let mut retired = Vec::new();
        let mut failures = Vec::new();
        for candidate in candidates {
            let (name, path, token) = (candidate.name, candidate.path, candidate.token);
            // Every failure after the first candidate has to report
            // beside whatever already moved, so locks, rejudgement
            // and the move all answer through this row. The error is
            // masked where the paths are still data: the queue
            // library quotes its own spelling, and an unshaped token
            // isn't one any shape scan can see.
            macro_rules! fail_candidate {
                ($error:expr) => {{
                    let error = $error;
                    let shown = super::revive::shown_custody_error(&error, &path)
                        .replace(&token, &token_marker(&token));
                    failures.push(json!({
                        "name": name,
                        "journal": super::revive::shown_custody_path(&path),
                        "error": shown,
                    }));
                    continue;
                }};
            }
            let operation = match self.operation_lock(&name, "the orphan journal repair") {
                Ok(lock) => lock,
                Err(error) => {
                    standing.push(json!({
                        "name": name,
                        "journal": super::revive::shown_custody_path(&path),
                        "phase": "exited",
                        "operation": "interrupted restart",
                        "reason": error.to_string(),
                    }));
                    continue;
                }
            };
            let binding = match chat_binding_lock(&self.registry) {
                Ok(lock) => lock,
                Err(error) => fail_candidate!(error),
            };
            let lifecycle = match self.lock(&name) {
                Ok(lock) => lock,
                Err(error) => fail_candidate!(error),
            };
            // The judgement that binds is the one under these locks.
            let (judged, judged_standing) = match self.judge_orphan_restart_journals() {
                Ok(judged) => judged,
                Err(error) => fail_candidate!(error.1),
            };
            let Some(OrphanRestartJournal {
                token, path, bytes, ..
            }) = judged.into_iter().find(|judged| judged.path == path)
            else {
                // By path, not by name: a second journal for the
                // same lane has its own row, and a journal that
                // vanished still owes one.
                let shown = super::revive::shown_custody_path(&path);
                match judged_standing
                    .into_iter()
                    .find(|row| row["journal"] == shown)
                {
                    Some(row) => standing.push(row),
                    None => standing.push(json!({
                        "name": name,
                        "journal": shown,
                        "phase": "exited",
                        "operation": "interrupted restart",
                        "reason": "the journal no longer stands as judged",
                    })),
                }
                continue;
            };
            let retired_dir = self.registry.join(".restarts/custody/retired");
            let outcome = (|| -> Result<PathBuf> {
                agent::create_private_directory(
                    &self.registry.join(".restarts/custody"),
                    "custody directory",
                    false,
                    false,
                )?;
                agent::create_private_directory(
                    &retired_dir,
                    "retired journal directory",
                    false,
                    false,
                )?;
                agent::sync_directory(&self.registry.join(".restarts/custody"))?;
                let base = format!("{token}.{:x}", Sha256::digest(&bytes));
                let mut destination = retired_dir.join(format!("{base}.json"));
                let mut copy = 2;
                loop {
                    match fs::symlink_metadata(&destination) {
                        Ok(_) => {
                            destination = retired_dir.join(format!("{base}.{copy}.json"));
                            copy += 1;
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                        Err(error) => {
                            return Err(fail(format!(
                                "the retired journal destination {} couldn't be inspected \
                                 ({error}), so nothing retired past a name it couldn't judge",
                                super::revive::shown_custody_path(&destination)
                            )));
                        }
                    }
                }
                // Exact bytes and a free destination, once more
                // before anything moves.
                if super::revive::read_regular_file_no_follow(&path)
                    .ok()
                    .flatten()
                    .as_deref()
                    != Some(bytes.as_slice())
                    || !matches!(
                        fs::symlink_metadata(&destination),
                        Err(error) if error.kind() == io::ErrorKind::NotFound
                    )
                {
                    return Err(fail(format!(
                        "the journal {} changed after it was judged orphaned, so nothing \
                         retired it on a stale judgement; rerun, and doctor rejudges what stands",
                        super::revive::shown_custody_path(&path)
                    )));
                }
                // `transition` refuses to replace a destination and
                // syncs both directories, the source included.
                agent_queue::fsio::transition(&path, &destination)
                    .map_err(|error| fail(error.to_string()))?;
                Ok(destination)
            })();
            match outcome {
                Ok(destination) => retired.push(json!({
                    "name": name,
                    "journal": super::revive::shown_custody_path(&path),
                    "journal_sha256": format!("{:x}", Sha256::digest(&bytes)),
                    "custody": super::revive::shown_custody_path(&destination),
                    "phase": "exited",
                })),
                Err(error) => {
                    // A sync can fail after the rename landed. That
                    // move is real, so it reports as retired beside
                    // the failure rather than vanishing from both.
                    let landed = retired_dir.is_dir()
                        && !path.exists()
                        && fs::read_dir(&retired_dir).is_ok_and(|entries| {
                            entries.flatten().any(|entry| {
                                super::revive::read_regular_file_no_follow(&entry.path())
                                    .ok()
                                    .flatten()
                                    .as_deref()
                                    == Some(bytes.as_slice())
                            })
                        });
                    if landed {
                        retired.push(json!({
                            "name": name,
                            "journal": super::revive::shown_custody_path(&path),
                            "journal_sha256": format!("{:x}", Sha256::digest(&bytes)),
                            "phase": "exited",
                        }));
                    }
                    failures.push(json!({
                        "name": name,
                        "journal": super::revive::shown_custody_path(&path),
                        "error": super::revive::shown_custody_error(&error, &path)
                            .replace(&token, &token_marker(&token)),
                    }));
                }
            }
            drop(lifecycle);
            drop(binding);
            drop(operation);
            let _ = super::revive::checkpoint("orphan-journal-candidate");
        }
        Ok(json!({
            "retired": retired,
            "standing": standing,
            "failures": failures,
        }))
    }

    /// The archived generation a repeat already judged, checked
    /// against the pinned directory it was judged in.
    ///
    /// Nothing here scans the archive. The stale route judged
    /// exact bytes under the operator's digest, in a directory it
    /// pinned, and it hands all three over; a scan by name and
    /// token could only lose that, refusing a legitimate repeat
    /// as ambiguous beside a same-token copy it never judged, or
    /// moving a span from bytes that replaced the judged ones.
    /// The pin alone doesn't settle it either, since it covers
    /// the directory rather than a file edited inside it, and the
    /// route dropped its locks before this transaction took its
    /// own. So every judgement round re-reads that one directory
    /// through the pin — private, owned, and not a symlink, the
    /// same read the route judged with — and the record answers
    /// only while its bytes are still the judged bytes, word for
    /// word. A `<name>-stale-<sha256>` directory also has to
    /// carry the digest of those bytes in its name, which is what
    /// ties the destination to the operator's pin rather than to
    /// whoever named a directory. The plan then runs from the
    /// judged record itself.
    fn judged_archived_record(
        pinned: &PinnedAgentDirectory,
        judged: &AgentRecord,
        judged_bytes: &[u8],
    ) -> Result<AgentRecord> {
        let agent = &judged.name;
        let refuse = |why: String| {
            fail(format!(
                "the archived record of {agent:?} {why}, so its reports can't be \
                 rehomed from bytes nobody judged; nothing was changed"
            ))
        };
        if pinned.name != *agent {
            return Err(refuse(
                "was handed over beside a directory pinned for another agent".to_owned(),
            ));
        }
        let digest = pinned
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(&format!("{agent}-stale-")))
            .filter(|digest| {
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
        if digest.is_some_and(|digest| {
            format!("{:x}", Sha256::digest(judged_bytes)) != digest.to_ascii_lowercase()
        }) {
            return Err(refuse(
                "doesn't match the digest its stale directory is named for".to_owned(),
            ));
        }
        let (record, bytes) = revive::read_pinned_record(pinned).map_err(|error| {
            fail(format!(
                "the archived record of {agent:?} this repeat judged can't be re-read \
                 from its pinned directory ({error}); nothing was changed"
            ))
        })?;
        if bytes != judged_bytes || record != *judged {
            return Err(refuse(
                "no longer matches the exact bytes and digest the stale route judged \
                 it under"
                    .to_owned(),
            ));
        }
        Ok(judged.clone())
    }

    /// Plan report rewrites over a snapshot simulated with the
    /// subject finished or departing, or with no subject node at
    /// all when it was already archived.
    ///
    /// Every recorded report answers, parked ones included: normal
    /// parking clears the recorded edge and remembers it, so a
    /// parked lane's memory is what names a departing manager, and
    /// an older or hand-edited record may carry the edge beside the
    /// park as well. Either way the lane stays parked and its
    /// memory settles to the destination, because filtering parked
    /// lanes out left the audit reporting a finding whose remedy
    /// refused a parked subject. A report carrying a pending
    /// journal, or departing under its own stop, isn't rewritten
    /// at all, and the plan names it in a warning instead. The cap
    /// never refuses a rewrite, and an
    /// over-cap destination is a warning rather than a reason to
    /// strand a lane.
    fn plan_rehome(&self, subject: &RehomeSubject, reason: &str) -> Result<RehomePlan> {
        let snapshot = self.direct_snapshot()?;
        let journals = self.pending_journal_names()?;
        let mut state = snapshot.state();
        let (subject_name, subject_token, tokens, departing): (
            String,
            Option<String>,
            BTreeSet<String>,
            Option<String>,
        ) = match subject {
            RehomeSubject::Live { name, change } => {
                let subject_node = state.nodes.iter().find(|n| n.name == *name);
                let subject_token = subject_node.map(|node| node.token.clone());
                let tokens = subject_node
                    .map(|node| {
                        let mut tokens: BTreeSet<String> =
                            node.former_tokens.iter().cloned().collect();
                        tokens.insert(node.token.clone());
                        tokens
                    })
                    .unwrap_or_default();
                // A departing coordinator leaves the designation
                // unresolved in the simulation, so its parked
                // lanes hang from nobody and no fallback names
                // the lane that's leaving.
                let unresolved = change.departing == Some(true)
                    && state.designated.as_deref() == Some(name.as_str());
                state = state.simulate(&Simulation {
                    changes: BTreeMap::from([(name.clone(), (**change).clone())]),
                    designated: unresolved.then_some(None),
                    ..Default::default()
                });
                (name.clone(), subject_token, tokens, Some(name.clone()))
            }
            RehomeSubject::Archived { record } => {
                let mut tokens: BTreeSet<String> = record.former_tokens().into_iter().collect();
                tokens.insert(record.token.clone());
                (
                    record.name.clone(),
                    Some(record.token.clone()),
                    tokens,
                    None,
                )
            }
        };
        let names_subject = |edge: &Edge| {
            Path::new(&edge.registry) == Path::new(&snapshot.registry)
                && tokens.contains(&edge.token)
        };
        let (cap, mut warnings) = self.cap_and_warnings(&snapshot, true);
        let mut report_names = Vec::new();
        for node in &state.nodes {
            if matches!(subject, RehomeSubject::Live { .. }) && node.name == subject_name {
                continue;
            }
            let recorded = node.managed_by.as_ref().is_some_and(names_subject);
            let remembered = node
                .parked
                .as_ref()
                .and_then(|parked| parked.previous_managed_by.as_ref())
                .is_some_and(names_subject);
            if !recorded && !remembered {
                continue;
            }
            if journals.contains(&node.name) {
                // The pin's own warning, conditional retirement
                // remedy included, rather than a second copy here.
                warnings.push(RecordPin::Journal.skipped_warning(&node.name));
                continue;
            }
            // A departing report is pinned just as firmly, by its
            // own stop rather than a journal. That stop owns the
            // record, so a manager's stamp or stop shouldn't rewrite
            // the report here. Its stop settles the span when it runs.
            if node.departing {
                warnings.push(format!(
                    "direct reports: {:?} is departing, so it wasn't rewritten; its own \
                     stop owns its record, and that stop settles its span when it runs",
                    node.name
                ));
                continue;
            }
            report_names.push(node.name.clone());
        }
        let mut writes = Vec::new();
        let mut reports = Vec::new();
        for report in report_names {
            let tree = state.tree();
            let parked = state
                .nodes
                .iter()
                .find(|n| n.name == report)
                .and_then(|n| n.parked.clone());
            // Where the destination may come from, nearest first.
            // A live report rolls up the simulated tree from itself,
            // except a parked one, whose effective parent is the
            // coordinator by construction and says nothing about
            // where its manager sat. An archived repeat resolves
            // the archived record's own edge into the live snapshot
            // for this report: the resolved node itself counts when
            // it's eligible, and the shared predicate skips it on
            // its own terms, parked and terminal included. A parked
            // archived lane, an unowned marker, and an ambiguous,
            // foreign, or malformed edge all leave an empty chain,
            // which the predicate answers with an eligible
            // coordinator or the marker.
            let chain = match subject {
                RehomeSubject::Live { .. } if parked.is_some() => tree.ancestors(&subject_name),
                RehomeSubject::Live { .. } => tree.ancestors(&report),
                RehomeSubject::Archived { record } => {
                    let resolved = (record.parked().is_none())
                        .then(|| record.edge(MANAGED_BY))
                        .flatten()
                        .filter(|edge| Path::new(&edge.registry) == Path::new(&snapshot.registry))
                        .and_then(|edge| {
                            let answering: Vec<&ControlNode> = state
                                .nodes
                                .iter()
                                .filter(|n| n.answers_to(&edge.token))
                                .collect();
                            (answering.len() == 1).then(|| answering[0].name.clone())
                        });
                    match resolved {
                        Some(name) => {
                            let mut chain = vec![name.clone()];
                            chain.extend(tree.ancestors(&name));
                            chain
                        }
                        None => Vec::new(),
                    }
                }
            };
            let destination = super::control::rehome_destination(
                &state.nodes,
                &tree,
                Path::new(&snapshot.registry),
                state.designated.as_deref(),
                &chain,
                departing.as_deref(),
                &report,
            );
            let destination_edge = match &destination {
                super::control::RehomeDestination::Manager(manager) => {
                    let token = snapshot
                        .record(manager)
                        .map(|r| r.token.clone())
                        .unwrap_or_default();
                    Some(super::direct_reports::assigned_edge(
                        &snapshot.registry,
                        manager,
                        &token,
                    ))
                }
                super::control::RehomeDestination::Unowned => None,
            };
            let label = match &destination {
                super::control::RehomeDestination::Manager(manager) => Some(manager.clone()),
                super::control::RehomeDestination::Unowned => None,
            };
            let write = match parked {
                Some(mut parked) => {
                    parked.previous_managed_by = destination_edge;
                    ReportWrite {
                        name: report.clone(),
                        edge: None,
                        marker: None,
                        parked: Some(parked),
                    }
                }
                None => ReportWrite {
                    name: report.clone(),
                    // A departure marker names the generation whose
                    // report this was. Health turnover stops a dead
                    // coordinator before its replacement exists, so
                    // the stop can only un-own the span; without the
                    // token here, the replacement's set would have
                    // no proof left to rewire it by, and a retry
                    // after a failed start would lose the team for
                    // good. A finished stamp names nobody, since a
                    // lane that finished shouldn't hand a later
                    // designation the reports it already lost.
                    marker: destination_edge.is_none().then(|| {
                        let proof = match (reason, &subject_token) {
                            ("departure", Some(token)) => json!({
                                "kind": reason,
                                "agent": subject_name,
                                "token": token,
                            }),
                            _ => json!({"kind": reason}),
                        };
                        unowned_marker(snapshot.now, proof, reason)
                    }),
                    edge: destination_edge,
                    parked: None,
                },
            };
            state = state.simulate(&Simulation {
                changes: BTreeMap::from([(
                    report.clone(),
                    NodeChange {
                        managed_by: Some(write.edge.clone()),
                        unowned: Some(write.marker.clone()),
                        parked: write.parked.clone().map(Some),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            });
            writes.push(write);
            reports.push(RehomedReport {
                name: report,
                destination: label,
            });
        }
        if let Some(cap) = cap {
            let tree = state.tree();
            for node in &state.nodes {
                let count =
                    super::direct_reports::live_reports(&state.nodes, &tree, &node.name).len();
                if count > cap
                    && reports
                        .iter()
                        .any(|r| r.destination.as_deref() == Some(node.name.as_str()))
                {
                    warnings.push(format!(
                        "direct reports: rehoming left {:?} with {count} counted reports, over \
                         direct_report_cap {cap}; a rewrite never refuses for the cap, so the \
                         coordinator or the owner can park finished lanes with '{}' when it's \
                         reviewed",
                        node.name,
                        self.park_command(&["NAME".to_owned()])
                    ));
                }
            }
        }
        Ok(RehomePlan {
            snapshot,
            writes,
            reports,
            warnings,
            subject: Some(subject_name),
        })
    }

    fn rehome_names(plan: &RehomePlan) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = plan.writes.iter().map(|w| w.name.clone()).collect();
        names.extend(plan.reports.iter().filter_map(|r| r.destination.clone()));
        names.extend(plan.subject.clone());
        names
    }

    /// Write the rewrites in plan order, naming what already moved
    /// when one fails, because a part-way failure's repeat has to
    /// start from an honest account of the span. The error rides
    /// boxed: an undelivered message names the prompt its drain
    /// stopped on now, and that grew `AgentError` past what a
    /// pair should carry by value.
    fn write_rehome(
        &self,
        plan: &RehomePlan,
    ) -> std::result::Result<(), (Vec<String>, Box<AgentError>)> {
        let mut moved = Vec::new();
        for write in &plan.writes {
            let mut record = plan
                .snapshot
                .record(&write.name)
                .expect("snapshot record")
                .clone();
            record.set_edge(MANAGED_BY, write.edge.as_ref());
            record.set_unowned(write.marker.as_ref());
            if let Some(parked) = &write.parked {
                record.set_parked(Some(parked));
            }
            if let Err(error) = self.save(&record) {
                return Err((moved, Box::new(error)));
            }
            moved.push(write.name.clone());
        }
        Ok(())
    }

    /// Prepare one live departure under one narrow lock set: the
    /// reports first, the marker last. Every lock stands through
    /// both, so no delegate can land a report in between, and a
    /// write failure part way refuses the stop before any route
    /// runs with the reports already moved named and no marker
    /// written. A marker that then won't write leaves the same
    /// honest shape, and a repeat finds no reports left to move
    /// and writes it.
    ///
    /// The subject's journals are judged in here, with exactly the
    /// journals the caller owns exempted. A stop's preflight asked
    /// the same question, but its lock dropped before this
    /// transaction took its own set, so a journal landing in the
    /// gap used to cost the lane its place: the span moved, and
    /// only then did the route's recheck refuse. The narrow
    /// transaction runs this judgement again under binding,
    /// designation, the ranked lifecycle locks, identity, and the
    /// cap leaf, so the fence binds at the moment the writes
    /// happen. Only the subject is fenced. A pinned report already
    /// skips with a warning, and a pinned destination's bytes
    /// aren't what the rewrite touches, so widening this to the
    /// lock set would refuse a departure merely because the
    /// coordinator sits under a handoff journal.
    pub(crate) fn prepare_departure(
        &self,
        agent: &str,
        token: &str,
        _now: f64,
        own_restart: Option<&Path>,
        own_revive: Option<&str>,
        // Proved handoff copies of the caller's own operation
        // (#3437 loser retirement), bytes included.
        exempt: &[JudgedJournal],
    ) -> Result<DeparturePreparation> {
        self.prepare_departure_inner(agent, token, own_restart, own_revive, None, exempt)
    }

    /// A stop's departure preparation, which owns no journal by
    /// name. The judge closure rejudges the dead revive candidate
    /// inside the transaction's locks and exempts exactly that
    /// journal; see `refuse_stranger_journals_for_stop_departure`.
    pub(crate) fn prepare_departure_for_stop(
        &self,
        agent: &str,
        token: &str,
        _now: f64,
        options: &StopOptions,
    ) -> Result<DeparturePreparation> {
        self.prepare_departure_inner(agent, token, None, None, Some(options), &[])
    }

    fn prepare_departure_inner(
        &self,
        agent: &str,
        token: &str,
        own_restart: Option<&Path>,
        own_revive: Option<&str>,
        stop: Option<&StopOptions>,
        exempt: &[JudgedJournal],
    ) -> Result<DeparturePreparation> {
        let (locks, plan) = self.narrow_transaction(
            "departure preparation",
            |manager| {
                let plan = manager.plan_rehome(
                    &RehomeSubject::Live {
                        name: agent.to_owned(),
                        change: Box::new(NodeChange {
                            departing: Some(true),
                            ..Default::default()
                        }),
                    },
                    "departure",
                )?;
                let record = plan
                    .snapshot
                    .record(agent)
                    .ok_or_else(|| fail(format!("agent {agent:?} has no live record to depart")))?;
                if record.token != token {
                    return Err(fail(format!(
                        "agent {agent:?} was replaced before its departure"
                    )));
                }
                match stop {
                    Some(options) => {
                        manager.refuse_stranger_journals_for_stop_departure(agent, options)?
                    }
                    None => manager.refuse_stranger_journals_exempting(
                        "departure preparation",
                        &[agent],
                        own_restart,
                        own_revive,
                        None,
                        exempt,
                    )?,
                }
                Ok((Self::rehome_names(&plan), plan))
            },
            Self::rehome_names,
            |_| None,
        )?;
        let outcome = self.write_rehome(&plan).and_then(|()| {
            write_departure(&self.registry, agent, token).map_err(|error| {
                (
                    plan.reports
                        .iter()
                        .map(|r| r.name.clone())
                        .collect::<Vec<_>>(),
                    Box::new(error),
                )
            })
        });
        drop(locks);
        let marker = match outcome {
            Ok(marker) => marker,
            Err((moved, error)) => {
                return Err(fail(format!(
                    "preparing {agent:?}'s departure failed part way ({error}), so no \
                     departure marker stands and no stop route ran; {} already moved and \
                     stays moved, and {} couldn't be judged. Rerun the command to converge it",
                    if moved.is_empty() {
                        "no report".to_owned()
                    } else {
                        moved.join(", ")
                    },
                    if plan.snapshot.unreadable.is_empty() {
                        "nothing".to_owned()
                    } else {
                        plan.snapshot.unreadable.join(", ")
                    },
                )))
            }
        };
        Ok(DeparturePreparation {
            nonce: Some(marker.nonce),
            token: token.to_owned(),
            reports: plan.reports,
            warnings: plan.warnings,
            unreadable: plan.snapshot.unreadable.clone(),
        })
    }

    /// An already-archived repeat: no node, no marker, and the
    /// reports its tokens stranded still move, each from the
    /// archived record's own edge resolved into the live snapshot.
    /// The caller hands over the generation it judged — the
    /// record, its exact bytes, and the directory it pinned them
    /// in — and [`Self::judged_archived_record`] rejudges that one
    /// directory in every round, so no round rescans the archive
    /// by name and token. The narrow set locks the name, successor
    /// or no successor, as the stale route itself does, so a
    /// concurrent archived revive can't rename a successor back
    /// mid-transaction; the replan runs from the archived tokens
    /// rather than requiring the successor's to match them.
    ///
    /// Rename and restart journals naming the lane refuse in here,
    /// where the stale route's own preflight would only rerun them
    /// after the span moved. A revive journal never fences an
    /// archived repeat, and that's deliberate rather than
    /// ownership: the route judges revive by exact token file, so
    /// the journal is either the pinned one it's retiring or a
    /// same-name successor's, whose record this repeat doesn't
    /// touch. Conditioning the exemption on a transaction standing
    /// would be wrong, since one stands when the journal already
    /// sits beside the archive too.
    pub(super) fn prepare_archived_departure(
        &self,
        pinned: &PinnedAgentDirectory,
        judged: &AgentRecord,
        judged_bytes: &[u8],
        _now: f64,
    ) -> Result<DeparturePreparation> {
        let agent = judged.name.clone();
        let token = judged.token.clone();
        let (locks, plan) = self.narrow_transaction(
            "archived departure",
            |manager| {
                let record = Self::judged_archived_record(pinned, judged, judged_bytes)?;
                let plan = manager.plan_rehome(
                    &RehomeSubject::Archived {
                        record: Box::new(record),
                    },
                    "departure",
                )?;
                manager.refuse_stranger_journals(
                    "archived departure",
                    &[&agent],
                    None,
                    Some(&agent),
                    None,
                )?;
                Ok((Self::rehome_names(&plan), plan))
            },
            Self::rehome_names,
            |_| None,
        )?;
        let result = self.write_rehome(&plan);
        drop(locks);
        if let Err((moved, error)) = result {
            return Err(fail(format!(
                "rehoming archived {agent:?}'s reports failed part way ({error}); {} already \
                 moved and stays rewritten, and a repeat converges the rest",
                if moved.is_empty() {
                    "no report".to_owned()
                } else {
                    moved.join(", ")
                }
            )));
        }
        Ok(DeparturePreparation {
            nonce: None,
            token,
            reports: plan.reports,
            warnings: plan.warnings,
            unreadable: plan.snapshot.unreadable.clone(),
        })
    }

    /// Stamp a finished lane and rehome its reports in one
    /// transaction.
    ///
    /// The narrow locks come first, the subject's queue delivery
    /// lock joins them as one more try, and the queue scan runs
    /// under the whole set through the stamp and the rewrites. A
    /// send takes the lane's lifecycle lock before it queues
    /// anything, so that lock alone would keep new work and a
    /// stamp from crossing; deliveries don't take it, though. A
    /// headless wrapper claims and commits under the delivery
    /// lock alone, and an unmanaged interactive drain does the
    /// same, so without that lock the healthy case is the bad
    /// one: the pass sees a verdict beside a deliverable backlog,
    /// the wrapper starts real work during the pass, a scan of
    /// the waiting lanes finds nothing, and the watcher stamps a
    /// working lane and moves its span for good. Holding delivery
    /// freezes every item in one phase for the scan, and the
    /// phase scan in [`queue_phase_scan`] is what catches the
    /// work that already crossed, in whichever phase it stands. A queue
    /// directory that doesn't exist yet needs no special case,
    /// since the lifecycle lock stands before the try and the
    /// scan reads the queue at the moment the locks stand.
    pub(crate) fn stamp_finished_and_rehome(
        &self,
        agent: &str,
        stamp: &Finished,
        queued_inputs: usize,
        expected_token: Option<&str>,
        now: f64,
    ) -> Result<FinishedTransaction> {
        self.stamp_finished_within(
            agent,
            stamp,
            queued_inputs,
            expected_token,
            now,
            NARROW_TRANSACTION_BOUND,
            "two minutes",
        )
    }

    /// The stamp under a stated bound, so a test can hold the real
    /// delivery lock against the stamp itself rather than only
    /// against the rounds it calls.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stamp_finished_within(
        &self,
        agent: &str,
        stamp: &Finished,
        queued_inputs: usize,
        expected_token: Option<&str>,
        now: f64,
        bound: Duration,
        bound_words: &str,
    ) -> Result<FinishedTransaction> {
        // Proof without the generation it observed can't stamp
        // anything: a lane replaced mid-pass would otherwise lend
        // its predecessor's verdict to its successor's token.
        let Some(expected_token) = expected_token else {
            return Ok(FinishedTransaction::Changed {
                reason: "the pass observed no generation token for this lane".to_owned(),
                unreadable_queue: Vec::new(),
            });
        };
        let judged = self.narrow_transaction_within(
            "finished stamp",
            bound,
            bound_words,
            |manager| {
                let snapshot = manager.direct_snapshot()?;
                let Some(record) = snapshot.record(agent).cloned() else {
                    return Ok((
                        BTreeSet::new(),
                        Err(FinishedTransaction::NoRecord {
                            unreadable_queue: Vec::new(),
                        }),
                    ));
                };
                let changed = |reason: String| {
                    Ok((
                        BTreeSet::new(),
                        Err(FinishedTransaction::Changed {
                            reason,
                            unreadable_queue: Vec::new(),
                        }),
                    ))
                };
                if expected_token != record.token {
                    return changed(
                        "the record was replaced after the pass observed it".to_owned(),
                    );
                }
                // A departing lane's record belongs to its stop route,
                // and a journal reserves the name for the operation it
                // still owes. A revive journal also pins exact bytes by
                // digest, so stamping any of them is out of bounds.
                if snapshot.departures.names_current_token(&record.token) {
                    return changed(
                        "the lane is departing, so a stop route owns its record".to_owned(),
                    );
                }
                if manager.pending_journal_names()?.contains(agent) {
                    return changed(
                        "the lane carries a pending revive, rename, or restart journal".to_owned(),
                    );
                }
                if record.standing() {
                    return Ok((
                        BTreeSet::new(),
                        Err(FinishedTransaction::Exempt {
                            reason: "the record says standing".to_owned(),
                            unreadable_queue: Vec::new(),
                        }),
                    ));
                }
                if Some(agent) == snapshot.designated.as_deref() {
                    return Ok((
                        BTreeSet::new(),
                        Err(FinishedTransaction::Exempt {
                            reason: "the designated coordinator".to_owned(),
                            unreadable_queue: Vec::new(),
                        }),
                    ));
                }
                if matches!(
                    record.lifecycle.as_str(),
                    "stopping" | "stopped" | "launch_failed"
                ) {
                    return changed(format!("lifecycle is {}", record.lifecycle));
                }
                let plan = manager.plan_rehome(
                    &RehomeSubject::Live {
                        name: agent.to_owned(),
                        change: Box::new(NodeChange {
                            finished: Some(Some(stamp.clone())),
                            ..Default::default()
                        }),
                    },
                    "stop",
                )?;
                Ok((Self::rehome_names(&plan), Ok(plan)))
            },
            |plan: &std::result::Result<RehomePlan, FinishedTransaction>| {
                plan.as_ref().map(Self::rehome_names).unwrap_or_default()
            },
            // Only a plan that would write needs the queue locked.
            // An exempt or changed lane beside a busy drain
            // shouldn't spend the rounds' two minutes proving it
            // was never going to stamp, and a judgement that grows
            // a plan under the locks starts its round over.
            |plan: &std::result::Result<RehomePlan, FinishedTransaction>| {
                plan.as_ref().ok().map(|_| agent.to_owned())
            },
        );
        let (locks, plan) = judged?;
        // Real work in the queue cancels a verdict stamp: waiting
        // or claimed at any age, and delivered or failed work whose
        // barrier stamp (a filing's own time only where none
        // stands) dates it after the verdict.
        // Notices and charters don't, pending work nobody claimed
        // isn't waiting once a tombstone or a deadline sets it
        // aside. An unreadable document names itself too, and
        // stamping over one would be a guess that it wasn't work,
        // so the judgement below refuses on any unknown its phase
        // and date can't rule out. Withdrawal rightly does the
        // opposite with the same scan: a broken document alone
        // proves no arrival, so it withdraws nothing.
        // The anchor the judgement below dates processed and failed
        // work against, computed once so the scan can't skip by one
        // clock and the judgement date by another: the pass's own
        // clock for a dead stamp, and the stamped turn's end (or its
        // `since`) for a verdict. Crossed filings the anchor rules
        // out by file time aren't read under these locks at all, so
        // an old corrupt one neither strands the stamp nor names
        // itself in every pass's report.
        let dead = stamp.kind == "dead";
        let crossed_anchor = if dead {
            now
        } else {
            stamp.turn_end.unwrap_or(stamp.since)
        };
        let scan = match self.queue(agent) {
            Ok(queue) => queue_phase_scan(&queue, now, Some(crossed_anchor)),
            Err(error) => QueuePhaseScan {
                items: Vec::new(),
                unreadable: vec![QueueUnreadable::undated(
                    None,
                    format!("{agent}'s queue: {error}"),
                )],
            },
        };
        let unreadable_queue = scan.unreadable_paths();
        let plan = match plan {
            Ok(plan) => plan,
            Err(outcome) => {
                drop(locks);
                return Ok(match outcome {
                    FinishedTransaction::Changed { reason, .. } => FinishedTransaction::Changed {
                        reason,
                        unreadable_queue,
                    },
                    FinishedTransaction::Exempt { reason, .. } => FinishedTransaction::Exempt {
                        reason,
                        unreadable_queue,
                    },
                    FinishedTransaction::NoRecord { .. } => {
                        FinishedTransaction::NoRecord { unreadable_queue }
                    }
                    other => other,
                });
            }
        };
        // Input the harness holds cancels a verdict too: it isn't a
        // queue document, so the scan above can't see it, and the
        // caller re-observed it just before this transaction rather
        // than trusting the classification's screen. A verdict
        // takes every phase. Deliverable pending work will run
        // whatever its queueing time, and claimed work may be
        // typing now whatever a tombstone or a passed deadline says,
        // so neither is dated; a stale claim only defers the stamp
        // until the next drain's recovery files or repends it.
        // Processed and failed work is dated against the stamped
        // turn, by the anchor the watcher clears with: the turn's
        // end where one stands, and the episode's `since` where
        // none does, because a screen-only verdict was first seen
        // then. Work placed at or before that anchor belongs to the
        // stamped turn or an earlier one, however much of it the
        // queue has kept.
        //
        // A dead stamp answers a different question. Waiting work
        // and held input don't cancel one, because a lane whose
        // harness is gone runs neither and its reports still need
        // to move, and neither does work that crossed the barrier
        // before this pass, because the pass re-proved the harness
        // gone after it. Work whose claim, typing or delivery
        // landed after the pass's own clock is the case that
        // cancels one: a harness that took real work while the pass
        // was judging it dead either came back or was never gone,
        // so the next pass judges it afresh rather than this one
        // moving its span. A stranded paste counts here beside the
        // claimed and filed shapes, since its typing reached the
        // composer during the pass however long the prompt had
        // waited; `work_after` takes no other pending work.
        // Inflight and failed work is dated by
        // its newest barrier stamp (its filing only where none
        // stands), so a stale claim a deadline only filed during
        // the pass spares nobody, however fresh the filing looks.
        // The same dating is conservative in the other direction:
        // a stale claim whose typing landed during the pass can
        // spare a gone lane.
        let mut work: Vec<String> = Vec::new();
        let mut keep = |id: &str| {
            if !work.iter().any(|held| held == id) {
                work.push(id.to_owned());
            }
        };
        if dead {
            for id in scan.work_after(
                crossed_anchor,
                &[
                    QueuePhase::Pending,
                    QueuePhase::Inflight,
                    QueuePhase::Processed,
                    QueuePhase::Failed,
                ],
            ) {
                keep(&id);
            }
        } else {
            for item in &scan.items {
                if item.work && matches!(item.phase, QueuePhase::Pending | QueuePhase::Inflight) {
                    keep(&item.id);
                }
            }
            for id in scan.work_after(crossed_anchor, &[QueuePhase::Processed, QueuePhase::Failed])
            {
                keep(&id);
            }
        }
        work.sort();
        // A proving document wins over a broken one, so proven
        // work cancels by name first. Only where nothing else
        // cancelled does an unknown decide, and it decides
        // against stamping: this question is whether there's no
        // work, and an unreadable pending document may be work at
        // any age, while one that already crossed the barrier is
        // dated by its file time against the same anchor its
        // readable counterpart answers to. A lane that won't list
        // and a queue root nobody can stat have no date to rule
        // them out with, a pending lane beside a dead stamp aside.
        if !work.is_empty() || (!dead && queued_inputs > 0) {
            drop(locks);
            return Ok(FinishedTransaction::CancelledByWork {
                items: work,
                queued_inputs,
                unreadable_queue,
            });
        }
        let undated: &[QueuePhase] = if dead {
            &[]
        } else {
            &[QueuePhase::Pending, QueuePhase::Inflight]
        };
        if let Some(unknown) = scan
            .unreadable
            .iter()
            .find(|unknown| unknown.could_cancel(undated, crossed_anchor, dead))
        {
            drop(locks);
            return Ok(FinishedTransaction::Unjudged {
                reason: format!(
                    "the queue holds something nobody could read that could be work \
                     ({}), so nothing proves there's no work; repair or remove it and \
                     the next pass judges the lane afresh",
                    unknown.path
                ),
                unreadable_queue,
            });
        }
        let mut record = plan
            .snapshot
            .record(agent)
            .expect("snapshot record")
            .clone();
        let already = record.finished().is_some_and(|old| old.same_finish(stamp));
        if !already {
            record.set_finished(Some(stamp));
            if let Err(error) = self.save(&record) {
                drop(locks);
                return Err(error);
            }
        }
        // Reports move even on a same-stamp repeat, which is what a
        // crash between the stamp and the rewrites leaves behind.
        let result = self.write_rehome(&plan);
        drop(locks);
        if let Err((moved, error)) = result {
            return Err(fail(format!(
                "{agent:?}'s finished stamp stands, but rehoming its reports failed part \
                 way ({error}); {} already moved, and a later pass converges the rest \
                 while the episode stands",
                if moved.is_empty() {
                    "no report".to_owned()
                } else {
                    moved.join(", ")
                }
            )));
        }
        if already && plan.reports.is_empty() {
            return Ok(FinishedTransaction::AlreadyStamped {
                unreadable: plan.snapshot.unreadable.clone(),
                unreadable_queue,
            });
        }
        Ok(FinishedTransaction::Stamped {
            reports: plan.reports,
            warnings: plan.warnings,
            unreadable: plan.snapshot.unreadable.clone(),
            unreadable_queue,
        })
    }

    pub(crate) fn clear_finished_stamp_under_lifecycle(
        &self,
        agent: &str,
        token: &str,
    ) -> Result<bool> {
        let _cap = self.cap_leaf_lock()?;
        let Ok(mut record) = read_record_at(&self.registry, agent) else {
            return Ok(false);
        };
        if record.token != token || record.finished().is_none() {
            return Ok(false);
        }
        // Clearing writes the record too, so it needs the stamp's
        // own guards: a departing lane's bytes are a stop route's,
        // a journal's are the journal's, and malformed markers
        // prove nothing either way.
        let departures = read_departures(&self.registry);
        if !departures.malformed.is_empty()
            || departures.names_current_token(&record.token)
            || self
                .pending_journal_names()
                .map_or(true, |names| names.contains(agent))
        {
            return Ok(false);
        }
        record.set_finished(None);
        self.save(&record)?;
        Ok(true)
    }

    pub(crate) fn clear_finished_stamp(
        &self,
        agent: &str,
        expected_token: Option<&str>,
    ) -> Result<bool> {
        // Clearing is a write about one generation, like the stamp
        // it undoes, so an absent token proves nothing to clear.
        let Some(expected_token) = expected_token else {
            return Ok(false);
        };
        let _lifecycle = self.lock_exact(agent)?;
        let Ok(record) = read_record_at(&self.registry, agent) else {
            return Ok(false);
        };
        if expected_token != record.token {
            return Ok(false);
        }
        self.clear_finished_stamp_under_lifecycle(agent, &record.token)
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The warnings a revive owes when the lane lands in a span
    /// that's already full. A rewrite never refuses for the cap, so
    /// the document has to say where the lane counted instead; the
    /// carried record judges as the running, undeparting lane the
    /// revive is about to make it, whether it sits archived, in a
    /// journal, or live when the question is asked.
    fn revive_span_warnings(
        &self,
        snapshot: &super::direct_reports::Snapshot,
        record: &AgentRecord,
        designated: Option<&str>,
    ) -> Vec<String> {
        let (cap, mut warnings) = self.cap_and_warnings(snapshot, true);
        let Some(cap) = cap else {
            return warnings;
        };
        let nodes = Self::carried_nodes(snapshot, record);
        let tree = effective_tree(&nodes, Path::new(&snapshot.registry), designated);
        if let Some(parent) = tree.parent(&record.name) {
            let count = super::direct_reports::live_reports(&nodes, &tree, parent).len();
            if count >= cap {
                warnings.push(format!(
                    "direct reports: reviving {:?} left {:?} with {count} counted reports, \
                     at or over direct_report_cap {cap}; a revive never refuses for the \
                     cap, so {} finished lanes with '{}' when the span is reviewed",
                    record.name,
                    parent,
                    self.park_verb(designated, "park"),
                    self.park_command(&["NAME".to_owned()])
                ));
            }
        }
        warnings
    }

    /// The snapshot's nodes with `record` standing in for whatever
    /// the snapshot held under its name, judged running and not
    /// departing: an archived or journalled lane isn't in the
    /// snapshot at all, and a marker the revive is about to clear
    /// mustn't decide the edge it carries.
    fn carried_nodes(
        snapshot: &super::direct_reports::Snapshot,
        record: &AgentRecord,
    ) -> Vec<ControlNode> {
        let mut nodes = snapshot.nodes();
        nodes.retain(|n| n.name != record.name);
        nodes.extend(super::control::control_nodes_at(
            std::slice::from_ref(record),
            &snapshot.departures,
            snapshot.now,
        ));
        if let Some(subject) = nodes.iter_mut().find(|n| n.name == record.name) {
            subject.lifecycle = "running".to_owned();
            subject.departing = false;
            subject.reachable = true;
        }
        nodes.sort_by(|a, b| a.name.cmp(&b.name));
        nodes
    }

    /// Rejudge one carried record's edge against a fresh snapshot.
    ///
    /// The writer table is the whole contract here: a revive keeps
    /// a carried edge only while the manager is still eligible for
    /// that edge — the coordinator, a current grant, or the creator
    /// whose creation proof this one helper still carries — and
    /// otherwise the lane takes the unowned marker. A manager who
    /// stopped while the report was archived resolves to nobody,
    /// and that stale edge isn't a third answer beside those two;
    /// neither is rehoming to an ancestor nobody asked to move the
    /// lane to. The park and role ride raw, the finished stamp
    /// drops, and a free or foreign lane stays exactly as it was.
    /// The snapshot comes first even for a parked lane, because a
    /// malformed departure marker fails closed for every tree
    /// writer, and a dry plan built on this mustn't promise a
    /// revive the real command will refuse.
    fn rejudge_carried(&self, record: &mut AgentRecord) -> Result<Value> {
        record.set_finished(None);
        let snapshot = self.direct_snapshot()?;
        // The designation resolves with the carried record included:
        // an archived coordinator, or one a ready journal archived,
        // isn't in the live snapshot, so the snapshot alone calls it
        // unresolved and a dry plan would judge its edge as an
        // ordinary lane's while the real revive, after the rename or
        // the designation rewrite, sees the root.
        let mut records: Vec<AgentRecord> = snapshot
            .records
            .iter()
            .filter(|r| r.name != record.name)
            .cloned()
            .collect();
        records.push(record.clone());
        let designated = match super::control::designated_record_from(&self.registry, &records) {
            Ok(Some((_, Some(root)))) => Some(root.name),
            Ok(_) => None,
            // A damaged designation designates nobody in the
            // snapshot too; `tree` errors on it by name.
            Err(_) => snapshot.designated.clone(),
        };
        let designated = designated.as_deref();
        if record.parked().is_some() {
            return Ok(json!({"outcome": "parked", "manager": Value::Null,
                "warnings": self.revive_span_warnings(&snapshot, record, designated)}));
        }
        if Some(record.name.as_str()) == designated {
            record.set_unowned(None);
            return Ok(json!({"outcome": "coordinator", "manager": Value::Null,
                "warnings": Vec::<String>::new()}));
        }
        let Some(edge) = record.edge(MANAGED_BY) else {
            return Ok(
                json!({"outcome": if record.unowned().is_some() { "unowned" } else { "free" },
                "manager": Value::Null,
                "warnings": self.revive_span_warnings(&snapshot, record, designated)}),
            );
        };
        if Path::new(&edge.registry) != Path::new(&snapshot.registry) {
            return Ok(json!({"outcome": "foreign", "manager": edge.agent,
                "warnings": Vec::<String>::new()}));
        }
        let nodes = Self::carried_nodes(&snapshot, record);
        let subject = nodes
            .iter()
            .find(|n| n.name == record.name)
            .cloned()
            .expect("subject");
        let manager = resolve(&nodes, Path::new(&snapshot.registry), &edge).cloned();
        // `edge_authority` already answers nobody for a parked,
        // finished, departing, terminal, declined or revoked
        // manager, creation edges included, and it grants a creator
        // exactly the helper it created. What it can't see is the
        // rest of the shape: a self-edge, a token two records
        // answer to, and a cycle the recorded edges themselves
        // close. Each of those is an edge nobody may keep.
        let authority = manager.as_ref().and_then(|manager| {
            (manager.name != record.name
                && nodes.iter().filter(|n| n.answers_to(&edge.token)).count() == 1)
                .then(|| {
                    super::control::edge_authority(
                        &nodes,
                        Path::new(&snapshot.registry),
                        designated,
                        &subject,
                        manager,
                    )
                })
                .flatten()
        });
        let tree = effective_tree(&nodes, Path::new(&snapshot.registry), designated);
        if let (Some(manager), Some(authority)) = (&manager, authority) {
            if !super::direct_reports::raw_cycle(&tree, &record.name) {
                record.set_unowned(None);
                return Ok(json!({"outcome": "kept", "manager": manager.name,
                    "authority": authority,
                    "warnings": self.revive_span_warnings(&snapshot, record, designated)}));
            }
        }
        // Still eligible, else the marker. That covers the manager
        // who stopped while this lane was archived, the one who's
        // parked or finished or declined now, and the nominal
        // manager nobody ever granted; the recorded name rides in
        // the outcome so an operator can see whose span the lane
        // left, and `created_by` stays the provenance it always was.
        let recorded = edge.agent.clone();
        record.set_edge(MANAGED_BY, None);
        record.set_unowned(Some(&unowned_marker(
            snapshot.now,
            json!({"kind": "revive"}),
            "revive",
        )));
        Ok(json!({"outcome": "unowned", "manager": Value::Null,
            "recorded_manager": recorded,
            "resolved": manager.is_some(),
            "warnings": self.revive_span_warnings(&snapshot, record, designated)}))
    }

    /// The carrier a fresh revive candidate copies its edge from,
    /// judged in a brief cap-leaf scope.
    pub(super) fn rejudged_revive_carrier(&self, record: &AgentRecord) -> Result<AgentRecord> {
        let _cap = self.cap_leaf_lock()?;
        let mut carrier = record.clone();
        self.rejudge_carried(&mut carrier)?;
        Ok(carrier)
    }

    /// What a dry run says the carried edge would become: the real
    /// rejudgement, run on a clone. The snapshot it reads creates and
    /// locks nothing, which a dry run promises, and a registry it
    /// can't judge says so in the row rather than guessing an edge.
    pub(super) fn planned_revive_edge(&self, record: &AgentRecord) -> Value {
        let mut planned = record.clone();
        match self.rejudge_carried(&mut planned) {
            Ok(outcome) => outcome,
            Err(error) => json!({
                "outcome": "unjudged",
                "manager": Value::Null,
                "error": error.to_string(),
            }),
        }
    }

    /// Rejudge a record a revive is bringing back under its own
    /// token — an archived lane renamed back, or a live headless
    /// one whose wrapper relaunches in place — and clear the
    /// departure markers that generation replaces, both under the
    /// lifecycle lock the caller holds and the cap leaf taken here.
    ///
    /// Marker clearing happens in each revive transaction and
    /// nowhere else, and this shape is the one that needs it most:
    /// the lane comes back under its old token, so a marker a crash
    /// left between archival and the stop's settlement, or one a
    /// hand-finished stop kept, would leave it departing for ever,
    /// with nothing in the result saying why delegates refuse it.
    /// The judgement comes first, because the carried nodes
    /// already stand the subject up as running and undeparting, so
    /// the snapshot never needed the markers gone; a snapshot
    /// refusal therefore leaves them exactly as it found them.
    /// What a later rollback still can't restore is a marker this
    /// cleared before the rename or the launch failed, and that's
    /// the stale half the review priced: an archived lane's marker
    /// pins no live record and its stop already settled the span,
    /// so losing it changes no tree a reader can see, while
    /// keeping it would leave the revived lane departing for ever.
    pub(super) fn rejudge_revive_edge_under_lifecycle(
        &self,
        record: &mut AgentRecord,
    ) -> Result<Value> {
        let _cap = self.cap_leaf_lock()?;
        let tokens: BTreeSet<String> = std::iter::once(record.token.clone())
            .chain(record.former_tokens())
            .collect();
        let mut outcome = self.rejudge_carried(record)?;
        let cleared = clear_departures_for_tokens(&self.registry, &tokens)?;
        outcome["departures_cleared"] = json!(cleared);
        Ok(outcome)
    }

    /// Amend a published revive under the cap leaf its caller holds:
    /// a designation still naming the old token set moves to the
    /// current generation, old departure markers clear by exact
    /// token, and a current record's edge is rejudged.
    pub(super) fn amend_revive_under_cap(
        &self,
        record: &mut AgentRecord,
        old_tokens: &[String],
        designation_only: bool,
    ) -> Result<Value> {
        let mut designation = "unchanged";
        // An unreadable designation refuses rather than reading as
        // none: swallowing it here would remove the debt beside a
        // designation nobody judged, and the debt is the only proof
        // of whose designation the old token set was.
        if let Some((standing, _)) =
            super::control::designated_record_from(&self.registry, std::slice::from_ref(record))?
        {
            if old_tokens.contains(&standing.token) && standing.token != record.token {
                self.write_designation_locked(record)?;
                designation = "rewritten";
            } else if standing.token == record.token {
                designation = "already-current";
            } else {
                designation = "moved-away";
            }
        }
        let cleared =
            clear_departures_for_tokens(&self.registry, &old_tokens.iter().cloned().collect())?;
        let edge = if designation_only {
            json!({"outcome": "designation-only"})
        } else {
            let outcome = self.rejudge_carried(record)?;
            // The debt's own write, made by the operation that owns
            // it. Rename completion settles debts inside its journal
            // and both name locks, so the guarded save would refuse
            // the very record that journal pins for this caller; the
            // ordinary amendment has already rechecked under its
            // locks that no revive journal stands and that this
            // record still answers to the published token.
            self.save_as_owner(record)?;
            outcome
        };
        Ok(json!({"designation": designation, "departures_cleared": cleared, "edge": edge}))
    }

    /// Settle what a minting revive's 32-token bound would strand,
    /// and hand the locked revive the token set this judged.
    ///
    /// The pins come back whether or not anything evicts. Returning
    /// nothing for the ordinary case left the locked revive
    /// comparing nothing, so a lane that fully revived and died
    /// again inside the gap got revived by a command that had
    /// judged its predecessor. `None` now means only that no live
    /// record stood to judge, which is a journal mid-publication or
    /// a name that isn't there.
    ///
    /// Reports settle by proof, never by repointing provenance.
    /// `created_by` doesn't move at all, because rewriting it would
    /// manufacture creation proof for a generation that didn't
    /// create the helper, and a foreign edge isn't this registry's
    /// to touch whatever token it names. A report in this registry
    /// takes an assigned edge to the pre-revive current token when
    /// the reviving lane is the coordinator or holds a current
    /// grant, and the unowned marker when its proof just aged out.
    /// That marker is irreversible when the revive then refuses,
    /// which is the cost of trying rather than a loss the bound was
    /// going to take anyway. A parked report's remembered edge
    /// settles the same way, with no remembered edge left where the
    /// marker would stand, since unpark already decides a lane with
    /// none. Unreadable, archived, journalled and departing reports
    /// stay with unpark, their own revive and the audit: a journal
    /// reserves the name and still owes its operation (a revive
    /// journal pins exact bytes by digest as well), so rewriting
    /// one here would take the record from the completion that
    /// rejudges the carried edge anyway, and a departing report's
    /// record belongs to its own stop.
    pub(crate) fn revive_evicted_token_transaction(
        &self,
        agent: &str,
        expected_token: Option<&str>,
    ) -> Result<Option<EvictedTokenPins>> {
        // What one judgement round hands the lock-set closure: the
        // snapshot it judged, the reviving record, the tokens
        // falling off it, the names the round locks, and the
        // journal pins it read.
        type JudgedEviction = (
            super::direct_reports::Snapshot,
            AgentRecord,
            BTreeSet<String>,
            BTreeSet<String>,
            BTreeSet<String>,
        );
        let judged = self.narrow_transaction(
            "evicted-token transaction",
            |manager| {
                let snapshot = manager.direct_snapshot()?;
                let Some(record) = snapshot.record(agent).cloned() else {
                    return Ok((BTreeSet::new(), None));
                };
                if expected_token.is_some_and(|token| !token_matches(token, &record.token)) {
                    return Err(fail("agent was replaced before revive"));
                }
                let former = record.former_tokens();
                let mut evicted: BTreeSet<String> = former
                    .iter()
                    .take((former.len() + 1).saturating_sub(32))
                    .cloned()
                    .collect();
                // A report a revive, rename, or restart journal
                // pins isn't rewritten, and neither is one departing
                // under its own stop. A journal for the reviving lane
                // itself means its candidate already truncated the
                // tokens, so this round only pins what it judged.
                let journalled = manager.pending_journal_names()?;
                if journalled.contains(agent) {
                    evicted.clear();
                }
                let here = |edge: &Edge| {
                    Path::new(&edge.registry) == Path::new(&snapshot.registry)
                        && evicted.contains(&edge.token)
                };
                let names: BTreeSet<String> = snapshot
                    .records
                    .iter()
                    .filter(|r| {
                        r.name == agent
                            || (!journalled.contains(&r.name)
                                && !snapshot.departures.names_current_token(&r.token)
                                && (r.edge(MANAGED_BY).as_ref().is_some_and(here)
                                    || r.parked()
                                        .and_then(|p| p.previous_managed_by)
                                        .as_ref()
                                        .is_some_and(here)))
                    })
                    .map(|r| r.name.clone())
                    .collect();
                Ok((
                    names.clone(),
                    Some((snapshot, record, evicted, names, journalled)),
                ))
            },
            |judged: &Option<JudgedEviction>| {
                judged
                    .as_ref()
                    .map(|(_, _, _, names, _)| names.clone())
                    .unwrap_or_default()
            },
            |_| None,
        );
        let (locks, judged) = judged?;
        let Some((snapshot, record, evicted, _, journalled)) = judged else {
            return Ok(None);
        };
        let pins = EvictedTokenPins {
            record_token: record.token.clone(),
            former_tokens: record.former_tokens(),
        };
        if evicted.is_empty() {
            drop(locks);
            return Ok(Some(pins));
        }
        // The designation is read before any report moves, and an
        // unreadable one refuses the whole transaction: swallowing
        // it would settle every report beside a root nobody judged,
        // and the revive would then evict the token the designation
        // may still name.
        let designation =
            super::control::designated_record_from(&self.registry, &snapshot.records)?;
        let nodes = snapshot.nodes();
        let real = snapshot.designated.as_deref() == Some(agent)
            || nodes.iter().find(|n| n.name == agent).is_some_and(|node| {
                super::control::current_grant(&nodes, Path::new(&snapshot.registry), node).is_some()
            });
        let here = |edge: &Edge| {
            Path::new(&edge.registry) == Path::new(&snapshot.registry)
                && evicted.contains(&edge.token)
        };
        for other in &snapshot.records {
            if other.name == agent
                || journalled.contains(&other.name)
                || snapshot.departures.names_current_token(&other.token)
            {
                continue;
            }
            let mut updated = other.clone();
            let mut changed = false;
            if updated.edge(MANAGED_BY).as_ref().is_some_and(here) {
                if updated.parked().is_some() {
                    // Parking wins over the recorded edge, so an
                    // older record carrying both loses the edge and
                    // takes no marker beside its park; the memory
                    // below is what settles.
                    updated.set_edge(MANAGED_BY, None);
                    updated.set_unowned(None);
                } else if real {
                    updated.set_edge(
                        MANAGED_BY,
                        Some(&super::direct_reports::assigned_edge(
                            &snapshot.registry,
                            &record.name,
                            &record.token,
                        )),
                    );
                    updated.set_unowned(None);
                } else {
                    updated.set_edge(MANAGED_BY, None);
                    updated.set_unowned(Some(&unowned_marker(
                        snapshot.now,
                        json!({"kind": "revive"}),
                        "revive",
                    )));
                }
                changed = true;
            }
            if let Some(mut parked) = updated.parked() {
                if parked.previous_managed_by.as_ref().is_some_and(here) {
                    parked.previous_managed_by = real.then(|| {
                        super::direct_reports::assigned_edge(
                            &snapshot.registry,
                            &record.name,
                            &record.token,
                        )
                    });
                    updated.set_parked(Some(&parked));
                    changed = true;
                }
            }
            if changed {
                self.save(&updated)?;
            }
        }
        if let Some((standing, _)) = designation {
            if evicted.contains(&standing.token) {
                // The same record answers to the current token, so
                // the rewrite is harmless even if the revive then
                // fails.
                self.write_designation_locked(&record)?;
            }
        }
        drop(locks);
        Ok(Some(pins))
    }
}

/// Copy a judged carrier's tree fields onto a candidate, with no
/// lock taken. The finished stamp never carries.
pub(crate) fn apply_carried_revive_edge(candidate: &mut AgentRecord, carrier: &AgentRecord) {
    for key in [MANAGED_BY, MANAGER_ROLE, PARKED, UNOWNED] {
        candidate.set_field(key, carrier.field(key).cloned());
    }
    candidate.set_field(FINISHED, None);
}

#[cfg(test)]
mod tests {
    use super::super::control::{
        controller_of, eligible_destination, manager_chain, proved_children, rehome_destination,
        tree_children, RehomeDestination,
    };
    use super::*;

    fn edge(agent: &str, proof: &str) -> Edge {
        Edge {
            unknown: Default::default(),
            agent: agent.to_owned(),
            registry: "/r".to_owned(),
            token: format!("t-{agent}"),
            proof: proof.to_owned(),
        }
    }
    fn node(name: &str) -> ControlNode {
        ControlNode {
            name: name.to_owned(),
            token: format!("t-{name}"),
            former_tokens: Vec::new(),
            managed_by: None,
            managed_by_malformed: false,
            created_by: None,
            lifecycle: "running".to_owned(),
            manager_role: None,
            parked: None,
            unowned: None,
            finished: None,
            departing: false,
            standing: false,
            now: 1_000_000.0,
            reachable: true,
        }
    }
    fn assigned(mut n: ControlNode, manager: &str) -> ControlNode {
        n.managed_by = Some(edge(manager, PROOF_ASSIGNED));
        n
    }
    fn created(mut n: ControlNode, manager: &str) -> ControlNode {
        n.managed_by = Some(edge(manager, PROOF_ANCESTRY));
        n.created_by = Some(edge(manager, PROOF_ANCESTRY));
        n
    }
    fn role(state: &str) -> ManagerRole {
        ManagerRole {
            schema: MANAGER_ROLE_SCHEMA.to_owned(),
            state: state.to_owned(),
            grant_id: Some("0123456789abcdef0123456789abcdef".to_owned()),
            root: Some(RoleRoot {
                name: "coord".to_owned(),
                registry: "/r".to_owned(),
                token: "t-coord".to_owned(),
                unknown: Default::default(),
            }),
            changed_at: 1.0,
            proof: if state == "declined" {
                json!({"kind":"self","agent":"x","token":"t-x"})
            } else {
                json!({"kind":"designated-coordinator","agent":"coord","token":"t-coord"})
            },
            charter_message_id: None,
            charter_attempt: Some(1),
            brief_sha256: None,
            unknown: Default::default(),
        }
    }
    fn granted(mut n: ControlNode) -> ControlNode {
        n.manager_role = Some(role("granted"));
        n
    }
    fn parked(mut n: ControlNode, review_at: f64) -> ControlNode {
        n.parked = Some(Parked {
            schema: PARKED_SCHEMA.to_owned(),
            parked_at: 900_000.0,
            parked_by: json!({"kind":"designated-coordinator","agent":"coord","token":"t-coord"}),
            reason: "finished".to_owned(),
            review_at,
            previous_managed_by: n.managed_by.clone(),
            unknown: Default::default(),
        });
        n.managed_by = None;
        n
    }
    fn tree(nodes: &[ControlNode]) -> EffectiveTree {
        let mut nodes = nodes.to_vec();
        nodes.sort_by(|a, b| a.name.cmp(&b.name));
        effective_tree(&nodes, Path::new("/r"), Some("coord"))
    }

    #[test]
    fn an_unclassified_slice_rolls_its_whole_span_up() {
        // The incident shape: finished lanes under a slice worker
        // nobody granted roll up to the coordinator, counted there.
        let mut nodes = vec![node("coord"), assigned(node("slice"), "coord")];
        for name in ["a", "b", "c"] {
            nodes.push(assigned(node(name), "slice"));
        }
        let t = tree(&nodes);
        for name in ["a", "b", "c"] {
            assert_eq!(t.parent(name), Some("coord"));
            assert_eq!(t.notes[name], "unclassified");
            assert!(t.counts(name));
            assert_eq!(t.raw[name].as_deref(), Some("slice"));
        }
        assert_eq!(
            controller_of(&nodes, Path::new("/r"), Some("coord"), "a").as_deref(),
            Some("coord")
        );
        assert!(tree_children(&nodes, Path::new("/r"), Some("coord"), "slice", false).is_empty());
    }

    #[test]
    fn creation_authorizes_one_helper_and_nothing_else() {
        let nodes = vec![
            node("coord"),
            assigned(node("lead"), "coord"),
            created(node("helper"), "lead"),
            assigned(node("other"), "lead"),
            created(node("deep"), "helper"),
        ];
        let t = tree(&nodes);
        assert_eq!(t.parent("helper"), Some("lead"));
        assert_eq!(t.recorded_authority["helper"], Some("creation"));
        assert_eq!(
            t.parent("other"),
            Some("coord"),
            "assigned to a creation-only manager"
        );
        assert_eq!(
            t.parent("deep"),
            Some("helper"),
            "chains of creation edges stand"
        );
        assert_eq!(
            manager_chain(&nodes, Path::new("/r"), Some("coord"), "deep"),
            ["helper", "lead", "coord"]
        );
    }

    #[test]
    fn declined_revoked_parked_finished_and_departing_hold_nothing() {
        for state in ["declined", "revoked"] {
            let mut lead = assigned(node("lead"), "coord");
            lead.manager_role = Some(role(state));
            let nodes = vec![node("coord"), lead, created(node("helper"), "lead")];
            let t = tree(&nodes);
            assert_eq!(
                t.parent("helper"),
                Some("coord"),
                "{state} ends creation authority too"
            );
        }
        let mut lead = granted(assigned(node("lead"), "coord"));
        lead.finished = Some(Finished::dead(1.0));
        let nodes = vec![node("coord"), lead.clone(), assigned(node("w"), "lead")];
        assert_eq!(tree(&nodes).parent("w"), Some("coord"));
        lead.finished = None;
        lead.departing = true;
        let nodes = vec![node("coord"), lead.clone(), assigned(node("w"), "lead")];
        let t = tree(&nodes);
        assert_eq!(t.parent("w"), Some("coord"));
        assert!(t.departing["lead"]);
        assert_eq!(
            t.notes["lead"], "managed",
            "departing is a flag, not a note"
        );
        // Standing exempts a stamp; terminal still holds nothing.
        lead.departing = false;
        lead.finished = Some(Finished::dead(1.0));
        lead.standing = true;
        let nodes = vec![node("coord"), lead.clone(), assigned(node("w"), "lead")];
        assert_eq!(tree(&nodes).parent("w"), Some("lead"));
        lead.lifecycle = "stopping".to_owned();
        let nodes = vec![node("coord"), lead, assigned(node("w"), "lead")];
        assert_eq!(tree(&nodes).parent("w"), Some("coord"));
    }

    #[test]
    fn parking_wins_and_expiry_only_changes_the_counting() {
        let lane = parked(assigned(node("lane"), "lead"), 2_000_000.0);
        let nodes = vec![
            node("coord"),
            granted(assigned(node("lead"), "coord")),
            lane.clone(),
        ];
        let t = tree(&nodes);
        assert_eq!(t.parent("lane"), Some("coord"));
        assert_eq!(t.notes["lane"], "parked");
        assert!(!t.counts("lane"));
        let mut overdue = lane;
        overdue.now = 2_000_000.0;
        // An older build's edge beside the park doesn't win.
        overdue.managed_by = Some(edge("lead", PROOF_ASSIGNED));
        let nodes = vec![
            node("coord"),
            granted(assigned(node("lead"), "coord")),
            overdue,
        ];
        let t = tree(&nodes);
        assert_eq!(t.parent("lane"), Some("coord"));
        assert_eq!(t.notes["lane"], "parked-overdue");
        assert!(t.counts("lane"));
    }

    #[test]
    fn counting_follows_the_lane_not_the_display() {
        let mut marked = node("marked");
        marked.unowned = Some(unowned_marker(1.0, json!({"kind":"unproved"}), "clear"));
        let mut stale = node("stale");
        stale.managed_by = Some(edge("gone", PROOF_ASSIGNED));
        let mut foreign = node("foreign");
        foreign.managed_by = Some(Edge {
            registry: "/other".to_owned(),
            ..edge("lead", PROOF_ASSIGNED)
        });
        let mut malformed = node("malformed");
        malformed.managed_by_malformed = true;
        let nodes = vec![
            node("coord"),
            node("free"),
            marked,
            stale,
            foreign,
            malformed,
            assigned(node("nominal"), "free"),
        ];
        let t = tree(&nodes);
        assert!(
            !t.counts("free")
                && !t.counts("stale")
                && !t.counts("foreign")
                && !t.counts("malformed")
        );
        assert!(t.counts("marked"));
        assert_eq!(t.notes["marked"], "unowned");
        assert!(
            t.counts("nominal"),
            "a resolved chain ending free still counts at the root"
        );
        assert_eq!(t.parent("nominal"), Some("coord"));
        assert_eq!(t.notes["stale"], "manager-not-here");
        // Placement, proof, and counting are three sets. The tree
        // hangs every lane under the root, while only the marker
        // and the resolved chain prove a report there, and those
        // two are exactly the ones the cap charges in this fixture.
        assert_eq!(
            tree_children(&nodes, Path::new("/r"), Some("coord"), "coord", false),
            ["foreign", "free", "malformed", "marked", "nominal", "stale"]
        );
        assert_eq!(
            proved_children(&nodes, Path::new("/r"), Some("coord"), "coord", false),
            ["marked", "nominal"]
        );
        assert!(t.proved_ancestors("free").is_empty());
        assert!(t.proved_ancestors("foreign").is_empty());
        assert_eq!(t.proved_ancestors("nominal"), ["coord"]);
        // No designation: the marker counts against nobody.
        let t = effective_tree(&nodes, Path::new("/r"), None);
        assert_eq!(t.parent("marked"), None);
        assert!(t.counts("marked"));
    }

    #[test]
    fn cycles_cut_deterministically_and_nominal_cycles_roll_up() {
        let nodes = vec![
            node("coord"),
            granted(assigned(node("a"), "b")),
            granted(assigned(node("b"), "a")),
            assigned(node("x"), "y"),
            assigned(node("y"), "x"),
        ];
        let t = tree(&nodes);
        assert_eq!(t.notes["a"], "cycle");
        assert_eq!(t.parent("a"), Some("coord"));
        assert_eq!(t.parent("b"), Some("a"));
        assert_eq!(t.parent("x"), Some("coord"));
        assert_eq!(t.notes["x"], "unclassified");
        assert!(t.counts("x"));
    }

    #[test]
    fn an_unreachable_manager_keeps_reports_but_not_notices() {
        let mut lead = granted(assigned(node("lead"), "coord"));
        lead.reachable = false;
        let nodes = vec![node("coord"), lead, assigned(node("w"), "lead")];
        assert_eq!(tree(&nodes).parent("w"), Some("lead"));
        assert_eq!(
            controller_of(&nodes, Path::new("/r"), Some("coord"), "w").as_deref(),
            Some("coord")
        );
    }

    #[test]
    fn grant_currency_is_provenance_not_the_current_root() {
        let mut lead = granted(node("lead"));
        lead.manager_role
            .as_mut()
            .unwrap()
            .root
            .as_mut()
            .unwrap()
            .token = "t-old-coord".to_owned();
        let nodes = vec![node("coord"), lead.clone(), assigned(node("w"), "lead")];
        assert_eq!(
            tree(&nodes).parent("w"),
            Some("lead"),
            "a previous root still routes"
        );
        lead.manager_role
            .as_mut()
            .unwrap()
            .root
            .as_mut()
            .unwrap()
            .registry = "/other".to_owned();
        let nodes = vec![node("coord"), lead.clone(), assigned(node("w"), "lead")];
        assert_eq!(
            tree(&nodes).parent("w"),
            Some("coord"),
            "a foreign grant isn't current"
        );
        // Two records answering to the granter token.
        let mut lead = granted(node("lead"));
        lead.former_tokens = vec!["t-coord".to_owned()];
        let nodes = vec![node("coord"), lead, assigned(node("w"), "lead")];
        assert_eq!(tree(&nodes).parent("w"), Some("coord"));
    }

    #[test]
    fn eligibility_excludes_creation_descendants_and_the_departing() {
        let nodes = vec![
            node("coord"),
            granted(assigned(node("lead"), "coord")),
            created(node("helper"), "lead"),
            assigned(node("w"), "lead"),
            granted(assigned(node("sub"), "lead")),
        ];
        let t = tree(&nodes);
        let eligible = |candidate: &str, departing: Option<&str>, moving: &[String]| {
            eligible_destination(
                &nodes,
                &t,
                Path::new("/r"),
                Some("coord"),
                candidate,
                departing,
                moving,
            )
        };
        assert!(eligible("coord", Some("lead"), &["w".to_owned()]));
        assert!(
            !eligible("helper", Some("lead"), &["w".to_owned()]),
            "creation-only"
        );
        assert!(
            !eligible("sub", Some("lead"), &["w".to_owned()]),
            "descendant of the departing"
        );
        assert!(!eligible("lead", Some("lead"), &["w".to_owned()]));
        assert_eq!(
            rehome_destination(
                &nodes,
                &t,
                Path::new("/r"),
                Some("coord"),
                &["helper".to_owned()],
                Some("lead"),
                "w"
            ),
            RehomeDestination::Manager("coord".to_owned())
        );
        assert_eq!(
            rehome_destination(
                &nodes,
                &t,
                Path::new("/r"),
                None,
                &["helper".to_owned()],
                Some("lead"),
                "w"
            ),
            RehomeDestination::Unowned
        );
    }

    #[test]
    fn a_simulation_carries_the_whole_state() {
        let nodes = vec![
            node("coord"),
            assigned(node("lead"), "coord"),
            assigned(node("w"), "lead"),
        ];
        let state = TreeState {
            nodes,
            designated: Some("coord".to_owned()),
            registry: "/r".to_owned(),
            now: 1_000_000.0,
        };
        let granted_state = state.simulate(&Simulation {
            changes: BTreeMap::from([(
                "lead".to_owned(),
                NodeChange {
                    manager_role: Some(Some(role("granted"))),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        });
        assert_eq!(granted_state.tree().parent("w"), Some("lead"));
        let removed = granted_state.simulate(&Simulation {
            remove: BTreeSet::from(["coord".to_owned()]),
            designated: Some(None),
            ..Default::default()
        });
        assert_eq!(removed.tree().parent("w"), Some("lead"));
        assert_eq!(removed.tree().parent("lead"), None);
    }

    #[test]
    fn finished_identity_is_per_kind() {
        let a = Finished::verdict(false, 10.0, Some(5.0), Some(9.0), "DONE: shipped it well");
        let b = Finished::verdict(false, 99.0, Some(5.0), Some(9.0), "DONE: other words");
        assert!(a.same_finish(&b), "turn stamps decide, since doesn't");
        let c = Finished::verdict(false, 10.0, None, Some(9.0), "DONE: shipped");
        assert!(a.same_finish(&c), "a rewrapped fragment is a word-prefix");
        let d = Finished::verdict(false, 10.0, None, Some(11.0), "DONE: shipped");
        assert!(!a.same_finish(&d), "turn ends disagree");
        assert!(Finished::dead(3.0).same_finish(&Finished::dead(3.0)));
        assert!(!Finished::dead(3.0).same_finish(&Finished::dead(4.0)));
        assert!(!Finished::dead(3.0).same_finish(&a));
    }
}
