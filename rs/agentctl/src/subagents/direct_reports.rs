//! The direct-report cap and delegation (#3015
//! agentctl-direct-report-cap).
//!
//! The cap reads the role-effective tree's parents and counting
//! flag. A nominal manager relieves nobody's span, an overdue park
//! and a deliberate-unowned marker count at the coordinator, free
//! and stale lanes count for nobody, and finished work's remedy is
//! parking or retiring it before any split. Every change simulates
//! the whole tree state, because a grant or a finish moves lanes an
//! edge-only picture wouldn't. Delegate grants an ungranted target
//! in the same command when the actor has standing, and its one
//! message carries the brief, the roster, and the charter last.
//!
//! `.direct_reports.lock` is a leaf lock: taken only after any
//! lifecycle locks, identity where identity is already held, and
//! the designation lock where a tree writer holds it (the one
//! global order, #3129 and #3135: chat-binding, designation,
//! sorted lifecycle locks, identity where a path takes it, then
//! this leaf), with no lifecycle, identity, queue, pane, or
//! designation lock taken inside it. A start drops it after the
//! first record save and a delegate before the brief send; a
//! replacement drops it with its binding lock once the designation
//! lands, before declarations work, while an org move keeps its
//! whole set through the designation's side effects and its
//! read-back. A real delegate first takes the
//! chat-binding lock a rename holds and re-canonicalises its target
//! and lanes under it, so alias resolution cannot reorder the sorted
//! lifecycle locks that follow; it drops every lock before the send,
//! and a dry run takes none. A coordinator replacement and a repair
//! apply take the chat-binding lock before the designation lock —
//! the one global order, binding, designation, sorted lifecycle,
//! identity where a path takes it, then the cap leaf, so a tree move
//! that holds binding while it waits for designation cannot deadlock
//! against a set holding designation while it waits for binding
//! (#3135 review) — then that same sorted lifecycle and cap order,
//! holding the cap
//! through the edge writes and, for a replacement, the designation
//! write itself, so no start can record a lane under the old
//! coordinator in between. Their lane set is dynamic, so a set that
//! changed while its locks were taken drops them and plans again,
//! bounded, rather than locking a new name out of sorted order.
//! Binding stands beside it on the tree writers above, and a
//! finished-stamp round is the path that holds it under a queue's
//! `.delivery.lock`, taking every lock in its set as a nonblocking
//! try so it waits on nothing while holding anything; no pane lock
//! stands beside it, and nothing inside it waits for or tries
//! another lock, so a drain's delivery yield and pane retake, a
//! countermand's second pane, per-item claim tries, and layout
//! migration's tries inside an agent directory add no edge to or from
//! it (the queue crate's lock order carries the proof). The cap lock
//! serialises cap participants
//! only; stop, rename (outside a delegate, rewire, or org window),
//! clearing a designation, adopt, and restore can still move the
//! tree, and adopt, restore, a coordinator replacement or repair,
//! and an org move's pins or root may exceed the cap by design.
//! The start sentence above does not cover adopt, which holds no
//! cap lock through its save: an adoption during a replacement can
//! record an edge to the old coordinator that still resolves, so no
//! later repair calls that lane stranded.

use super::control::{
    cleaned_purpose, control_nodes_at, current_grant, designated_record_from, effective_tree,
    resolve, start_edge_warning, ControlNode, Designation, Edge, EffectiveTree, RecordPin,
    CONDITIONAL_RETIREMENT_REMEDY, CREATED_BY, DESIGNATION_FILE, MANAGED_BY, PROOF_ANCESTRY,
    PROOF_ASSIGNED,
};
use super::coordination::{
    unowned_marker, Departures, EdgesOff, ManagerRole, NodeChange, Simulation, TreeContext,
    TreeState, Unowned,
};
use super::*;
use crate::sender_header::Sender;

/// The leaf registry lock serialising cap checks with record creation.
pub(super) const DIRECT_REPORTS_LOCK: &str = ".direct_reports.lock";

/// Edges one start prepared once: the cap checks and the record use
/// the same explicit and ancestry edges, never a reread tree.
#[derive(Clone, Debug)]
pub(super) struct PreparedCreation {
    explicit: Option<Edge>,
    ancestry: Option<Edge>,
    record_edges: bool,
    /// A departing caller keeps `created_by` as provenance, but
    /// no `managed_by` lands on it and the marker does instead.
    departing_caller: bool,
    unowned: Option<Unowned>,
}

impl PreparedCreation {
    /// The `managed_by` edge the record will carry: explicit first,
    /// else ancestry when edges are recorded.
    fn managed(&self) -> Option<Edge> {
        self.explicit.clone().or_else(|| {
            (self.record_edges && !self.departing_caller)
                .then(|| self.ancestry.clone())
                .flatten()
        })
    }
}

/// A `start --takes-reports` request set by the CLI (#3015).
#[derive(Clone, Debug)]
pub(super) struct TakesRequest {
    names: Vec<String>,
    brief_file: PathBuf,
    sender: Sender,
}

/// What a `--takes-reports` check settled, for post-launch revalidation.
#[derive(Clone, Debug)]
pub(super) struct TakesChecked {
    source: String,
    names: Vec<String>,
    tokens: BTreeMap<String, String>,
}

/// One registry snapshot for cap decisions: readable records in name
/// order, unreadable registered names, and the designated root.
pub(super) struct Snapshot {
    pub(super) records: Vec<AgentRecord>,
    pub(super) unreadable: Vec<String>,
    pub(super) designated: Option<String>,
    pub(super) designation_unresolved: bool,
    pub(super) registry: String,
    pub(super) departures: Departures,
    pub(super) now: f64,
}

impl Snapshot {
    pub(super) fn nodes(&self) -> Vec<ControlNode> {
        control_nodes_at(&self.records, &self.departures, self.now)
    }
    pub(super) fn state(&self) -> TreeState {
        TreeState {
            nodes: self.nodes(),
            designated: self.designated.clone(),
            registry: self.registry.clone(),
            now: self.now,
        }
    }
    pub(super) fn simulate_state(
        &self,
        simulation: &Simulation,
    ) -> (Vec<ControlNode>, EffectiveTree) {
        self.state().simulated_tree(simulation)
    }

    pub(super) fn tree(&self, nodes: &[ControlNode]) -> EffectiveTree {
        effective_tree(nodes, Path::new(&self.registry), self.designated.as_deref())
    }

    pub(super) fn record(&self, name: &str) -> Option<&AgentRecord> {
        self.records.iter().find(|record| record.name == name)
    }

    pub(super) fn context<'a>(&'a self, nodes: &'a [ControlNode]) -> TreeContext<'a> {
        TreeContext::new(nodes, &self.registry, self.designated.as_deref())
    }

    /// Edge-only shorthand over the whole-state simulation.
    pub(super) fn simulate(
        &self,
        changes: &BTreeMap<String, Option<Edge>>,
        added: Option<ControlNode>,
    ) -> (Vec<ControlNode>, EffectiveTree) {
        self.simulate_state(&Simulation {
            changes: changes
                .iter()
                .map(|(n, e)| (n.clone(), NodeChange::edge(e.clone())))
                .collect(),
            add: added.into_iter().collect(),
            ..Default::default()
        })
    }
}

/// One coordinator-report rewire, its locks still held (#3129): a
/// replacement writes the designation before dropping them, so no
/// start can record a lane under the old coordinator in between, and
/// a repair reads its final tree under them.
pub(super) struct ReportRewire {
    /// The snapshot the writes were proposed from, under every lock.
    snapshot: Snapshot,
    /// Reports whose edge now names the target, in name order.
    pub(super) rewired: Vec<String>,
    /// Whether the target's own manager edge was cleared, because
    /// the proposed edges would have left it in a raw cycle.
    pub(super) coordinator_edge_cleared: bool,
    /// Reports a journal or a departure pinned, left byte-exact
    /// while the rest of the span moved, in name order.
    pub(super) skipped: Vec<String>,
    /// One named warning per skipped report, in the same order.
    pub(super) warnings: Vec<String>,
    /// Records that could not be written, by name and error: a
    /// report, or the coordinator's own cycle-clearing write.
    failed: Vec<Value>,
    _lanes: Vec<LifecycleLock>,
    _cap: agent_queue::fsio::HeldLock,
}

/// One rewire plan: the reports the writes may move, beside the
/// pinned ones they must leave alone and the warning naming each.
/// The locked round compares the whole plan, not just the movable
/// names, so a lane that gained or lost a pin during the lock wait
/// replans rather than riding a stale verdict.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct RewirePlan {
    names: Vec<String>,
    skipped: Vec<String>,
    warnings: Vec<String>,
}

/// Live counted direct reports of `manager`, in name order. The
/// cap reads role-effective parents and the counting flag instead
/// of excluding notes, so a nominal manager relieves nobody's span
/// and an overdue park or deliberate marker counts at the root.
pub(super) fn live_reports(
    nodes: &[ControlNode],
    tree: &EffectiveTree,
    manager: &str,
) -> Vec<String> {
    let mut reports: Vec<String> = nodes
        .iter()
        .filter(|node| node.live() && node.name != manager && tree.counts(&node.name))
        .filter(|node| tree.parents.get(&node.name).cloned().flatten().as_deref() == Some(manager))
        .map(|node| node.name.clone())
        .collect();
    reports.sort();
    reports
}

/// Live children `agentctl tree` hangs under `manager`, in name
/// order (#3129): the counted reports beside every unmanaged,
/// stale-token, and other-registry lane the root fallback puts
/// there. Only the designated coordinator can hold the second kind,
/// because no other manager gains a child without a resolved edge.
fn live_tree_children(nodes: &[ControlNode], tree: &EffectiveTree, manager: &str) -> Vec<String> {
    let mut children: Vec<String> = nodes
        .iter()
        .filter(|node| node.live() && node.name != manager)
        .filter(|node| tree.parents.get(&node.name).cloned().flatten().as_deref() == Some(manager))
        .map(|node| node.name.clone())
        .collect();
    children.sort();
    children
}

/// Whether `edge` is stranded on `from` (#3129): it names that
/// coordinator and this registry, yet no readable record here
/// answers to its token, so an earlier generation of that name is
/// what it meant. The nodes are the readable records only, which is
/// why a repair apply refuses while any record stands unreadable:
/// that record might be the very manager that answers to the token,
/// former tokens included. An unowned lane, another registry's
/// edge, an edge naming anyone else, and a token some readable
/// record still answers to — the lane itself included — are not
/// stranded, and no repair claims them.
fn stranded_edge(nodes: &[ControlNode], registry: &str, edge: &Edge, from: &str) -> bool {
    edge.agent == from
        && Path::new(&edge.registry) == Path::new(registry)
        && resolve(nodes, Path::new(registry), edge).is_none()
}

/// The stranded reports of `from` in `snapshot`, in name order,
/// every readable lifecycle included and `target` itself excluded
/// (#3129): a stopped lane revived later should not bring a stale
/// edge back with it, any more than a live one should keep it.
fn stranded_reports(snapshot: &Snapshot, from: &str, target: &str) -> Vec<String> {
    let nodes = snapshot.nodes();
    let mut names: Vec<String> = nodes
        .iter()
        .filter(|node| node.name != target && node.parked.is_none())
        .filter(|node| {
            node.managed_by
                .as_ref()
                .is_some_and(|edge| stranded_edge(&nodes, &snapshot.registry, edge, from))
        })
        .map(|node| node.name.clone())
        .collect();
    names.sort();
    names
}

/// `reports` plus the agent a start or adopt itself adds (#3103): the
/// subject counts once against its effective manager, edge or no edge,
/// so no-edges is not a bypass while existing unowned lanes are free.
fn with_subject(mut reports: Vec<String>, subject: &str) -> Vec<String> {
    if !reports.iter().any(|name| name == subject) {
        reports.push(subject.to_owned());
        reports.sort();
    }
    reports
}

/// Whether walking raw parents from `agent` repeats a name: the
/// strict cycle rule `manage` already applied, a pre-existing cycle
/// above the proposed manager included.
pub(super) fn raw_cycle(tree: &EffectiveTree, agent: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut current = Some(agent.to_owned());
    while let Some(name) = current {
        if !seen.insert(name.clone()) {
            return true;
        }
        current = tree.raw.get(&name).cloned().flatten();
    }
    false
}

/// Whether rewiring `names` to `target` would leave the target in a
/// raw cycle (#3129 review), judged on the simulated graph the
/// strict checks in `--takes-reports` and `delegate` judge. That
/// covers the shapes a replacement really meets — a nested lane
/// promoted over its own sub-coordinator, a coordinator whose
/// recorded manager is a stranded lane — and a cycle already
/// standing above the target, which would refuse the printed split
/// just the same. An empty plan still answers for a standing cycle,
/// because a repeat whose first run moved every lane and failed
/// only the coordinator's own write must still be able to finish.
fn rewire_leaves_cycle(
    snapshot: &Snapshot,
    names: &[String],
    target: &str,
    target_token: &str,
) -> bool {
    let changes: BTreeMap<String, Option<Edge>> = names
        .iter()
        .map(|name| {
            (
                name.clone(),
                Some(assigned_edge(&snapshot.registry, target, target_token)),
            )
        })
        .collect();
    let (_, tree) = snapshot.simulate(&changes, None);
    raw_cycle(&tree, target)
}

/// The subset a split command names, and whether one sub-coordinator
/// start can take it (#3129). A `--takes-reports` start adds the
/// sub-coordinator to the manager it relieves, so taking `k` of `n`
/// counted reports leaves `n - k + 1` and `k`, with `k` at least two;
/// the count wanted here also leaves `room` slots when one start can,
/// because guidance that only returns a full manager to exactly the
/// cap sends the refused start back to the same refusal. When no `k`
/// fits — the manager and a sub-coordinator together exceed two caps,
/// or the cap cannot hold two — the subset is what an existing live
/// sub-coordinator with room could take first, from `pool` where the
/// manager has any and from `fallback` (a delegate's incoming lanes)
/// where it has none.
///
/// `total` and `pool` stay apart, because they answer different
/// questions. The arithmetic reads every counted report, an overdue
/// park included, while the names may only come from lanes a delegate
/// or a takes-reports start would actually accept. Counting the pool
/// as the total would claim a subset fits a span it can't relieve,
/// and naming the total would print parked or departing lanes those
/// writers refuse by name.
fn split_subset(
    total: usize,
    pool: &[String],
    fallback: &[String],
    cap: usize,
    room: usize,
) -> (Vec<String>, bool) {
    let least = 2.max((total + 1).saturating_sub(cap));
    let most = cap.min(pool.len());
    if total > 0 && least <= most {
        let wanted = 2.max((total + 1 + room).saturating_sub(cap));
        return (pool[..wanted.min(most)].to_vec(), true);
    }
    let names = if pool.is_empty() { fallback } else { pool };
    (names[..cap.min(names.len())].to_vec(), false)
}

/// The attempted `--takes-reports` subset corrected to the nearest
/// count that fits both managers (#3129), keeping the caller's own
/// names first, or `None` where no subset fits. Only lanes the start
/// would accept may join the caller's names, so an overdue park in
/// the counted span never rides into the corrected command.
fn fitted_takes(
    names: &[String],
    total: usize,
    pool: &[String],
    cap: usize,
) -> Option<Vec<String>> {
    let least = 2.max((total + 1).saturating_sub(cap));
    let most = cap.min(pool.len());
    (least <= most).then(|| {
        let mut subset = names.to_vec();
        subset.extend(pool.iter().filter(|name| !names.contains(name)).cloned());
        subset.truncate(names.len().clamp(least, most));
        subset.sort();
        subset
    })
}

/// Lanes a delegate or a takes-reports start accepts as subjects:
/// neither parked nor departing nor journal-pinned, which both
/// writers refuse by name. A name no node answers to isn't one
/// either, since guidance can't prove what it is.
fn movable(view: TreeContext<'_>, names: &[String], journals: &BTreeSet<String>) -> Vec<String> {
    names
        .iter()
        .filter(|name| !journals.contains(*name))
        .filter(|name| {
            view.node(name)
                .is_some_and(|node| node.parked.is_none() && !node.departing)
        })
        .cloned()
        .collect()
}

/// The first manager one simulated change would push over the cap,
/// judged over the whole tree rather than the destination alone.
/// One change moves lanes an edge-only picture wouldn't: clearing or
/// delegating half of a granted cycle makes the other half's
/// authorized edge real, so that manager gains a report no
/// destination check ever sees. Only an increase refuses, because a
/// span the roll-up already left over the cap warns rather than
/// refusing every later move that doesn't grow it. `preferred` is
/// judged first so a refusal names the destination when the
/// destination is the one that grew, and `forgiven` names the
/// reports an org pin merely made counted for each manager, which
/// that move warns about instead.
pub(super) fn increased_over_cap(
    before: (&[ControlNode], &EffectiveTree),
    after: (&[ControlNode], &EffectiveTree),
    cap: usize,
    preferred: Option<&str>,
    forgiven: &BTreeMap<String, BTreeSet<String>>,
) -> Option<(String, Vec<String>, Vec<String>)> {
    let mut managers: Vec<String> = after.0.iter().map(|n| n.name.clone()).collect();
    managers.sort();
    if let Some(preferred) = preferred.filter(|name| managers.iter().any(|m| m == name)) {
        managers.retain(|name| name != preferred);
        managers.insert(0, preferred.to_owned());
    }
    managers.into_iter().find_map(|manager| {
        let was = live_reports(before.0, before.1, &manager);
        let mut now = live_reports(after.0, after.1, &manager);
        if let Some(pinned) = forgiven.get(&manager) {
            now.retain(|name| !pinned.contains(name));
        }
        (now.len() > cap && now.len() > was.len()).then_some((manager, was, now))
    })
}

pub(super) fn assigned_edge(registry: &str, agent: &str, token: &str) -> Edge {
    Edge {
        unknown: Default::default(),
        agent: agent.to_owned(),
        registry: registry.to_owned(),
        token: token.to_owned(),
        proof: PROOF_ASSIGNED.to_owned(),
    }
}

/// `a, b`, or `none` for an empty set, for refusal text.
pub(super) fn names_text(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

/// `error` carrying `text` instead of its own message, its typed
/// class kept: a pending or possibly-submitted brief keeps its exit
/// code and receipt details, and a client error its kind.
fn error_with_text(error: AgentError, text: String) -> AgentError {
    match error {
        AgentError::Client(client) => AgentError::Client(match client.kind() {
            AdapterErrorKind::Unavailable => AdapterError::unavailable(text),
            AdapterErrorKind::ExpectationFailed => AdapterError::expectation_failed(text),
            AdapterErrorKind::RecipientChanged => AdapterError::recipient_changed(text),
            AdapterErrorKind::NotStaged => AdapterError::not_staged(text),
            AdapterErrorKind::ProbableMisroute => AdapterError::probable_misroute(text),
            AdapterErrorKind::MisrouteRecovered => AdapterError::misroute_recovered(text),
            AdapterErrorKind::Cancelled => AdapterError::cancelled(text),
            AdapterErrorKind::ExecutableMissing => AdapterError::executable_missing(text),
        }),
        AgentError::Delivery(_) => fail(text),
        AgentError::UnknownAgent(_) => AgentError::UnknownAgent(text),
        AgentError::Refused(_) => refused(text),
        AgentError::Pending(mut message) => {
            message.message = text;
            AgentError::Pending(message)
        }
        AgentError::PossiblySubmitted(mut message) => {
            message.message = text;
            AgentError::PossiblySubmitted(message)
        }
        AgentError::Cancelled(mut message) => {
            message.message = text;
            AgentError::Cancelled(message)
        }
        AgentError::Unknown(mut message) => {
            message.message = text;
            AgentError::Unknown(message)
        }
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    pub(super) fn direct_snapshot(&self) -> Result<Snapshot> {
        let departures = self.clean_departures()?;
        let now = unix_seconds();
        let names = registered_names_at(&self.registry)?;
        let mut records = Vec::new();
        let mut unreadable = Vec::new();
        for name in &names {
            match read_record_at(&self.registry, name) {
                Ok(record) => records.push(record),
                Err(_) => unreadable.push(name.clone()),
            }
        }
        if !unreadable.is_empty() {
            // A name that vanished during the scan (a concurrent stop
            // or rename) is not corrupt.
            let still = registered_names_at(&self.registry).unwrap_or_default();
            unreadable.retain(|name| still.contains(name));
        }
        let designation_exists = fs::symlink_metadata(self.registry.join(DESIGNATION_FILE)).is_ok();
        let (designated, designation_unresolved) =
            match designated_record_from(&self.registry, &records) {
                Ok(Some((_, Some(record)))) => (Some(record.name), false),
                Ok(Some((_, None))) => (None, true),
                Ok(None) => (None, false),
                // A damaged designation warns and designates nobody
                // here, rather than becoming a new hard outage for
                // start; `tree` still errors on it.
                Err(_) => (None, designation_exists),
            };
        Ok(Snapshot {
            records,
            unreadable,
            designated,
            designation_unresolved,
            registry: self.registry_text(),
            departures,
            now,
        })
    }

    /// The cap and the warnings every verdict carries: an unusable
    /// setting, unreadable records, and an unresolved designation.
    pub(super) fn cap_and_warnings(
        &self,
        snapshot: &Snapshot,
        snapshot_when_off: bool,
    ) -> (Option<usize>, Vec<String>) {
        let (cap, setting) = crate::profiles::direct_report_cap(&self.registry);
        let mut warnings: Vec<String> = setting.into_iter().collect();
        // Cap off: a plain start, manage, or adopt says nothing about
        // the snapshot; delegate and --takes-reports still name a
        // corrupt record or unresolved designation, because the tree
        // they move lanes in is judged without it.
        if cap.is_none() && !snapshot_when_off {
            return (cap, warnings);
        }
        if !snapshot.unreadable.is_empty() {
            warnings.push(format!(
                "direct reports: unreadable records count for nobody and were not guessed: {}",
                snapshot.unreadable.join(", ")
            ));
        }
        if snapshot.designation_unresolved {
            warnings.push(
                "direct reports: the designated coordinator does not resolve to a readable \
                 record, so free-floating agents have no root to count under"
                    .to_owned(),
            );
        }
        (cap, warnings)
    }

    fn settings_path(&self) -> String {
        self.registry
            .join(crate::profiles::SETTINGS_FILE)
            .display()
            .to_string()
    }

    pub(super) fn park_command(&self, names: &[String]) -> String {
        let mut words = vec!["park"];
        words.extend(names.iter().map(String::as_str));
        words.extend([
            "--reason",
            "finished; awaiting retirement",
            "--review-in",
            "2",
        ]);
        self.agentctl_command(&words)
    }

    pub(super) fn grant_command(&self, name: &str) -> String {
        self.agentctl_command(&["manager", "grant", name, "--brief-file", "BRIEF_FILE"])
    }

    pub(super) fn unpark_command(&self, name: &str) -> String {
        self.agentctl_command(&["unpark", name])
    }

    /// `verb` in the caller's own voice when this process may park
    /// and unpark, and attributed to the coordinator or the owner
    /// when it may not. Both commands share that one authorization,
    /// so their guidance shares this too.
    pub(super) fn park_verb(&self, designated: Option<&str>, verb: &str) -> String {
        if self.caller_may_park(designated) {
            verb.to_owned()
        } else {
            format!("have the coordinator or the owner {verb}")
        }
    }

    /// The refusal for a destination that isn't a real manager,
    /// naming the two things the caller probably meant.
    pub(super) fn no_role_refusal(
        &self,
        what: &str,
        manager: &str,
        why: Option<&str>,
        view: TreeContext<'_>,
        tree: &EffectiveTree,
    ) -> AgentError {
        let state = why.map(|why| format!(" ({why})")).unwrap_or_default();
        refused(format!(
            "{what} refused: {manager:?} holds no manager role{state}, so an edge to it \
             would be unclassified and roll up; {} '{}' if it really \
             manages a span, or {} finished lanes with '{}' instead",
            self.grant_verb(view, tree, manager, "grant the role with"),
            self.grant_command(manager),
            self.park_verb(view.designated, "park"),
            self.park_command(&["NAME".to_owned()]),
        ))
    }

    /// Refuse a parked, finished, or departing tree subject or
    /// destination by name, printing the remedy that fits.
    pub(super) fn refuse_unavailable(
        &self,
        what: &str,
        node: &ControlNode,
        designated: Option<&str>,
    ) -> Result<()> {
        if node.parked.is_some() {
            return Err(refused(format!(
                "{what} refused: {:?} is parked; {} it first with '{}'",
                node.name,
                self.park_verb(designated, "unpark"),
                self.unpark_command(&node.name)
            )));
        }
        if node.departing {
            return Err(refused(format!(
                "{what} refused: {:?} is departing, so no edge may land on it and it can't move",
                node.name
            )));
        }
        if node.finished_for(designated) {
            return Err(refused(format!(
                "{what} refused: {:?} is finished (lifecycle {:?}{}), and a finished worker \
                 never holds reports; send it real work first if it should manage again, or \
                 {} finished lanes with '{}'",
                node.name,
                node.lifecycle,
                node.finished
                    .as_ref()
                    .map(|f| format!(", {} stamp", f.kind))
                    .unwrap_or_default(),
                self.park_verb(designated, "park"),
                self.park_command(&["NAME".to_owned()])
            )));
        }
        Ok(())
    }

    pub(super) fn refuse_parked_subject(&self, what: &str, node: &ControlNode) -> Result<()> {
        if node.parked.is_some() {
            let designated = self.designated_coordinator().ok().flatten();
            return Err(refused(format!(
                "{what} refused: {:?} is parked; {} it first with '{}'",
                node.name,
                self.park_verb(designated.as_deref(), "unpark"),
                self.unpark_command(&node.name)
            )));
        }
        if node.departing {
            return Err(refused(format!(
                "{what} refused: {:?} is departing, so it can't move",
                node.name
            )));
        }
        Ok(())
    }

    /// A destination an assigned edge can authorize: the coordinator
    /// or a current grant holder who holds reports at all.
    pub(super) fn require_real_manager(
        &self,
        what: &str,
        nodes: &[ControlNode],
        registry: &str,
        designated: Option<&str>,
        manager: &ControlNode,
    ) -> Result<()> {
        self.refuse_unavailable(what, manager, designated)?;
        // The tree is built only on a refusal, where the grant
        // remedy needs it to judge the caller's standing; the
        // accepting path pays nothing for guidance it won't print.
        let refusal = |why| {
            let tree = effective_tree(nodes, Path::new(registry), designated);
            self.no_role_refusal(
                what,
                &manager.name,
                why,
                TreeContext::new(nodes, registry, designated),
                &tree,
            )
        };
        if let Some(why) = manager.holds_nothing(designated) {
            return Err(refusal(Some(why)));
        }
        if Some(manager.name.as_str()) != designated
            && current_grant(nodes, Path::new(registry), manager).is_none()
        {
            return Err(refusal(None));
        }
        Ok(())
    }

    /// The split a warning or refusal prints (#3129): the
    /// sub-coordinator start that takes a fitted counted subset in one
    /// command, beside delegating that subset to one that already
    /// exists. The start names its manager explicitly, so it works
    /// from any caller and past a profile that records no edges; the
    /// launch choices only the operator can make stay placeholders,
    /// because agentctl invents no profile. Where no single start can
    /// fit both managers it says so instead of printing one the cap
    /// would refuse again. Widening an existing lane rides beside the
    /// split, because related work whose context already matches a
    /// lane needs no new span at all; only Muse and Codex have an
    /// agentctl `ultra` level, so no Claude Code ultracode switch is
    /// printed while #2924 is open.
    ///
    /// The nodes decide what may be named, because counted isn't
    /// movable. An overdue park and a departing lane both count, and
    /// delegate and `--takes-reports` refuse both by name, so a span
    /// of overdue parks gets the re-park that relieves it rather than
    /// a subset that supposedly fits. A creation-only manager full
    /// of helpers gets no `--managed-by` start either, since an
    /// explicit destination must be the coordinator or a grant
    /// holder, and parking names who may actually do it: the parked
    /// set is the coordinator's list, so a caller who isn't the
    /// coordinator or the owner is told to ask rather than handed a
    /// command `park` would refuse it, whoever holds the span.
    pub(super) fn split_guidance(
        &self,
        view: TreeContext<'_>,
        manager: &str,
        counted: &[String],
        fallback: &[String],
        cap: usize,
        room: usize,
    ) -> String {
        let node = |name: &String| view.node(name);
        // Guidance is infallible, so an unreadable journal pins
        // every name here rather than printing a subset or a park
        // command a writer would refuse for a reason nobody can see.
        let journals = self
            .pending_journal_names()
            .unwrap_or_else(|_| counted.iter().chain(fallback).cloned().collect());
        let journalled: Vec<String> = counted
            .iter()
            .filter(|name| journals.contains(*name))
            .cloned()
            .collect();
        let departing: Vec<String> = counted
            .iter()
            .filter(|name| !journals.contains(*name) && node(name).is_some_and(|n| n.departing))
            .cloned()
            .collect();
        let overdue: Vec<String> = counted
            .iter()
            .filter(|name| {
                !journals.contains(*name)
                    && node(name).is_some_and(|n| !n.departing && n.parked.is_some())
            })
            .cloned()
            .collect();
        let finished: Vec<String> = movable(view, counted, &journals)
            .into_iter()
            .filter(|name| node(name).is_some_and(|n| n.finished_for(view.designated)))
            .collect();
        let active: Vec<String> = movable(view, counted, &journals)
            .into_iter()
            .filter(|name| !finished.contains(name))
            .collect();
        // Only the coordinator or the owner parks, so this keys on
        // the proved caller and never on whose span is being
        // relieved. The old span-shaped test handed a plain worker
        // reading about the coordinator's span a command `park`
        // refuses it, while the coordinator reading about a
        // sub-manager was told to ask itself.
        let park_who = self.park_verb(view.designated, "park");
        let mut first_steps: Vec<String> = Vec::new();
        if !overdue.is_empty() {
            first_steps.push(format!(
                "{park_who} the overdue parked lanes again ({}) with '{}', or retire \
                 them, because an overdue park counts until somebody looks at it and no \
                 delegate or split start may take a parked lane",
                overdue.join(", "),
                self.park_command(&overdue)
            ));
        }
        if !finished.is_empty() {
            first_steps.push(format!(
                "{park_who} finished reports first ({}) with '{}' or retire them \
                 ('{}'), because finished work needs no sub-coordinator",
                finished.join(", "),
                self.park_command(&finished),
                self.agentctl_command(&["stop", &finished[0]])
            ));
        }
        if first_steps.is_empty() {
            first_steps.push(format!(
                "{park_who} finished reports first ('{}', swapping in the finished \
                 names) or retire them, because finished work needs no sub-coordinator",
                self.park_command(&["NAME".to_owned()])
            ));
        }
        if !departing.is_empty() {
            first_steps.push(format!(
                "{} {} departing and can't move or park until the departure settles",
                departing.join(", "),
                if departing.len() == 1 { "is" } else { "are" }
            ));
        }
        if !journalled.is_empty() {
            // The conditional remedy every journal refusal
            // carries, worded for a list: a superseded copy has
            // no completion, so that sentence alone would
            // leave the operator waiting for an event that won't
            // come, and guidance never asks the loser judgement
            // that could say which of these journals is one.
            first_steps.push(format!(
                "{} {} a pending revive, rename, or restart journal and can't move or \
                 park until completion rejudges the carried record; for each such \
                 journal, {CONDITIONAL_RETIREMENT_REMEDY}",
                journalled.join(", "),
                if journalled.len() == 1 {
                    "carries"
                } else {
                    "carry"
                }
            ));
        }
        if counted.len() > cap.saturating_mul(2) {
            first_steps.push(
                "this span sits far past the cap, so several moves or parks will be needed"
                    .to_owned(),
            );
        }
        let fallback_active: Vec<String> = if counted.is_empty() {
            movable(view, fallback, &journals)
                .into_iter()
                .filter(|name| !node(name).is_some_and(|n| n.finished_for(view.designated)))
                .collect()
        } else {
            Vec::new()
        };
        let (subset, fits) = split_subset(counted.len(), &active, &fallback_active, cap, room);
        if subset.is_empty() {
            return format!(
                "{}; no counted report can move yet, so no delegate or split start is \
                 printed here",
                first_steps.join("; ")
            );
        }
        let park_first = format!(
            "{}; if live work still fills the span, ",
            first_steps.join("; ")
        );
        let delegate = self.delegate_command("SUB", &subset, Path::new("BRIEF_FILE"));
        let split = if fits && view.real_manager(manager) {
            let takes = subset.join(",");
            let start = self.agentctl_command(&[
                "start",
                "SUB",
                "--cwd",
                "DIR",
                "--profile",
                "PROFILE",
                "--managed-by",
                manager,
                "--file",
                "BRIEF_FILE",
                "--takes-reports",
                &takes,
            ]);
            format!(
                "create a sub-coordinator that takes a subset in one start ('{start}', \
                 choosing SUB, DIR, an existing PROFILE and a nonempty BRIEF_FILE), or \
                 delegate that subset to an existing live sub-coordinator with room \
                 ('{delegate}'); the names are a counted subset that fits, so swap in one \
                 area's reports at the same count"
            )
        } else if fits
            && view.node(manager).is_some_and(|n| {
                matches!(
                    n.holds_nothing(view.designated),
                    Some("departing" | "parked" | "finished")
                )
            })
        {
            // Parked, departing, or finished (terminal included): a grant would
            // refuse this target, the designated coordinator included,
            // so guidance mustn't print one.
            format!(
                "delegate that subset to an existing live sub-coordinator with room \
                 ('{delegate}'); the names are a counted subset that fits, but no \
                 sub-coordinator start can name {manager:?} with --managed-by and it \
                 can't take a grant while it's {}, so settle that first",
                view.node(manager)
                    .and_then(|n| n.holds_nothing(view.designated))
                    .unwrap_or("unavailable")
            )
        } else if fits {
            // The arithmetic fits and the start still wouldn't run:
            // this manager holds helpers only by creation, and an
            // explicit destination must be real.
            format!(
                "delegate that subset to an existing live sub-coordinator with room \
                 ('{delegate}'); the names are a counted subset that fits, but no \
                 sub-coordinator start can name {manager:?} with --managed-by while it \
                 holds these lanes only by creation, so {} '{}' if it \
                 should manage a span of its own",
                self.grant_verb(
                    view,
                    &effective_tree(view.nodes, Path::new(view.registry), view.designated),
                    manager,
                    "grant it first with",
                ),
                self.grant_command(manager)
            )
        } else {
            format!(
                "no single sub-coordinator start can leave both managers inside \
                 direct_report_cap {cap}, so delegate a subset to an existing live \
                 sub-coordinator with room ('{delegate}') first"
            )
        };
        format!(
            "{park_first}{split}; or widen an existing lane (LANE) where its context matches, rather \
             than adding load to this span, with ('{}') for a Muse or Codex lane (Claude Code \
             has no agentctl ultra or ultracode switch yet, and the change is recorded, not \
             forced mid-turn), then ('{}') bundling the related work and telling it to use \
             its own internal subagents or dynamic workflows and report one summary",
            self.agentctl_command(&["set-effort", "LANE", "ultra"]),
            self.agentctl_command(&["send", "LANE", "--file", "LANE_BRIEF_FILE"]),
        )
    }

    /// The warning at six or more (#3015), carrying the same fitted
    /// split the refusal prints (#3129), so the split can be arranged
    /// before the cap forces one. `counted` excludes a subject that
    /// counted only for its own check, because an unowned lane cannot
    /// be taken.
    pub(super) fn span_warning(
        &self,
        view: TreeContext<'_>,
        manager: &str,
        counted: &[String],
        after: usize,
        cap: Option<usize>,
    ) -> Option<String> {
        let cap = cap?;
        (after >= crate::profiles::DIRECT_REPORT_WARNING_AT).then(|| {
            format!(
                "direct reports: manager {manager:?} now has {after} effective direct \
                 reports (direct_report_cap {cap}); plan a sub-coordinator split before \
                 the cap forces one: {}",
                self.split_guidance(view, manager, counted, counted, cap, 1)
            )
        })
    }

    /// `agentctl --registry REGISTRY coordinator repair-reports`,
    /// with `--from NAME` where the stranded name is not the
    /// designated coordinator's own and `--apply` for the repair
    /// itself (#3129).
    fn repair_reports_command(&self, from: Option<&str>, apply: bool) -> String {
        let mut words = vec!["coordinator", "repair-reports"];
        if let Some(from) = from {
            words.extend(["--from", from]);
        }
        if apply {
            words.push("--apply");
        }
        self.agentctl_command(&words)
    }

    /// The warning for a tree materially wider than the counted
    /// span (#3129), judged on the simulated or saved tree a success
    /// leaves: at least three live tree children the cap does not
    /// count, named whole, because a coordinator whose counted span
    /// reads zero under seven running lanes has no other signal that
    /// the cap is blind to them. It never refuses and never counts
    /// them — unowned and other-team lanes stay free (#3103) — and a
    /// refusal does not carry it, because that change did not happen
    /// and its simulated tree is not the one standing. Where some of
    /// the lanes are stranded on the designated coordinator's name,
    /// the warning names that set with its audit and repair commands.
    fn tree_span_warning(
        &self,
        snapshot: &Snapshot,
        nodes: &[ControlNode],
        tree: &EffectiveTree,
        manager: &str,
        counted: &[String],
        cap: Option<usize>,
    ) -> Option<String> {
        self.tree_span_warning_from(snapshot, nodes, tree, manager, counted, cap, None)
    }

    /// [`Self::tree_span_warning`] for a repair report (#3129
    /// review): `repair_from` is the name that report is about, so a
    /// `--from OLD` document warns about OLD's stranded set with
    /// OLD's audit and repair commands, never about another set
    /// standing in the same uncounted tree.
    #[allow(clippy::too_many_arguments)]
    fn tree_span_warning_from(
        &self,
        snapshot: &Snapshot,
        nodes: &[ControlNode],
        tree: &EffectiveTree,
        manager: &str,
        counted: &[String],
        cap: Option<usize>,
        repair_from: Option<&str>,
    ) -> Option<String> {
        self.tree_span_warning_for(
            snapshot.designated.as_deref(),
            &snapshot.registry,
            nodes,
            tree,
            manager,
            counted,
            cap,
            repair_from,
        )
    }

    /// [`Self::tree_span_warning`] over a tree some other planner
    /// simulated: `designated` is the coordinator that tree
    /// designates, never the one it started from, because the
    /// repair commands only mean anything for that root. An org
    /// move (#3135) plans from its own complete snapshot and may
    /// move the designation inside the same move, so it cannot hand
    /// this warning a cap snapshot taken beforehand.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tree_span_warning_for(
        &self,
        designated: Option<&str>,
        registry: &str,
        nodes: &[ControlNode],
        tree: &EffectiveTree,
        manager: &str,
        counted: &[String],
        cap: Option<usize>,
        repair_from: Option<&str>,
    ) -> Option<String> {
        cap?;
        let children = live_tree_children(nodes, tree, manager);
        let uncounted: Vec<String> = children
            .iter()
            .filter(|name| !counted.contains(name))
            .cloned()
            .collect();
        if uncounted.len() < crate::profiles::DIRECT_REPORT_TREE_WARNING_EXCESS {
            return None;
        }
        let mut text = format!(
            "direct reports: manager {manager:?} has {} live tree children, but the cap \
             counts only {} direct reports; {} lanes hang there in the tree \
             without counting ({}), because free-floating, stale-token, other-registry and unexpired-parked \
             lanes count for nobody and the cap will not refuse for them. Record a \
             manager for lanes this team owns ('{}')",
            children.len(),
            counted.len(),
            uncounted.len(),
            uncounted.join(", "),
            self.agentctl_command(&["manage", "NAME", "--by", "MANAGER"]),
        );
        if designated == Some(manager) {
            let from = repair_from.unwrap_or(manager);
            let stranded: Vec<String> = uncounted
                .iter()
                .filter(|name| {
                    nodes
                        .iter()
                        .find(|node| &node.name == *name)
                        .and_then(|node| node.managed_by.as_ref())
                        .is_some_and(|edge| stranded_edge(nodes, registry, edge, from))
                })
                .cloned()
                .collect();
            if !stranded.is_empty() {
                let count = stranded.len();
                let verb = if count == 1 { "names" } else { "name" };
                let whose = if from == manager {
                    "this coordinator".to_owned()
                } else {
                    format!("{from:?}")
                };
                let explicit = (from != manager).then_some(from);
                text.push_str(&format!(
                    "; {count} of them {verb} {whose} and this registry with a \
                     stale token ({}), and '{}' audits that stranded set without \
                     writing, while '{}' rewires it to the designated coordinator",
                    stranded.join(", "),
                    self.repair_reports_command(explicit, false),
                    self.repair_reports_command(explicit, true),
                ));
            }
        }
        Some(text)
    }

    /// A cap refusal naming manager, counts, cap, setting, reports,
    /// and the split and retire commands with names filled in. It
    /// claims no lane is finished or idle: a record alone does not
    /// prove that.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn cap_refusal(
        &self,
        view: TreeContext<'_>,
        action: &str,
        subject: &str,
        manager: &str,
        before: &[String],
        after_count: usize,
        after: &[String],
        cap: usize,
        warnings: &[String],
    ) -> AgentError {
        let example: Vec<String> = if before.is_empty() {
            after.to_vec()
        } else {
            before.to_vec()
        };
        let first = example
            .first()
            .cloned()
            .unwrap_or_else(|| "NAME".to_owned());
        // The split leaves room for what was refused, not merely a
        // manager back at exactly the cap.
        let room = after_count.saturating_sub(before.len()).max(1);
        let guidance = self.split_guidance(view, manager, before, after, cap, room);
        let settings = self.settings_path();
        let mut text = format!(
            "direct-report cap refused {action}: manager {manager:?} has {} effective direct \
             reports ({}); {subject} would make {after_count}, over direct_report_cap {cap} in \
             {settings}. Split the span: {guidance}. Retire a report that is no longer \
             needed ('{}', or another name above), or deliberately change \
             direct_report_cap in {settings}",
            before.len(),
            names_text(before),
            self.agentctl_command(&["stop", &first]),
        );
        for warning in warnings {
            text.push_str(&format!("; {warning}"));
        }
        refused(text)
    }

    pub(super) fn direct_reports_lock(&self) -> Result<agent_queue::fsio::HeldLock> {
        agent::create_private_directory(&self.registry, "agent registry", true, true)?;
        let path = self.registry.join(DIRECT_REPORTS_LOCK);
        let file = agent::open_private_lock(&path, "direct-report lock")?;
        agent_queue::fsio::lock_exclusive_blocking(file, &path, "direct-report lock")
            .map_err(|error| fail(error.to_string()))
    }

    /// Name the reports the next start takes (#3015), set by the CLI
    /// beside the explicit manager and consumed by that one start.
    pub fn set_start_takes_reports(&self, names: Vec<String>, brief_file: PathBuf, sender: Sender) {
        let mut start = self.start_edges.lock().expect("start edges lock poisoned");
        start.takes = Some(TakesRequest {
            names,
            brief_file,
            sender,
        });
        start.takes_checked = None;
    }

    /// The direct-report warnings the last start produced, taken once.
    pub fn take_direct_report_warnings(&self) -> Vec<String> {
        std::mem::take(
            &mut self
                .start_edges
                .lock()
                .expect("start edges lock poisoned")
                .direct_warnings,
        )
    }

    /// Prepare this start's edges once and run the early, unlocked cap
    /// preflight, before any slot query, settings render, pane,
    /// record, or brief. An existing name is a no-op here, so the
    /// already-registered error stands.
    pub(super) fn direct_report_preflight(
        &self,
        agent_name: &str,
        record_edges: bool,
        brief: Option<&str>,
    ) -> Result<()> {
        // An existing loose registry is tightened exactly as the
        // lifecycle lock would tighten it, so the snapshot below does
        // not refuse a registry the start itself would have repaired.
        // An absent one is left absent: the lock creates it.
        if fs::symlink_metadata(&self.registry).is_ok() {
            agent::create_private_directory(&self.registry, "agent registry", true, true)?;
        }
        let (explicit, edges_off) = {
            let mut start = self.start_edges.lock().expect("start edges lock poisoned");
            (start.explicit.clone(), std::mem::take(&mut start.edges_off))
        };
        let ancestry = (record_edges || explicit.is_some())
            .then(|| self.caller_edge())
            .flatten();
        {
            let mut start = self.start_edges.lock().expect("start edges lock poisoned");
            start.prepared = Some(PreparedCreation {
                unowned: (!record_edges && explicit.is_none() && edges_off == EdgesOff::Deliberate)
                    .then(|| unowned_marker(unix_seconds(), self.unowned_proof(), "no-edges")),
                explicit,
                ancestry,
                record_edges,
                departing_caller: false,
            });
            start.direct_warnings = Vec::new();
            start.takes_checked = None;
            start.created_token = None;
        }
        if self.start_name_exists(agent_name) {
            return Ok(());
        }
        let warnings = self.check_direct_report_start(agent_name, brief)?;
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .direct_warnings = warnings;
        Ok(())
    }

    fn start_name_exists(&self, agent_name: &str) -> bool {
        match self.directory(agent_name) {
            Ok(directory) => fs::symlink_metadata(&directory).is_ok(),
            // A layout conflict or the like: the creation path's own
            // error stands, not a cap verdict.
            Err(_) => true,
        }
    }

    /// The authoritative cap check under the leaf lock, after the
    /// lifecycle (and identity, where held) locks and the
    /// existing-name check, before the directory or record. The
    /// caller drops the lock after the first record save.
    pub(super) fn direct_report_authoritative(
        &self,
        agent_name: &str,
        record_edges: bool,
        brief: Option<&str>,
    ) -> Result<(agent_queue::fsio::HeldLock, PreparedCreation)> {
        if self
            .start_edges
            .lock()
            .expect("start edges lock poisoned")
            .prepared
            .is_none()
        {
            self.direct_report_preflight(agent_name, record_edges, brief)?;
        }
        let lock = self.direct_reports_lock()?;
        let warnings = self.check_direct_report_start(agent_name, brief)?;
        let mut start = self.start_edges.lock().expect("start edges lock poisoned");
        start.direct_warnings = warnings;
        let prepared = start
            .prepared
            .clone()
            .expect("prepared by the preflight above");
        Ok((lock, prepared))
    }

    /// The `managed_by` edge the prepared start will record, for a
    /// path that composes its first prompt before the record exists
    /// (the cloud start's orientation, owner 358).
    pub(super) fn prepared_manager_edge(&self) -> Option<Edge> {
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .prepared
            .as_ref()
            .and_then(PreparedCreation::managed)
    }

    /// Apply the prepared edges to a new record, exactly as
    /// `creation_edges` wrote them, warning included. This is the one
    /// creation seam every capped start reaches, so the created
    /// record's token is recorded here first, edges or none.
    pub(super) fn apply_prepared_edges(
        &self,
        record: &mut AgentRecord,
        prepared: &PreparedCreation,
    ) {
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .created_token = Some(record.token.clone());
        if !prepared.record_edges && prepared.explicit.is_none() {
            record.set_unowned(prepared.unowned.as_ref());
            return;
        }
        record.set_edge(CREATED_BY, prepared.ancestry.as_ref());
        record.set_edge(MANAGED_BY, prepared.managed().as_ref());
        record.set_unowned(prepared.unowned.as_ref());
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .warning = start_edge_warning(
            &record.name,
            prepared.ancestry.as_ref(),
            prepared.explicit.as_ref(),
        );
    }

    /// Canonical names through `load` (aliases resolved, corrupt or
    /// renaming records refused), duplicates refused by name.
    pub(super) fn canonical_reports(&self, names: &[String], what: &str) -> Result<Vec<String>> {
        let mut canonical = Vec::new();
        for name in names {
            let record = self
                .load(name)
                .map_err(|error| refused(format!("{what} refused: {error}")))?;
            if canonical.contains(&record.name) {
                return Err(refused(format!(
                    "{what} refused: agent {:?} is named more than once",
                    record.name
                )));
            }
            canonical.push(record.name);
        }
        canonical.sort();
        Ok(canonical)
    }

    /// Judge one start, plain or `--takes-reports`, on the simulated
    /// whole graph. Plain: strict, the effective manager after the
    /// create stays inside the cap. Takes: at least two counted live
    /// reports of the provisional effective manager, both managers
    /// strictly inside the cap after the move.
    fn check_direct_report_start(
        &self,
        agent_name: &str,
        brief: Option<&str>,
    ) -> Result<Vec<String>> {
        let (mut prepared, takes) = {
            let start = self.start_edges.lock().expect("start edges lock poisoned");
            (
                start.prepared.clone().expect("prepared by preflight"),
                start.takes.clone(),
            )
        };
        let snapshot = self.direct_snapshot()?;
        let (cap, mut warnings) = self.cap_and_warnings(&snapshot, takes.is_some());
        let nodes = snapshot.nodes();
        if let Some(explicit) = &prepared.explicit {
            if resolve(&nodes, Path::new(&snapshot.registry), explicit).is_none() {
                let mut text = format!(
                    "direct-report cap refused start of {agent_name:?}: the explicit manager \
                     {:?} no longer resolves to a record of this registry (its token is \
                     stale), so the start is refused rather than counted at the root",
                    explicit.agent
                );
                for warning in &warnings {
                    text.push_str(&format!("; {warning}"));
                }
                return Err(refused(text));
            }
        }
        // Role checks live here, in the locked snapshot on the
        // authoritative pass, never where the CLI read the manager
        // before the locks. Every role writer holds the cap leaf, so
        // a decline either landed before it or waits behind it.
        let what_start = format!("start of {agent_name:?}");
        if let Some(explicit) = &prepared.explicit {
            let manager = resolve(&nodes, Path::new(&snapshot.registry), explicit)
                .expect("explicit manager resolved above")
                .clone();
            self.require_real_manager(
                &what_start,
                &nodes,
                &snapshot.registry,
                snapshot.designated.as_deref(),
                &manager,
            )?;
        }
        if let Some(ancestry) = &prepared.ancestry {
            let Some(caller) = resolve(&nodes, Path::new(&snapshot.registry), ancestry).cloned()
            else {
                return Err(refused(format!(
                    "{what_start} refused: the proved caller {:?} no longer resolves to a \
                     record of this registry, so no stale edge was recorded; repeat the command",
                    ancestry.agent
                )));
            };
            let ancestry_manages = prepared.explicit.is_none() && prepared.record_edges;
            if ancestry_manages && caller.departing {
                // `created_by` stays as provenance, `managed_by`
                // doesn't land, and the unowned marker does.
                prepared.departing_caller = true;
                prepared.unowned = Some(unowned_marker(
                    snapshot.now,
                    json!({"kind": "departure"}),
                    "departing-caller",
                ));
                warnings.push(format!(
                    "direct reports: caller {:?} is departing, so {agent_name:?} records it \
                     only as creator and counts as deliberately unowned at the coordinator",
                    caller.name
                ));
            } else if ancestry_manages {
                if caller.finished_for(snapshot.designated.as_deref()) {
                    self.refuse_unavailable(&what_start, &caller, snapshot.designated.as_deref())?;
                }
                match caller.holds_nothing(snapshot.designated.as_deref()) {
                    Some(why) => warnings.push(format!(
                        "direct reports: caller {:?} is {why}, so the creation edge to \
                         {agent_name:?} authorizes nothing and the helper counts against \
                         whoever the role-effective walk reaches",
                        caller.name
                    )),
                    None => warnings.push(format!(
                        "direct reports: {:?} created {agent_name:?}, so it owns that helper \
                         and will take its notices; the creation edge grants no authority \
                         over anyone else",
                        caller.name
                    )),
                }
            }
            self.start_edges
                .lock()
                .expect("start edges lock poisoned")
                .prepared = Some(prepared.clone());
        }
        // A provisional generation no edge names, live, with the same
        // managed_by the record will carry. A stale caller edge is
        // recorded but resolves to nobody, so the tree hangs the new
        // agent at the root; no edges counts at the root too.
        let mut token = format!("direct-report-provisional-{}", std::process::id());
        while nodes
            .iter()
            .any(|node| node.token == token || node.former_tokens.contains(&token))
        {
            token.push('-');
        }
        let provisional = ControlNode {
            name: agent_name.to_owned(),
            token: token.clone(),
            former_tokens: Vec::new(),
            managed_by: prepared.managed(),
            managed_by_malformed: false,
            created_by: (prepared.record_edges || prepared.explicit.is_some())
                .then(|| prepared.ancestry.clone())
                .flatten(),
            lifecycle: "running".to_owned(),
            manager_role: None,
            parked: None,
            unowned: prepared.unowned.clone(),
            finished: None,
            departing: false,
            standing: false,
            now: snapshot.now,
            reachable: true,
        };
        let (plain_nodes, plain_tree) =
            snapshot.simulate(&BTreeMap::new(), Some(provisional.clone()));
        let manager = plain_tree.parents.get(agent_name).cloned().flatten();
        let Some(takes) = takes else {
            let Some(manager) = manager else {
                return Ok(warnings);
            };
            let current = snapshot.tree(&nodes);
            let before = live_reports(&nodes, &current, &manager);
            let counted = live_reports(&plain_nodes, &plain_tree, &manager);
            let after = with_subject(counted.clone(), agent_name);
            if let Some(cap) = cap {
                if after.len() > cap {
                    return Err(self.cap_refusal(
                        snapshot.context(&plain_nodes),
                        &format!("start of {agent_name:?}"),
                        "this start",
                        &manager,
                        &before,
                        after.len(),
                        &after,
                        cap,
                        &warnings,
                    ));
                }
            }
            if let Some(cap) = cap {
                if let Some((grown, was, now)) = increased_over_cap(
                    (&nodes, &current),
                    (&plain_nodes, &plain_tree),
                    cap,
                    Some(&manager),
                    &BTreeMap::new(),
                ) {
                    return Err(self.cap_refusal(
                        snapshot.context(&plain_nodes),
                        &format!("start of {agent_name:?}"),
                        "this start",
                        &grown,
                        &was,
                        now.len(),
                        &now,
                        cap,
                        &warnings,
                    ));
                }
            }
            warnings.extend(self.span_warning(
                snapshot.context(&plain_nodes),
                &manager,
                &counted,
                after.len(),
                cap,
            ));
            warnings.extend(self.tree_span_warning(
                &snapshot,
                &plain_nodes,
                &plain_tree,
                &manager,
                &counted,
                cap,
            ));
            return Ok(warnings);
        };
        // --takes-reports.
        let what = format!("start of {agent_name:?} --takes-reports");
        if brief.is_none_or(|brief| brief.trim().is_empty()) {
            return Err(refused(format!(
                "{what} refused: --takes-reports requires a nonempty --file brief, whose \
                 content identifies the roster message and whose path the finishing \
                 delegate command names"
            )));
        }
        let names = self.canonical_reports(&takes.names, &what)?;
        if names.len() < 2 {
            return Err(refused(format!(
                "{what} refused: --takes-reports requires at least two effective direct \
                 reports, so the flag cannot take one lane and add a layer; got {} ({})",
                names.len(),
                names_text(&names)
            )));
        }
        let Some(source) = manager else {
            return Err(refused(format!(
                "{what} refused: the new agent has no effective manager (no proved or \
                 explicit manager and no designated coordinator), so it has no reports to take"
            )));
        };
        // Named reports refuse whole when a journal pins one, in
        // the preflight as well as under the locks. Starting the
        // new lane first and only then meeting the pin in the
        // post-launch delegate would strand a live lane on a move
        // this check could have refused before anything launched.
        let journals = self.pending_journal_names()?;
        for name in &names {
            let record = snapshot.record(name).ok_or_else(|| {
                refused(format!(
                    "{what} refused: agent {name:?} has no readable record"
                ))
            })?;
            if Some(name.as_str()) == snapshot.designated.as_deref() {
                return Err(refused(format!(
                    "{what} refused: {name:?} is the designated coordinator, the root, and \
                     cannot be delegated"
                )));
            }
            if name == agent_name {
                return Err(refused(format!(
                    "{what} refused: {name:?} is the agent being started"
                )));
            }
            if let Some(node) = nodes.iter().find(|n| &n.name == name) {
                self.refuse_parked_subject(&what, node)?;
            }
            if journals.contains(name) {
                return Err(RecordPin::Journal.refusal(&what, name));
            }
            let parent = plain_tree.parents.get(name).cloned().flatten();
            if !matches!(record.lifecycle.as_str(), "running" | "starting")
                || parent.as_deref() != Some(source.as_str())
                || !plain_tree.counts(name)
            {
                return Err(refused(format!(
                    "{what} refused: {name:?} is not a counted live effective direct report \
                     of {source:?} (lifecycle {:?}, effective parent {}); nothing was started",
                    record.lifecycle,
                    parent.as_deref().unwrap_or("none")
                )));
            }
        }
        // The new lane is always granted post-launch, so the grant
        // is in the simulated target before the cap judges it. This
        // standing check is advisory; `delegate_core` after the
        // launch is authoritative, since a decline can land between.
        let Some(root) = snapshot.designated.clone() else {
            return Err(refused(format!(
                "{what} refused: no designated coordinator resolves, and a manager grant \
                 records the root it was made under; designate one first"
            )));
        };
        let actor = self.coordination_actor(&what, &snapshot.records, None)?;
        self.require_source_standing(
            &what,
            &actor,
            TreeContext::new(&nodes, &snapshot.registry, Some(&root)),
            &snapshot.tree(&nodes),
            &source,
        )?;
        let mut provisional = provisional;
        provisional.manager_role = Some(self.new_manager_grant(
            &actor,
            &snapshot.records,
            &root,
            &snapshot.registry,
            brief,
        )?);
        let changes: BTreeMap<String, Option<Edge>> = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    Some(assigned_edge(&snapshot.registry, agent_name, &token)),
                )
            })
            .collect();
        let (after_nodes, after_tree) = snapshot.simulate(&changes, Some(provisional));
        for name in &names {
            if raw_cycle(&after_tree, name) {
                return Err(refused(format!(
                    "{what} refused: moving {name:?} under {agent_name:?} would make a cycle"
                )));
            }
        }
        let current = snapshot.tree(&nodes);
        let source_before = live_reports(&nodes, &current, &source);
        let source_counted = live_reports(&after_nodes, &after_tree, &source);
        let source_after = with_subject(source_counted.clone(), agent_name);
        let target_after = live_reports(&after_nodes, &after_tree, agent_name);
        if let Some(cap) = cap {
            if source_after.len() > cap || target_after.len() > cap {
                let first = source_before
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "NAME".to_owned());
                // The attempted subset corrected to the nearest count
                // that fits (#3129); where none fits, the source's
                // reports plus the new agent exceed two caps and a
                // different subset cannot help.
                let pool = movable(snapshot.context(&nodes), &source_before, &journals);
                let fitted = fitted_takes(&names, source_before.len(), &pool, cap);
                let subset = fitted
                    .clone()
                    .unwrap_or_else(|| split_subset(source_before.len(), &pool, &pool, cap, 1).0);
                let advice = match &fitted {
                    None => "no single start can satisfy both managers, so delegate to \
                             an existing agent first or retire reports before starting one"
                        .to_owned(),
                    Some(subset) => {
                        let direction = if source_after.len() <= cap {
                            "take fewer reports"
                        } else if target_after.len() <= cap {
                            "take more reports"
                        } else {
                            "choose a subset that leaves both managers inside the cap"
                        };
                        format!(
                            "{direction} (a subset that fits is --takes-reports {} on the \
                             same start command)",
                            subset.join(",")
                        )
                    }
                };
                let mut text = format!(
                    "direct-report cap refused {what}: manager {source:?} has {} effective \
                     direct reports ({}); after the move it would have {} ({}) and \
                     {agent_name:?} would have {} ({}), and both must stay inside \
                     direct_report_cap {cap} in {}; {advice}, retire a report that is no \
                     longer needed ('{}', or another name above), delegate a subset to an \
                     existing live sub-coordinator with room ('{}'), or deliberately \
                     change direct_report_cap in {}",
                    source_before.len(),
                    names_text(&source_before),
                    source_after.len(),
                    names_text(&source_after),
                    target_after.len(),
                    names_text(&target_after),
                    self.settings_path(),
                    self.agentctl_command(&["stop", &first]),
                    self.delegate_command("SUB", &subset, Path::new("BRIEF_FILE")),
                    self.settings_path(),
                );
                for warning in &warnings {
                    text.push_str(&format!("; {warning}"));
                }
                return Err(refused(text));
            }
        }
        if let Some(cap) = cap {
            // The source and the new lane passed above, with the new
            // lane counted for its own check. Every other manager
            // still answers, because moving reports can make an
            // edge elsewhere real.
            if let Some((grown, was, now)) = increased_over_cap(
                (&nodes, &current),
                (&after_nodes, &after_tree),
                cap,
                Some(&source),
                &BTreeMap::new(),
            ) {
                // `with_subject` may count the new lane where the
                // tree doesn't, so the source itself can only appear
                // here when it truly grew past the cap, which the
                // check above already refused.
                return Err(self.cap_refusal(
                    snapshot.context(&after_nodes),
                    &what,
                    "this start",
                    &grown,
                    &was,
                    now.len(),
                    &now,
                    cap,
                    &warnings,
                ));
            }
        }
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .takes_checked = Some(TakesChecked {
            source: source.clone(),
            names: names.clone(),
            tokens: names
                .iter()
                .filter_map(|name| {
                    snapshot
                        .record(name)
                        .map(|record| (name.clone(), record.token.clone()))
                })
                .collect(),
        });
        warnings.extend(self.span_warning(
            snapshot.context(&after_nodes),
            &source,
            &source_counted,
            source_after.len(),
            cap,
        ));
        warnings.extend(self.tree_span_warning(
            &snapshot,
            &after_nodes,
            &after_tree,
            &source,
            &source_counted,
            cap,
        ));
        warnings.extend(self.span_warning(
            snapshot.context(&after_nodes),
            agent_name,
            &target_after,
            target_after.len(),
            cap,
        ));
        warnings.extend(self.tree_span_warning(
            &snapshot,
            &after_nodes,
            &after_tree,
            agent_name,
            &target_after,
            cap,
        ));
        Ok(warnings)
    }

    /// Adopt warns only (#3015): the warnings for the record as saved,
    /// an over-cap manager included even below the span warning.
    pub(super) fn adopt_direct_report_warnings(&self, record: &AgentRecord) -> Vec<String> {
        let Ok(snapshot) = self.direct_snapshot() else {
            return Vec::new();
        };
        let (cap, mut warnings) = self.cap_and_warnings(&snapshot, false);
        let nodes = snapshot.nodes();
        let tree = snapshot.tree(&nodes);
        if tree.notes.get(&record.name).copied() == Some("unclassified") {
            let recorded = tree
                .raw
                .get(&record.name)
                .cloned()
                .flatten()
                .unwrap_or_default();
            warnings.push(format!(
                "direct reports: the adopt edge to {recorded:?} is unclassified, because \
                 {recorded:?} holds no manager role and adopt creates nothing; {:?} rolls up \
                 to {:?}. {} '{}' if {recorded:?} really manages it, or {} \
                 finished lanes with '{}'",
                record.name,
                tree.parent(&record.name).unwrap_or("nobody"),
                self.grant_verb(
                    snapshot.context(&nodes),
                    &tree,
                    &recorded,
                    "Grant the role with"
                ),
                self.grant_command(&recorded),
                self.park_verb(snapshot.designated.as_deref(), "park"),
                self.park_command(std::slice::from_ref(&record.name))
            ));
        }
        if let Some(manager) = tree.parents.get(&record.name).cloned().flatten() {
            let counted = live_reports(&nodes, &tree, &manager);
            let after = with_subject(counted.clone(), &record.name).len();
            match cap {
                Some(cap) if after > cap => warnings.push(format!(
                    "direct reports: adopt leaves manager {manager:?} with {after} effective \
                     direct reports, over direct_report_cap {cap}; split the span now: {}",
                    self.split_guidance(
                        snapshot.context(&nodes),
                        &manager,
                        &counted,
                        &counted,
                        cap,
                        1
                    )
                )),
                _ => warnings.extend(self.span_warning(
                    snapshot.context(&nodes),
                    &manager,
                    &counted,
                    after,
                    cap,
                )),
            }
            warnings
                .extend(self.tree_span_warning(&snapshot, &nodes, &tree, &manager, &counted, cap));
        }
        warnings
    }

    /// The warnings for a root just designated (#3015), recomputed
    /// after `--as-coordinator` because the designation is what hangs
    /// every free-floating agent under it, and carried by every
    /// `coordinator set` (#3129): its own span, over the cap included
    /// even below the span warning, and a tree materially wider than
    /// that span.
    pub(crate) fn designated_direct_report_warnings(&self, agent_name: &str) -> Vec<String> {
        let Ok(snapshot) = self.direct_snapshot() else {
            return Vec::new();
        };
        self.designated_warnings_snapshot(&snapshot, agent_name)
    }

    /// [`Self::designated_direct_report_warnings`] over a snapshot
    /// already read, so a repair judges the tree its locks hold.
    fn designated_warnings_snapshot(&self, snapshot: &Snapshot, agent_name: &str) -> Vec<String> {
        self.designated_warnings_from(snapshot, agent_name, None)
    }

    /// [`Self::designated_warnings_snapshot`] for a repair report
    /// about `repair_from`, whose tree warning names that name's set.
    fn designated_warnings_from(
        &self,
        snapshot: &Snapshot,
        agent_name: &str,
        repair_from: Option<&str>,
    ) -> Vec<String> {
        let (cap, mut warnings) = self.cap_and_warnings(snapshot, false);
        let nodes = snapshot.nodes();
        let tree = snapshot.tree(&nodes);
        let counted = live_reports(&nodes, &tree, agent_name);
        let after = counted.len();
        match cap {
            Some(cap) if after > cap => warnings.push(format!(
                "direct reports: manager {agent_name:?} now has {after} effective direct \
                 reports, over direct_report_cap {cap}; split the span now: {}",
                self.split_guidance(
                    snapshot.context(&nodes),
                    agent_name,
                    &counted,
                    &counted,
                    cap,
                    1
                )
            )),
            _ => warnings.extend(self.span_warning(
                snapshot.context(&nodes),
                agent_name,
                &counted,
                after,
                cap,
            )),
        }
        warnings.extend(self.tree_span_warning_from(
            snapshot,
            &nodes,
            &tree,
            agent_name,
            &counted,
            cap,
            repair_from,
        ));
        warnings
    }

    /// Split `candidates` into the reports a rewire may move and
    /// the ones a journal or a departure pins. Departure comes from
    /// the snapshot's own nodes and the journals are read beside
    /// it, in every planning round, so the locked round judges the
    /// pins that actually stand under the locks. An unreadable
    /// journal refuses the whole rewire, since nobody can say which
    /// record it pins.
    fn rewire_plan(&self, snapshot: &Snapshot, candidates: Vec<String>) -> Result<RewirePlan> {
        let journals = self.pending_journal_names()?;
        let nodes = snapshot.nodes();
        let mut plan = RewirePlan::default();
        for name in candidates {
            let departing = nodes
                .iter()
                .find(|node| node.name == name)
                .is_some_and(|node| node.departing);
            match RecordPin::of(&name, departing, &journals) {
                Some(pin) => {
                    plan.warnings.push(pin.skipped_warning(&name));
                    plan.skipped.push(name);
                }
                None => plan.names.push(name),
            }
        }
        Ok(plan)
    }

    /// Rewire the reports `plan` names in a snapshot to `target`,
    /// under the locks the module documentation states and with them
    /// still held on return (#3129). The caller holds the chat-binding
    /// and designation locks already, in that order — the one global
    /// order, binding before designation before sorted lifecycle locks
    /// before the cap leaf, so a tree move that also takes designation
    /// cannot deadlock against a set (#3135 review). This function
    /// locks neither itself. The chat-binding lock stands from the
    /// first plan,
    /// so a rename cannot move a lane between planning and its lock;
    /// a start still can, because the cap lock is a leaf taken after
    /// the lane locks, so a lane set that changed while those locks
    /// were taken drops them and plans again rather than locking a
    /// new name out of sorted order. Eight rounds bound that loop: a
    /// registry changing faster than its locks can be taken is named,
    /// with nothing written, instead of waited out.
    ///
    /// The target generation is proved again in the locked snapshot,
    /// so a replacement that won a lock wait receives no reports, and
    /// `plan` itself may refuse a snapshot — a repair does, while a
    /// record stands unreadable — in the locked round as well as the
    /// first, so a record that turned corrupt during a lock wait
    /// still stops the writes. Where the proposed edges would leave
    /// the target in a raw cycle, its own manager edge clears first,
    /// under the same locks and never by refusing: refusing would
    /// strand a team on a coordinator it cannot replace, and leaving
    /// the cycle would make the strict checks refuse the split the
    /// warnings print. An acyclic target keeps its edge. Edges are
    /// written in name order with proof `assigned`, as `manage --by`
    /// writes them, and `created_by` never changes. A record that
    /// cannot be written is named and the rest still move, the
    /// coordinator's own clearing write included, because repeating
    /// either command finishes what is left. A report a journal or
    /// a departure pins isn't written at all and rides in the
    /// result's skipped names with a warning, as `plan_rehome`
    /// leaves one; the target itself refuses the whole command
    /// when it's pinned, judged again under its lock. The cap never refuses
    /// here: a replacement or a repair that leaves the root over it
    /// warns, as an adopt does, rather than stranding a team on a
    /// coordinator it cannot replace.
    fn rewire_reports(
        &self,
        target: &str,
        target_token: &str,
        what: &str,
        mut plan: impl FnMut(&Snapshot) -> Result<RewirePlan>,
    ) -> Result<ReportRewire> {
        for _ in 0..8 {
            let snapshot = self.direct_snapshot()?;
            let planned = plan(&snapshot)?;
            let names = planned.names.clone();
            // The target locks with its lanes, as a delegate's target
            // does, so it cannot stop or be replaced under the writes.
            // Exact names only, as an org write locks (#3135): the
            // snapshot read records, never old names, and a live
            // alias beside a live record would make the resolving
            // lock take the alias target's flock for that record and
            // then wait on itself when the sorted set reached the
            // target.
            let mut lock_names = names.clone();
            lock_names.push(target.to_owned());
            lock_names.sort();
            lock_names.dedup();
            let mut lanes = Vec::new();
            for lane in &lock_names {
                lanes.push(self.lock_exact(lane)?);
            }
            let cap = self.direct_reports_lock()?;
            let snapshot = self.direct_snapshot()?;
            if snapshot
                .record(target)
                .is_none_or(|record| record.token != target_token)
            {
                return Err(fail(format!(
                    "{what} stopped: coordinator {target:?} was replaced or stopped while \
                     its reports were being locked, so no edge was written; repeat the command"
                )));
            }
            if plan(&snapshot)? != planned {
                drop(cap);
                drop(lanes);
                continue;
            }
            // The target is the command's own subject, so a pin on
            // it refuses whole rather than skipping. Its cycle-
            // clearing write and, for a set, the stamp clear beside
            // the designation would both rewrite bytes another
            // route pinned, and designating it anyway would leave
            // the team on a generation completion may replace.
            // This recheck runs under the target's lifecycle lock,
            // because a departure or a journal can land during the
            // wait for that lock.
            if let Some(record) = snapshot.record(target) {
                let journals = self.pending_journal_names()?;
                if let Some(pin) = RecordPin::of(
                    target,
                    snapshot.departures.names_current_token(&record.token),
                    &journals,
                ) {
                    return Err(pin.refusal(what, target));
                }
            }
            let edge = assigned_edge(&snapshot.registry, target, target_token);
            let mut rewired = Vec::new();
            let mut failed = Vec::new();
            let mut coordinator_edge_cleared = false;
            if rewire_leaves_cycle(&snapshot, &names, target, target_token) {
                let write = match snapshot.record(target) {
                    Some(record) => {
                        let mut record = record.clone();
                        record.set_edge(MANAGED_BY, None);
                        self.save(&record)
                    }
                    None => Err(fail("the record is no longer readable")),
                };
                match write {
                    Ok(()) => coordinator_edge_cleared = true,
                    Err(error) => failed.push(json!({"name": target, "error": error.to_string()})),
                }
            }
            for lane in &names {
                let write = match snapshot.record(lane) {
                    Some(record) => {
                        let mut record = record.clone();
                        record.set_edge(MANAGED_BY, Some(&edge));
                        record.set_unowned(None);
                        self.save(&record)
                    }
                    None => Err(fail("the record is no longer readable")),
                };
                match write {
                    Ok(()) => rewired.push(lane.clone()),
                    Err(error) => failed.push(json!({"name": lane, "error": error.to_string()})),
                }
            }
            return Ok(ReportRewire {
                snapshot,
                rewired,
                coordinator_edge_cleared,
                skipped: planned.skipped,
                warnings: planned.warnings,
                failed,
                _lanes: lanes,
                _cap: cap,
            });
        }
        Err(fail(format!(
            "{what} stopped: the coordinator's reports kept changing while their locks were \
             being taken, so no edge was written; repeat the command"
        )))
    }

    /// Every token the generation `previous` designated answers to
    /// (#3129): its readable record's current and former tokens, else
    /// the archived records that answer to the designation — health
    /// turnover stops the old coordinator first, and a coordinator
    /// revived after its designation leaves lanes carrying either
    /// token — else the designated token alone. An unreadable or
    /// loose archive entry proves nothing and is skipped, as the
    /// designated generation's process lookup skips it.
    fn coordinator_generation_tokens(
        &self,
        snapshot: &Snapshot,
        previous: &Designation,
    ) -> BTreeSet<String> {
        let mut tokens = BTreeSet::from([previous.token.clone()]);
        let current = snapshot
            .records
            .iter()
            .find(|record| record.name == previous.name && record.answers_to(&previous.token))
            .or_else(|| {
                snapshot
                    .records
                    .iter()
                    .find(|record| record.answers_to(&previous.token))
            });
        if let Some(record) = current {
            tokens.insert(record.token.clone());
            tokens.extend(record.former_tokens());
            return tokens;
        }
        let Ok(entries) = fs::read_dir(self.registry.join("archive")) else {
            return tokens;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path().join("agent.json"))
            .collect();
        paths.sort();
        for path in paths {
            let Ok(document) = agent::read_private_json(&path) else {
                continue;
            };
            let archived = match nested::decode(&document, &path) {
                Some(Ok(record)) => Some(record),
                Some(Err(_)) => None,
                None => serde_json::from_value::<AgentRecord>(document).ok(),
            };
            if let Some(record) = archived
                .filter(|record| !record.token.is_empty() && record.answers_to(&previous.token))
            {
                tokens.insert(record.token.clone());
                tokens.extend(record.former_tokens());
            }
        }
        tokens
    }

    /// Rewire a replaced coordinator's reports to `record`, before
    /// `coordinator_set` writes the designation and with the rewire
    /// locks still held for that write (#3129). `None` where nobody
    /// was designated or the record is the generation already
    /// designated, a rename or revive included, because its edges
    /// resolve as they stand.
    ///
    /// A report is a readable record, the new root excluded, whose
    /// `managed_by` names this registry and a token the old
    /// generation answers to, or whose departure marker names that
    /// generation while no edge stands. The second shape is health
    /// turnover's: its stop un-owned the span before a replacement
    /// existed, and the marker kept the token so this set — or a
    /// retry after a failed start — can still prove whose team it
    /// was. The token is the proof either way, so a lane from
    /// before a revive or a rename moves with the rest, and every
    /// lifecycle moves, a stopped lane included, rather than a revive
    /// bringing the stale edge back. Nothing else does: a lane
    /// un-owned any other way, another registry's lane, a lane
    /// stranded on some other name, a sub-coordinator's own
    /// reports, and the old coordinator
    /// itself keep the edges they have, because a shared registry
    /// never charges one coordinator for another team's lanes
    /// (#3103). The old coordinator is excluded by its generation,
    /// not its name, so a self-referential edge stays and a name
    /// reused since is still a lane like any other. An unreadable
    /// record does not refuse this path, because the token set comes
    /// from the designation itself rather than from a token nobody
    /// readable answers to. A write failure refuses the set before
    /// the designation moves, naming who moved and who did not, so
    /// repeating the same command still knows the old generation and
    /// finishes the rest. A report a journal or a departure pins
    /// stays as it stands and gets a named warning instead of an
    /// edge: turnover's stop already skipped a crash-ready revive
    /// journal, and the replacement's set mustn't be the route that
    /// changes the bytes that journal pins by digest, or takes a
    /// record from another standing operation or a stop. The new
    /// coordinator itself refuses whole when it's pinned.
    pub(super) fn rewire_coordinator_reports(
        &self,
        previous: Option<&Designation>,
        record: &AgentRecord,
        mut prove_target: impl FnMut() -> Result<()>,
    ) -> Result<Option<ReportRewire>> {
        let Some(previous) = previous.filter(|previous| !record.answers_to(&previous.token)) else {
            return Ok(None);
        };
        let previous = previous.clone();
        let target = record.name.clone();
        let rewire =
            self.rewire_reports(&target, &record.token, "coordinator set", |snapshot| {
                prove_target()?;
                let tokens = self.coordinator_generation_tokens(snapshot, &previous);
                let old: BTreeSet<&str> = snapshot
                    .records
                    .iter()
                    .filter(|record| record.answers_to(&previous.token))
                    .map(|record| record.name.as_str())
                    .collect();
                let mut names: Vec<String> = snapshot
                    .nodes()
                    .iter()
                    .filter(|node| {
                        node.name != target
                            && node.parked.is_none()
                            && !old.contains(node.name.as_str())
                    })
                    .filter(|node| {
                        node.managed_by.as_ref().is_some_and(|edge| {
                            Path::new(&edge.registry) == Path::new(&snapshot.registry)
                                && tokens.contains(&edge.token)
                        }) || (node.managed_by.is_none()
                            && !node.managed_by_malformed
                            && node
                                .unowned
                                .as_ref()
                                .and_then(|marker| marker.departure_token())
                                .is_some_and(|token| tokens.contains(token)))
                    })
                    .map(|node| node.name.clone())
                    .collect();
                names.sort();
                self.rewire_plan(snapshot, names)
            })?;
        if !rewire.failed.is_empty() {
            let failed: Vec<String> = rewire
                .failed
                .iter()
                .map(|row| {
                    format!(
                        "{} ({})",
                        row["name"].as_str().unwrap_or("?"),
                        row["error"].as_str().unwrap_or("?")
                    )
                })
                .collect();
            let cleared = if rewire.coordinator_edge_cleared {
                format!(
                    ", and cleared {target:?}'s own manager edge, which would have closed a cycle"
                )
            } else {
                String::new()
            };
            return Err(fail(format!(
                "coordinator set stopped before the designation moved: rewired {}{cleared}, \
                 could not write {}; the old coordinator is still designated, so repeating \
                 the command finishes the rest",
                names_text(&rewire.rewired),
                failed.join(", ")
            )));
        }
        Ok(Some(rewire))
    }

    /// `agentctl coordinator repair-reports` (#3129): audit the
    /// reports an earlier coordinator replacement stranded, and with
    /// `apply` rewire them to the designated coordinator. The audit
    /// is the default, as `coordinator prune-index` previews, and it
    /// takes no lock and writes nothing, lock files included.
    ///
    /// A stranded report names `from` — the designated coordinator's
    /// own name, unless `--from OLD` names the coordinator a
    /// different-name handover left behind — and this registry, with
    /// a token no readable record here answers to
    /// ([`stranded_edge`]). The name and the registry are the whole
    /// proof, not a designation history, so lanes that reported to an
    /// earlier ordinary agent of that name are in the set and the
    /// audit is where the operator judges them. An unowned lane,
    /// another registry's lane, and a lane whose token still resolves
    /// are named in the counts where the tree hangs them at the root,
    /// but no repair claims them, so a shared registry stays safe to
    /// repair (#3103). `--from` is the literal name the edges were
    /// written with, never an alias lookup, and it need not be
    /// registered any more; the report's warning is about that name's
    /// set, not another one. The audit stays useful beside a corrupt
    /// record, but `apply` refuses while one stands unreadable,
    /// because it might answer to a token the audit calls stranded.
    /// Every readable lifecycle moves, the coordinator's own edge
    /// clears where the repair would close a cycle, `created_by`
    /// never changes, the cap refuses nothing, and a record that
    /// cannot be written is named in `failed` while the rest still
    /// move, so repeating the command finishes what is left. A
    /// stranded lane a journal or a departure pins stays in the
    /// stranded rows but out of `would_rewire` and `rewired`, named
    /// in `skipped` with a warning, because its bytes belong to the
    /// route that pinned them; a pinned coordinator refuses the
    /// apply whole, and the audit says so rather than promising a
    /// repair that won't run. One JSON
    /// document either way, with the exact repair command for this
    /// registry in it and no free text out of a record: a proof
    /// outside the two an edge can carry prints as `unknown`.
    pub fn coordinator_repair_reports(&self, from: Option<&str>, apply: bool) -> Result<Value> {
        if let Some(from) = from {
            name(from).map_err(|error| {
                refused(format!(
                    "coordinator repair-reports refused: --from {from:?} is not an agent \
                     name ({error})"
                ))
            })?;
        }
        // The designated coordinator, its generation, and the name
        // the stranded edges must carry, from one snapshot.
        let target_of = |snapshot: &Snapshot| -> Result<(String, String, String)> {
            let Some(target) = snapshot.designated.clone() else {
                return Err(refused(
                    "coordinator repair-reports refused: no designated coordinator resolves \
                     to a readable record of this registry, so stranded reports have nobody \
                     to answer to; designate one with `agentctl coordinator set NAME` first",
                ));
            };
            let token = snapshot
                .record(&target)
                .map(|record| record.token.clone())
                .ok_or_else(|| {
                    refused(
                        "coordinator repair-reports refused: the designated coordinator has \
                         no readable record",
                    )
                })?;
            Ok((target.clone(), token, from.unwrap_or(&target).to_owned()))
        };
        let document = |before: &Snapshot,
                        target: &str,
                        token: &str,
                        from_name: &str,
                        stranded: &[String],
                        moved: &[String],
                        skipped: &[String],
                        pin_warnings: &[String],
                        failed: &[Value],
                        cleared: Option<bool>,
                        after_snapshot: Option<&Snapshot>|
         -> Value {
            let nodes = before.nodes();
            let tree = before.tree(&nodes);
            let counted = live_reports(&nodes, &tree, target);
            let children = live_tree_children(&nodes, &tree, target);
            let uncounted: Vec<String> = children
                .iter()
                .filter(|lane| !counted.contains(lane))
                .cloned()
                .collect();
            // An audit simulates its repair, the coordinator's own
            // cycle-clearing edge included; an apply reports the tree
            // its writes actually left, failed lanes included.
            let would_clear = rewire_leaves_cycle(before, moved, target, token);
            let (counted_after, tree_after, mut warnings) = match after_snapshot {
                Some(after) => {
                    let after_nodes = after.nodes();
                    let after_tree = after.tree(&after_nodes);
                    (
                        live_reports(&after_nodes, &after_tree, target).len(),
                        live_tree_children(&after_nodes, &after_tree, target).len(),
                        self.designated_warnings_from(after, target, Some(from_name)),
                    )
                }
                None => {
                    let mut changes: BTreeMap<String, Option<Edge>> = moved
                        .iter()
                        .map(|lane| {
                            (
                                lane.clone(),
                                Some(assigned_edge(&before.registry, target, token)),
                            )
                        })
                        .collect();
                    if would_clear {
                        changes.insert(target.to_owned(), None);
                    }
                    let (after_nodes, after_tree) = before.simulate(&changes, None);
                    (
                        live_reports(&after_nodes, &after_tree, target).len(),
                        live_tree_children(&after_nodes, &after_tree, target).len(),
                        self.designated_warnings_from(before, target, Some(from_name)),
                    )
                }
            };
            // The pins lead, since they explain why a stranded row
            // isn't in the moved set beside it.
            warnings.splice(0..0, pin_warnings.iter().cloned());
            let rows: Vec<Value> = stranded
                .iter()
                .filter_map(|lane| before.record(lane))
                .map(|record| {
                    let edge = record.edge(MANAGED_BY);
                    json!({
                        "name": record.name,
                        "lifecycle": record.lifecycle,
                        "edge_agent": edge.as_ref().map(|edge| edge.agent.clone()),
                        "edge_token": edge.as_ref().map(|edge| token_marker(&edge.token)),
                        // The decode accepts any string, so the report
                        // bounds it: a hand-edited record cannot put
                        // free text in this output (#3129 review).
                        "proof": edge.as_ref().map(|edge| match edge.proof.as_str() {
                            PROOF_ANCESTRY => PROOF_ANCESTRY,
                            PROOF_ASSIGNED => PROOF_ASSIGNED,
                            _ => "unknown",
                        }),
                    })
                })
                .collect();
            let explicit = (from_name != target).then_some(from_name);
            let mut report = json!({
                "schema": "agentctl-coordinator-repair-reports/v1",
                "registry": before.registry,
                "apply": apply,
                "coordinator": {"name": target, "token": token},
                "from": from_name,
                "stranded": rows,
                "skipped": skipped,
                "failed": failed,
                "unreadable": before.unreadable,
                "counted_reports": counted,
                "uncounted_tree_children": uncounted,
                "counts": {
                    "counted_before": counted.len(),
                    "counted_after": counted_after,
                    "tree_children_before": children.len(),
                    "tree_children_after": tree_after,
                },
                "warnings": warnings,
                "repair_command": self.repair_reports_command(explicit, true),
            });
            report[if apply { "rewired" } else { "would_rewire" }] = json!(moved);
            if apply {
                report["coordinator_edge_cleared"] = json!(cleared.unwrap_or(false));
            } else {
                report["would_clear_coordinator_edge"] = json!(would_clear);
            }
            report
        };
        if !apply {
            let snapshot = self.direct_snapshot()?;
            let (target, token, from_name) = target_of(&snapshot)?;
            let stranded = stranded_reports(&snapshot, &from_name, &target);
            let planned = self.rewire_plan(&snapshot, stranded.clone())?;
            let journals = self.pending_journal_names()?;
            let target_pin = RecordPin::of(
                &target,
                snapshot.departures.names_current_token(&token),
                &journals,
            );
            let (moved, skipped, pin_warnings) = match target_pin {
                Some(pin) => {
                    // Only the journal half earns the conditional
                    // remedy, since a departure really does settle.
                    // A superseded copy on the coordinator has no
                    // route that settles, and this dry repair is
                    // exactly where an operator looks first, so
                    // the warning can't stop at telling them to
                    // wait for it.
                    let (why, next) = match pin {
                        RecordPin::Journal => (
                            "carries a pending revive, rename, or restart journal",
                            format!(
                                "finish that journal's route first; \
                                 {CONDITIONAL_RETIREMENT_REMEDY}; then audit again"
                            ),
                        ),
                        RecordPin::Departure => (
                            "is departing",
                            "let that route settle, then audit again".to_owned(),
                        ),
                    };
                    let mut warnings = vec![format!(
                        "direct reports: the designated coordinator {target:?} {why}, so \
                         --apply would refuse whole and nothing here would move; {next}"
                    )];
                    warnings.extend(planned.warnings);
                    (Vec::new(), stranded.clone(), warnings)
                }
                None => (planned.names, planned.skipped, planned.warnings),
            };
            return Ok(document(
                &snapshot,
                &target,
                &token,
                &from_name,
                &stranded,
                &moved,
                &skipped,
                &pin_warnings,
                &[],
                None,
                None,
            ));
        }
        // Binding before designation, the one global order (#3135
        // review): a tree move holding binding and waiting for
        // designation can then never meet a repair holding the other.
        let _chat_binding = chat_binding_lock(&self.registry)?;
        let _designation = self.designation_lock()?;
        let snapshot = self.direct_snapshot()?;
        let (target, token, from_name) = target_of(&snapshot)?;
        let rewire =
            self.rewire_reports(&target, &token, "coordinator repair-reports", |snapshot| {
                // The audit can only say no readable record answers
                // to a stale token (#3129 review), and claiming the
                // set anyway would guess about a corrupt record, as
                // `every_record_at` refuses to elsewhere. The plan
                // refuses in every round, the locked one included.
                if !snapshot.unreadable.is_empty() {
                    return Err(refused(format!(
                        "coordinator repair-reports refused --apply: unreadable records \
                         stand in this registry ({}), and one of them might answer to a \
                         token this repair would call stranded, former tokens included, \
                         so nothing was written; the audit without --apply still names \
                         the set beside them. Run '{}', make those records readable \
                         again, and repeat --apply",
                        snapshot.unreadable.join(", "),
                        self.agentctl_command(&["doctor"]),
                    )));
                }
                self.rewire_plan(snapshot, stranded_reports(snapshot, &from_name, &target))
            })?;
        let stranded = stranded_reports(&rewire.snapshot, &from_name, &target);
        let after = self.direct_snapshot()?;
        Ok(document(
            &rewire.snapshot,
            &target,
            &token,
            &from_name,
            &stranded,
            &rewire.rewired,
            &rewire.skipped,
            &rewire.warnings,
            &rewire.failed,
            Some(rewire.coordinator_edge_cleared),
            Some(&after),
        ))
    }

    /// The cap verdict for `manage`, under the leaf lock the caller
    /// holds through the save: an edge that no longer resolves in the
    /// locked snapshot refuses, then the strict cycle (the existing
    /// error), then the destination the simulated tree gives, refused
    /// only when it would exceed the cap and increase.
    pub(super) fn manage_direct_report_warnings(
        &self,
        agent_name: &str,
        record: &AgentRecord,
        edge: Option<&Edge>,
        caller: bool,
    ) -> Result<(Vec<String>, Option<Option<Unowned>>)> {
        let snapshot = self.direct_snapshot()?;
        let (cap, mut warnings) = self.cap_and_warnings(&snapshot, false);
        let nodes = snapshot.nodes();
        if let Some(edge) = edge {
            // The manager was loaded before the lane and leaf locks; a
            // replacement during that wait leaves a token nobody
            // answers to, which the tree would read as root fallback
            // and the save would keep stale.
            if resolve(&nodes, Path::new(&snapshot.registry), edge).is_none() {
                let mut text = format!(
                    "direct-report cap refused manage of {agent_name:?}: the manager {:?} no \
                     longer resolves to a record of this registry (its token is stale), so \
                     no edge was saved; repeat the command",
                    edge.agent
                );
                for warning in &warnings {
                    text.push_str(&format!("; {warning}"));
                }
                return Err(refused(text));
            }
        }
        let current = snapshot.tree(&nodes);
        let what = format!("manage of {agent_name:?}");
        let subject = nodes.iter().find(|n| n.name == record.name).cloned();
        if let Some(subject) = &subject {
            self.refuse_parked_subject(&what, subject)?;
        }
        // The caller saves this record even when a clear turns out
        // to be a no-op, so a journal on the subject refuses here
        // under the lifecycle and cap locks. A journal on the
        // destination doesn't: no byte of that record changes, and
        // its token is exactly what completion keeps resolving.
        if self.pending_journal_names()?.contains(&record.name) {
            return Err(RecordPin::Journal.refusal(&what, &record.name));
        }
        // The marker follows the counting exactly. An authorized
        // edge clears it; clearing a resolved edge stamps it, an
        // unclassified one included; clearing a foreign, stale, or
        // malformed edge is a repair and stamps nothing; and a lane
        // with no edge is a no-op that claims nothing.
        let unowned: Option<Option<Unowned>> = match edge {
            Some(edge) => {
                let manager = resolve(&nodes, Path::new(&snapshot.registry), edge)
                    .expect("manager resolved above")
                    .clone();
                let reclaim = caller
                    && subject.as_ref().is_some_and(|subject| {
                        subject.created_by.as_ref().is_some_and(|created| {
                            Path::new(&created.registry) == Path::new(&snapshot.registry)
                                && manager.answers_to(&created.token)
                        })
                    });
                if reclaim {
                    // The one exception that proves itself: the
                    // proved creator restores its creation edge.
                    self.refuse_unavailable(&what, &manager, snapshot.designated.as_deref())?;
                    if let Some(why) = manager.holds_nothing(snapshot.designated.as_deref()) {
                        return Err(self.no_role_refusal(
                            &what,
                            &manager.name,
                            Some(why),
                            snapshot.context(&nodes),
                            &current,
                        ));
                    }
                } else {
                    self.require_real_manager(
                        &what,
                        &nodes,
                        &snapshot.registry,
                        snapshot.designated.as_deref(),
                        &manager,
                    )?;
                }
                Some(None)
            }
            None => {
                let Some(subject) = &subject else {
                    return Ok((warnings, None));
                };
                if subject.managed_by.is_none() && !subject.managed_by_malformed {
                    return Ok((warnings, None));
                }
                if current.raw.get(&record.name).is_some_and(Option::is_some) {
                    Some(Some(unowned_marker(
                        snapshot.now,
                        self.unowned_proof(),
                        "clear",
                    )))
                } else {
                    None
                }
            }
        };
        let mut change = NodeChange::edge(edge.cloned());
        change.unowned = unowned.clone();
        let (after_nodes, after_tree) = snapshot.simulate_state(&Simulation {
            changes: BTreeMap::from([(record.name.clone(), change)]),
            ..Default::default()
        });
        if let Some(edge) = edge {
            if raw_cycle(&after_tree, &record.name) {
                return Err(fail(format!(
                    "making {:?} the manager of {agent_name:?} would make a cycle",
                    edge.agent
                )));
            }
        }
        let destination = after_tree.parents.get(&record.name).cloned().flatten();
        // The whole simulated tree, before any early return for a
        // lane with nowhere to land: clearing half of a granted
        // cycle makes the other half's edge real, and that manager
        // isn't this manage's destination.
        if let Some(cap) = cap {
            if let Some((grown, before, after)) = increased_over_cap(
                (&nodes, &current),
                (&after_nodes, &after_tree),
                cap,
                destination.as_deref(),
                &BTreeMap::new(),
            ) {
                return Err(self.cap_refusal(
                    snapshot.context(&after_nodes),
                    &format!("manage of {agent_name:?}"),
                    "this manage",
                    &grown,
                    &before,
                    after.len(),
                    &after,
                    cap,
                    &warnings,
                ));
            }
        }
        let Some(destination) = destination else {
            return Ok((warnings, unowned));
        };
        let after = live_reports(&after_nodes, &after_tree, &destination);
        warnings.extend(self.span_warning(
            snapshot.context(&after_nodes),
            &destination,
            &after,
            after.len(),
            cap,
        ));
        warnings.extend(self.tree_span_warning(
            &snapshot,
            &after_nodes,
            &after_tree,
            &destination,
            &after,
            cap,
        ));
        Ok((warnings, unowned))
    }

    /// `agentctl delegate` (#3015): move a validated subset under an
    /// existing live agent and queue one roster brief to it alone.
    pub fn delegate(
        &self,
        to: &str,
        names: &[String],
        brief: &str,
        brief_file: &Path,
        sender: &Sender,
        dry_run: bool,
    ) -> Result<Value> {
        self.delegate_core(&DelegateCall {
            to: to.to_owned(),
            names: names.to_vec(),
            brief: brief.to_owned(),
            brief_file: brief_file.to_path_buf(),
            sender: sender.clone(),
            dry_run,
            takes_intro: false,
            expected: None,
            expected_target_token: None,
        })
    }

    fn delegate_command(&self, to: &str, names: &[String], brief_file: &Path) -> String {
        let file = brief_file.display().to_string();
        let mut words = vec!["delegate", "--to", to];
        words.extend(names.iter().map(String::as_str));
        words.extend(["--brief-file", file.as_str()]);
        self.agentctl_command(&words)
    }

    /// The canonical target and lanes one delegate requested, through
    /// `load`, in the lanes' sorted order.
    fn canonical_delegate(&self, call: &DelegateCall) -> Result<(String, Vec<String>)> {
        let to = self
            .load(&call.to)
            .map_err(|error| refused(format!("delegate refused: {error}")))?
            .name;
        Ok((to, self.canonical_reports(&call.names, "delegate")?))
    }

    /// Refuse an expired alias in `requested`'s chain without pruning
    /// it, for the dry run `what` names: the read-only form of
    /// `resolve_alias`'s expiry refusal, walked as far as that walk
    /// goes. Delegate and org move share it, because a dry run that
    /// pruned an alias would not be one.
    pub(super) fn refuse_expired_alias_readonly(&self, requested: &str, what: &str) -> Result<()> {
        if name(requested).is_err() {
            return Ok(());
        }
        let now = unix_seconds();
        let mut current = requested.to_owned();
        for _ in 0..ALIAS_CHAIN_LIMIT {
            let Some(alias) = self.read_alias(&current)? else {
                break;
            };
            if alias.expired(now) {
                return Err(refused(format!(
                    "{what} refused: '{requested}' was an alias of '{}' until {}; the alias \
                     has expired — use {}; a dry run prunes nothing",
                    alias.new,
                    format_et(alias.expires),
                    alias.new
                )));
            }
            current = alias.new;
        }
        Ok(())
    }

    fn delegate_core(&self, call: &DelegateCall) -> Result<Value> {
        if call.brief.trim().is_empty() {
            return Err(refused(
                "delegate refused: the brief file is empty; write the sub-coordinator's brief \
                 in it first",
            ));
        }
        if call.names.is_empty() {
            return Err(refused("delegate refused: name at least one report"));
        }
        if call.dry_run {
            // No lock at all, and no prune: an expired alias anywhere
            // in a requested name's chain refuses read-only before
            // `load` could delete it, so a dry run creates no lock
            // file, writes nothing, and sends nothing.
            self.refuse_expired_alias_readonly(&call.to, "delegate")?;
            for name in &call.names {
                self.refuse_expired_alias_readonly(name, "delegate")?;
            }
            let (to, names) = self.canonical_delegate(call)?;
            let plan = self.plan_delegate(call, &to, &names)?;
            return Ok(plan.document(true, &[], None));
        }
        // The chat-binding lock first, as a rename takes it: rename
        // holds it while names and aliases move, so re-canonicalising
        // the requested target and lanes under it means no alias can
        // change the sorted lifecycle order part way. Then sorted
        // exact lifecycle locks (target and lanes),
        // then the leaf cap lock, all dropped before the send below.
        let binding_lock = chat_binding_lock(&self.registry)?;
        let (to, names) = self.canonical_delegate(call)?;
        // Validate once before the lifecycle locks, then in full
        // under them and the leaf cap lock.
        let first_plan = self.plan_delegate(call, &to, &names)?;
        let mut lock_names = names.clone();
        lock_names.push(to.clone());
        // A grant this command will create locks its proved actor
        // too, so the actor can't stop between standing and writes.
        if let Some(actor) = &first_plan.actor_name {
            lock_names.push(actor.clone());
        }
        lock_names.sort();
        lock_names.dedup();
        let mut locks = Vec::new();
        for name in &lock_names {
            locks.push(self.lock_exact(name)?);
        }
        let cap_lock = self.direct_reports_lock()?;
        for name in &lock_names {
            let record = self
                .load(name)
                .map_err(|error| refused(format!("delegate refused: {error}")))?;
            if &record.name != name {
                return Err(refused(format!(
                    "delegate refused: {name:?} now resolves to {:?}; repeat the command",
                    record.name
                )));
            }
        }
        let plan = self.plan_delegate(call, &to, &names)?;
        if plan.actor_name.is_some() && plan.actor_name != first_plan.actor_name {
            return Err(fail(
                "delegate: the proved actor changed while its locks were taken; repeat the command",
            ));
        }
        let repeat = self.delegate_command(&to, &names, &call.brief_file);
        // The grant lands before the edges, under the cap leaf: a
        // failure part way leaves a granted manager with some
        // reports, which a repeat finishes.
        if let Some(grant) = &plan.grant {
            let mut record = self.load(&to)?;
            if record.token != plan.target_token {
                return Err(fail(format!(
                    "delegate to {to:?} stopped: the target was replaced; repeat '{repeat}'"
                )));
            }
            record.set_manager_role(Some(grant));
            self.save(&record).map_err(|e| fail(format!(
                "delegate to {to:?} stopped at the grant write ({e}): nothing moved; repeat '{repeat}'")))?;
        }
        let mut moved: Vec<String> = Vec::new();
        for name in &plan.moving {
            let write = (|| -> Result<()> {
                let mut record = self.load(name)?;
                record.set_edge(
                    MANAGED_BY,
                    Some(&assigned_edge(&plan.registry, &to, &plan.target_token)),
                );
                record.set_unowned(None);
                self.save(&record)
            })();
            if let Err(error) = write {
                let not_moved: Vec<String> = plan
                    .moving
                    .iter()
                    .filter(|lane| !moved.contains(lane))
                    .cloned()
                    .collect();
                return Err(fail(format!(
                    "delegate to {to:?} stopped at the first write failure ({error}): moved \
                     {}, not moved {}; no brief was sent; repeat '{repeat}' to finish, as \
                     lanes already under {to:?} are accepted",
                    names_text(&moved),
                    names_text(&not_moved),
                )));
            }
            moved.push(name.clone());
        }
        drop(cap_lock);
        drop(locks);
        drop(binding_lock);
        // Every later failure — a cloud workspace, attribution,
        // endpoint, or tool failure included — is this named send
        // failure, with who moved and the message id.
        let message = match self.queue_delegate_brief(&plan) {
            Ok(message) => message,
            Err(failure) => {
                let repeat = if failure.repeat_same {
                    format!("; repeat '{repeat}' to send the same brief under the same message id")
                } else {
                    String::new()
                };
                return Err(fail(format!(
                    "delegate to {to:?} moved {}, already under it {}; message {} was not \
                     queued ({}){repeat}",
                    names_text(&moved),
                    names_text(&plan.already),
                    plan.message_id,
                    failure.error,
                )));
            }
        };
        Ok(plan.document(false, &moved, Some(message)))
    }

    fn plan_delegate(
        &self,
        call: &DelegateCall,
        to: &str,
        names: &[String],
    ) -> Result<DelegatePlan> {
        let snapshot = self.direct_snapshot()?;
        let (cap, mut warnings) = self.cap_and_warnings(&snapshot, true);
        let target = snapshot.record(to).cloned().ok_or_else(|| {
            refused(format!(
                "delegate refused: target {to:?} has no readable record"
            ))
        })?;
        if call
            .expected_target_token
            .as_deref()
            .is_some_and(|token| token != target.token)
        {
            return Err(refused(format!(
                "delegate refused: target {to:?} was replaced since this start created it; \
                 nothing was moved"
            )));
        }
        for name in names {
            if name == to {
                return Err(refused(format!(
                    "delegate refused: {name:?} is the target itself; nothing was moved"
                )));
            }
            if Some(name.as_str()) == snapshot.designated.as_deref() {
                return Err(refused(format!(
                    "delegate refused: {name:?} is the designated coordinator, the root, \
                     and cannot be delegated; nothing was moved"
                )));
            }
            if snapshot.record(name).is_none() {
                return Err(refused(format!(
                    "delegate refused: agent {name:?} has no readable record; nothing was moved"
                )));
            }
            if let Some(expected) = &call.expected {
                if let Some(token) = expected.tokens.get(name) {
                    if snapshot.record(name).is_some_and(|r| &r.token != token) {
                        return Err(refused(format!(
                            "delegate refused: {name:?} was replaced since the start was \
                             planned; nothing was moved"
                        )));
                    }
                }
            }
        }
        let nodes = snapshot.nodes();
        let current = snapshot.tree(&nodes);
        let target_node = nodes
            .iter()
            .find(|n| n.name == to)
            .cloned()
            .ok_or_else(|| {
                refused(format!(
                    "delegate refused: target {to:?} has no readable record"
                ))
            })?;
        self.refuse_unavailable("delegate", &target_node, snapshot.designated.as_deref())?;
        for name in names {
            if let Some(node) = nodes.iter().find(|n| &n.name == name) {
                self.refuse_parked_subject("delegate", node)?;
            }
        }
        // Every name here was named, so a journal on any of them
        // refuses whole rather than moving a subset. The target
        // counts too: this command may grant it in the same breath,
        // and queueing a roster to a generation completion is about
        // to replace isn't a move anyone can rely on. A dry run
        // plans through here, so it predicts the refusal, and the
        // locked replan judges the pins under the locks.
        let journals = self.pending_journal_names()?;
        for name in std::iter::once(to).chain(names.iter().map(String::as_str)) {
            if journals.contains(name) {
                return Err(RecordPin::Journal.refusal("delegate", name));
            }
        }
        // Already means the raw resolved parent is the target with
        // no marker to clear, never mere root fallback.
        let (already, moving): (Vec<String>, Vec<String>) =
            names.iter().cloned().partition(|name| {
                current.raw.get(name).cloned().flatten().as_deref() == Some(to)
                    && nodes
                        .iter()
                        .find(|n| &n.name == name)
                        .is_some_and(|n| n.unowned.is_none())
            });
        let mut source: Option<String> = None;
        for name in &moving {
            let parent = current.parents.get(name).cloned().flatten();
            let Some(parent) = parent else {
                return Err(refused(format!(
                    "delegate refused: {name:?} has no effective parent (no designated \
                     coordinator to count under); nothing was moved"
                )));
            };
            match &source {
                None => source = Some(parent),
                Some(source) if *source == parent => {}
                Some(source) => {
                    return Err(refused(format!(
                        "delegate refused: the reports do not share one effective parent \
                         ({name:?} answers to {parent:?}, the rest to {source:?}); nothing \
                         was moved"
                    )))
                }
            }
        }
        if let (Some(expected), Some(source)) = (&call.expected, &source) {
            if *source != expected.source {
                return Err(refused(format!(
                    "delegate refused: the reports now answer to {source:?}, not the planned \
                     {:?}; nothing was moved",
                    expected.source
                )));
            }
        }
        // A target that isn't real gets the grant in this same
        // command, and that needs standing over the target and the
        // reports' source. The coordinator or an already-granted
        // manager keeps today's caller model, because moving
        // reports to a real manager creates no authority. A dry run
        // plans through this same code, so it predicts the refusal.
        let existing = (Some(to) != snapshot.designated.as_deref())
            .then(|| current_grant(&nodes, Path::new(&snapshot.registry), &target_node))
            .flatten()
            .filter(|_| {
                target_node
                    .holds_nothing(snapshot.designated.as_deref())
                    .is_none()
            })
            .cloned();
        let (mut grant, actor_name) =
            if Some(to) == snapshot.designated.as_deref() || existing.is_some() {
                (None, None)
            } else {
                let Some(root) = snapshot.designated.clone() else {
                    return Err(refused(
                        "delegate refused: the target holds no manager role and no designated \
                     coordinator resolves, so no grant can record its root; designate one first",
                    ));
                };
                let actor = self.coordination_actor("delegate", &snapshot.records, None)?;
                self.require_grant_standing(
                    "delegate",
                    &actor,
                    TreeContext::new(&nodes, &snapshot.registry, Some(&root)),
                    &current,
                    to,
                )?;
                if let Some(source) = &source {
                    self.require_source_standing(
                        "delegate",
                        &actor,
                        TreeContext::new(&nodes, &snapshot.registry, Some(&root)),
                        &current,
                        source,
                    )?;
                }
                let actor_name = actor.agent_name().map(str::to_owned);
                (
                    Some(self.new_manager_grant(
                        &actor,
                        &snapshot.records,
                        &root,
                        &snapshot.registry,
                        Some(&call.brief),
                    )?),
                    actor_name,
                )
            };
        let grant_id = grant
            .as_ref()
            .or(existing.as_ref())
            .and_then(|g| g.grant_id.clone());
        let mut changes: BTreeMap<String, NodeChange> = moving
            .iter()
            .map(|name| {
                let mut change =
                    NodeChange::edge(Some(assigned_edge(&snapshot.registry, to, &target.token)));
                change.unowned = Some(None);
                (name.clone(), change)
            })
            .collect();
        if let Some(grant) = &grant {
            changes.insert(
                to.to_owned(),
                NodeChange {
                    manager_role: Some(Some(grant.clone())),
                    ..Default::default()
                },
            );
        }
        let (after_nodes, after_tree) = snapshot.simulate_state(&Simulation {
            changes,
            ..Default::default()
        });
        for name in names {
            if raw_cycle(&after_tree, name) {
                return Err(refused(format!(
                    "delegate refused: moving {name:?} under {to:?} would make a cycle; \
                     nothing was moved"
                )));
            }
        }
        let target_before = live_reports(&nodes, &current, to);
        let target_after = live_reports(&after_nodes, &after_tree, to);
        if let Some(cap_value) = cap {
            // Every manager, the target first: the grant this
            // delegate may create pulls the target's recorded span
            // in with it, and moving half of a cycle can grow a
            // manager the delegate never named.
            if let Some((grown, before, after)) = increased_over_cap(
                (&nodes, &current),
                (&after_nodes, &after_tree),
                cap_value,
                Some(to),
                &BTreeMap::new(),
            ) {
                return Err(self.cap_refusal(
                    snapshot.context(&after_nodes),
                    &format!("delegate to {to:?}"),
                    "this delegate",
                    &grown,
                    &before,
                    after.len(),
                    &after,
                    cap_value,
                    &warnings,
                ));
            }
        }
        let source_after = source
            .as_ref()
            .map(|source| live_reports(&after_nodes, &after_tree, source));
        let source_counts = source.as_ref().map(|source| {
            (
                live_reports(&nodes, &current, source).len(),
                source_after.as_ref().map_or(0, Vec::len),
            )
        });
        let roster: Vec<RosterRow> = names
            .iter()
            .filter_map(|name| snapshot.record(name))
            .map(|record| RosterRow {
                name: record.name.clone(),
                purpose: record
                    .purpose()
                    .and_then(|purpose| cleaned_purpose(&purpose)),
                lifecycle: record.lifecycle.clone(),
                slot: record.slot.clone(),
                directory: record.cwd.clone(),
            })
            .collect();
        let message_id = delegate_message_id(to, names, &call.brief, grant_id.as_deref());
        if let Some(grant) = &mut grant {
            // The roster message carries this grant's charter, so the
            // record names the message that actually went out. A later
            // bare grant can then find it instead of sending another.
            grant.charter_message_id = Some(message_id.clone());
        }
        let charter = grant_id.as_ref().map(|_| self.manager_charter(to));
        let text = delegate_message_text(call, to, &roster, charter.as_deref());
        self.delegate_sendable("delegate", &target, &text)?;
        // A delegate of free-floating lanes to the root itself has
        // one manager, not two, so its warnings print once.
        if let (Some(source), Some(counted)) = (&source, &source_after) {
            if source != to {
                warnings.extend(self.span_warning(
                    snapshot.context(&after_nodes),
                    source,
                    counted,
                    counted.len(),
                    cap,
                ));
                warnings.extend(self.tree_span_warning(
                    &snapshot,
                    &after_nodes,
                    &after_tree,
                    source,
                    counted,
                    cap,
                ));
            }
        }
        warnings.extend(self.span_warning(
            snapshot.context(&after_nodes),
            to,
            &target_after,
            target_after.len(),
            cap,
        ));
        warnings.extend(self.tree_span_warning(
            &snapshot,
            &after_nodes,
            &after_tree,
            to,
            &target_after,
            cap,
        ));
        Ok(DelegatePlan {
            to: to.to_owned(),
            source,
            reports: names.to_vec(),
            moving,
            already,
            source_counts,
            target_counts: (target_before.len(), target_after.len()),
            cap,
            roster,
            message_id,
            text,
            warnings,
            target_token: target.token.clone(),
            registry: snapshot.registry.clone(),
            grant,
            grant_id,
            actor_name,
        })
    }

    /// The target is live and sendable, judged before any write so a
    /// move never strands lanes under an agent no brief can reach.
    /// Size is the transformed text each mode's send would hold —
    /// send-time field resolved, control characters shown — never
    /// the raw brief, whose escapes can grow it past a limit.
    pub(super) fn delegate_sendable(
        &self,
        what: &str,
        target: &AgentRecord,
        text: &str,
    ) -> Result<()> {
        let refused_target = |why: String| {
            refused(format!(
                "{what} refused: target {:?} {why}; nothing was moved",
                target.name
            ))
        };
        if !matches!(target.lifecycle.as_str(), "running" | "starting") {
            return Err(refused_target(format!(
                "is not live (lifecycle {:?})",
                target.lifecycle
            )));
        }
        if target.paused {
            return Err(refused_target("is paused for human input".to_owned()));
        }
        if target.is_headless() {
            if target.lifecycle != "running" {
                return Err(refused_target(
                    "is a headless agent that is not running".to_owned(),
                ));
            }
            // A pipe has no size limit; blank is the whole refusal.
            if let Some(refusal) = agent::enqueue_refusal(text, false, None) {
                return Err(refused_target(format!(
                    "would take a brief its queue cannot hold: {refusal}"
                )));
            }
        } else if target.is_cloud() {
            if target.session_value.is_none() {
                return Err(refused_target(
                    "has no recorded agentcloud session".to_owned(),
                ));
            }
            // Exactly `cloud_send_record`'s text: the send-time field
            // resolved now, then the shown note, unsized by any queue
            // message id.
            let resolved =
                crate::prompt_time::queue_deferred(text, crate::prompt_time::now_millis())
                    .map(|queued| queued.text);
            let shown = agent::with_shown_note(resolved.as_deref().unwrap_or(text), None);
            if shown.len() > cloud::MAX_CLOUD_TEXT_BYTES {
                return Err(refused_target(format!(
                    "would take a {}-byte brief with its control and direction characters \
                     shown as escapes, over the {}-byte agentcloud limit; shorten the brief file",
                    shown.len(),
                    cloud::MAX_CLOUD_TEXT_BYTES
                )));
            }
        } else {
            target
                .target()
                .map_err(|error| refused_target(format!("has no confirmed pane ({error})")))?;
            if let Some(refusal) =
                agent::enqueue_refusal(text, false, Some(agent::MAX_TYPED_PROMPT_BYTES))
            {
                return Err(refused_target(format!(
                    "would take a brief its queue cannot hold: {refusal}; shorten the brief file"
                )));
            }
        }
        Ok(())
    }

    /// The roster message's receipt when it already stands: the
    /// document for a delivered, pending, held, or inflight copy,
    /// `None` when this agent holds no copy, and an error for a failed
    /// or cancelled one, which the same message id can never resend.
    /// A cloud receipt is only ever delivered or unknown (its journal
    /// holds no queue phases); the failed and cancelled arms are the
    /// headless queue's, kept for both so no state reads as success
    /// by omission.
    fn roster_receipt(
        &self,
        plan: &DelegatePlan,
    ) -> std::result::Result<Option<Value>, RosterSendFailure> {
        let Ok((document, _)) = self.receipt(&plan.to, &plan.message_id) else {
            // No receipt could be read; the send itself takes the same
            // locks and record and names its own failure.
            return Ok(None);
        };
        // A receipt read by name from a same-name replacement is that
        // generation's, never this plan's: ignore it, so it cannot
        // answer as success (or mask the send's own generation
        // refusal). A token never reverts, so checking after the
        // lockless read decides it. No readable record keeps the
        // receipt: a stopped target's archive still answers.
        if self
            .load(&plan.to)
            .is_ok_and(|target| target.token != plan.target_token)
        {
            return Ok(None);
        }
        match document["state"].as_str() {
            Some("delivered" | "pending" | "held" | "inflight") => Ok(Some(document)),
            Some("unknown") => Ok(None),
            state => Err(RosterSendFailure {
                error: fail(format!(
                    "roster message {} is {} and was not sent again under the same message \
                     id; change the brief file and delegate again if the brief is still wanted",
                    plan.message_id,
                    state.unwrap_or("in an unrecognised state")
                )),
                repeat_same: false,
            }),
        }
    }

    /// One message to the target only, through its mode's durable
    /// queue. All delegate locks are already dropped: each path takes
    /// the target lifecycle lock itself.
    fn queue_delegate_brief(
        &self,
        plan: &DelegatePlan,
    ) -> std::result::Result<Value, RosterSendFailure> {
        // The brief belongs to the generation the lanes' edges name,
        // never to its replacement. This unlocked read only picks the
        // mode and refuses a replacement already standing; it cannot
        // close the gap after it, because a stop and a same-name start
        // can win the send's own lifecycle-lock wait. The authoritative
        // check is the expected token each mode's send verifies under
        // that lock, after reloading the record, before any enqueue or
        // tool call.
        let target = self.load(&plan.to)?;
        check_send_generation(&target, Some(&plan.target_token))?;
        if target.is_headless() {
            // Headless enqueue refuses a duplicate in any phase, and
            // the typed kind is lost in the error: a receipt pre-check
            // and recheck decide, never error text.
            if let Some(document) = self.roster_receipt(plan)? {
                return Ok(document);
            }
            match self.send_headless_for_generation(
                &plan.to,
                &plan.text,
                Some(&plan.message_id),
                &plan.target_token,
            ) {
                Ok(result) => Ok(json!(result)),
                Err(error) => match self.roster_receipt(plan)? {
                    Some(document) => Ok(document),
                    None => Err(error.into()),
                },
            }
        } else if target.is_cloud() {
            // The message id excludes sender and verb, but agentcloud
            // deduplicates its idempotency key only for the same sender
            // and verb, so a copy the receipt proves delivered is never
            // journaled again from another sender. The residual is an
            // unknown-outcome attempt the session history does not
            // show: repeating it from the same sender and verb is
            // deduplicated by agentcloud, from another it may journal
            // a second brief.
            if let Some(document) = self.roster_receipt(plan)? {
                return Ok(document);
            }
            Ok(self.send_cloud_for_generation(
                &plan.to,
                &plan.text,
                Some(&plan.message_id),
                &plan.target_token,
            )?)
        } else {
            Ok(json!(self.queue_identified_for_generation(
                &plan.to,
                &plan.text,
                Some(&plan.message_id),
                &plan.target_token,
            )?))
        }
    }

    /// A queued message's state for one generation, when a receipt
    /// proves one. `cancelled` and `failed` are what bump a bare
    /// grant's charter attempt.
    pub(super) fn coordination_message_state(
        &self,
        to: &str,
        token: &str,
        id: &str,
    ) -> Option<String> {
        let (document, _) = self.receipt(to, id).ok()?;
        if self.load(to).is_ok_and(|r| r.token != token) {
            return None;
        }
        document["state"].as_str().map(str::to_owned)
    }

    /// One charter to one generation through its mode's durable
    /// queue, with every tree lock already dropped.
    pub(super) fn queue_coordination_message(
        &self,
        to: &str,
        token: &str,
        text: &str,
        id: &str,
    ) -> Result<Value> {
        let target = self.load(to)?;
        check_send_generation(&target, Some(token))?;
        if let Some(state) = self.coordination_message_state(to, token, id) {
            if matches!(
                state.as_str(),
                "delivered" | "pending" | "held" | "inflight"
            ) {
                return Ok(self
                    .receipt(to, id)
                    .map(|(d, _)| d)
                    .unwrap_or_else(|_| json!({"state": state})));
            }
            if state != "unknown" {
                return Err(fail(format!(
                    "message {id} is {state} and wasn't sent again under the same message id"
                )));
            }
        }
        if target.is_headless() {
            match self.send_headless_for_generation_kind(
                to,
                text,
                Some(id),
                token,
                SendKind::Charter,
            ) {
                Ok(result) => Ok(json!(result)),
                Err(error) => match self.coordination_message_state(to, token, id) {
                    Some(state)
                        if matches!(
                            state.as_str(),
                            "delivered" | "pending" | "held" | "inflight"
                        ) =>
                    {
                        Ok(self
                            .receipt(to, id)
                            .map(|(d, _)| d)
                            .unwrap_or_else(|_| json!({"state": state})))
                    }
                    _ => Err(error),
                },
            }
        } else if target.is_cloud() {
            self.send_cloud_for_generation_kind(to, text, Some(id), token, SendKind::Charter)
        } else {
            Ok(json!(self.queue_identified_for_generation_kind(
                to,
                text,
                Some(id),
                token,
                SendKind::Charter
            )?))
        }
    }

    /// Finish a public start (#3015): consume the `--takes-reports`
    /// request, and after the inner start returned — its locks gone —
    /// move the subset and queue the roster. A launch failure moves
    /// nothing; the live record this start created, by its recorded
    /// token, retained beside an error (an interactive brief failure,
    /// a headless wrapper failure, cloud create exit 9) is named with
    /// the finishing delegate command, in the error's own typed class.
    /// An existing name created no token and a replacement carries
    /// another, so neither is ever directed work.
    pub(super) fn finish_direct_report_start(
        &self,
        agent_name: &str,
        brief: Option<String>,
        result: Result<Value>,
    ) -> Result<Value> {
        let (takes, checked, created) = {
            let mut start = self.start_edges.lock().expect("start edges lock poisoned");
            (
                start.takes.take(),
                start.takes_checked.take(),
                start.created_token.take(),
            )
        };
        let Some(takes) = takes else {
            return result;
        };
        let names = checked
            .as_ref()
            .map(|checked| checked.names.clone())
            .unwrap_or_else(|| takes.names.clone());
        let repeat = self.delegate_command(agent_name, &names, &takes.brief_file);
        let mut started = match result {
            Ok(started) => started,
            Err(error) => {
                let live = created.as_deref().is_some_and(|token| {
                    self.load(agent_name).is_ok_and(|record| {
                        record.token == token
                            && matches!(record.lifecycle.as_str(), "running" | "starting")
                    })
                });
                if !live {
                    return Err(error);
                }
                let text = format!(
                    "{error}; agent {agent_name:?} is live and retained, and no reports were \
                     moved; finish with '{repeat}'"
                );
                return Err(error_with_text(error, text));
            }
        };
        let Some(created) = created else {
            return Err(fail(format!(
                "agent {agent_name:?} started, but no created record token was recorded for \
                 it, so no reports were moved to a generation this start cannot prove it \
                 made; finish with '{repeat}'"
            )));
        };
        let call = DelegateCall {
            to: agent_name.to_owned(),
            names: names.clone(),
            brief: brief.unwrap_or_default(),
            brief_file: takes.brief_file.clone(),
            sender: takes.sender.clone(),
            dry_run: false,
            takes_intro: true,
            expected: checked,
            expected_target_token: Some(created),
        };
        match self.delegate_core(&call) {
            Ok(delegation) => {
                started["delegation"] = delegation;
                Ok(started)
            }
            Err(error) => {
                // Who is under the started agent now, read back rather
                // than guessed from the failure class.
                let moved = self
                    .direct_snapshot()
                    .map(|snapshot| {
                        let nodes = snapshot.nodes();
                        let tree = snapshot.tree(&nodes);
                        names
                            .iter()
                            .filter(|name| {
                                tree.raw.get(*name).cloned().flatten().as_deref()
                                    == Some(agent_name)
                            })
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                Err(fail(format!(
                    "agent {agent_name:?} started, but taking its reports failed: {error}; \
                     under it now: {}; finish with '{repeat}'",
                    names_text(&moved)
                )))
            }
        }
    }
}

/// One delegate, plain or the post-launch half of `--takes-reports`.
struct DelegateCall {
    to: String,
    names: Vec<String>,
    brief: String,
    brief_file: PathBuf,
    sender: Sender,
    dry_run: bool,
    takes_intro: bool,
    expected: Option<TakesChecked>,
    /// The generation a `--takes-reports` start created; a plain
    /// delegate takes the target as it stands.
    expected_target_token: Option<String>,
}

/// A roster send failure, and whether repeating the same delegate
/// command can send it: a failed or cancelled copy under the same
/// message id never can.
struct RosterSendFailure {
    error: AgentError,
    repeat_same: bool,
}

impl From<AgentError> for RosterSendFailure {
    fn from(error: AgentError) -> Self {
        Self {
            error,
            repeat_same: true,
        }
    }
}

#[derive(Clone)]
struct RosterRow {
    name: String,
    purpose: Option<String>,
    lifecycle: String,
    slot: Option<String>,
    directory: String,
}

struct DelegatePlan {
    to: String,
    source: Option<String>,
    reports: Vec<String>,
    moving: Vec<String>,
    already: Vec<String>,
    source_counts: Option<(usize, usize)>,
    target_counts: (usize, usize),
    cap: Option<usize>,
    roster: Vec<RosterRow>,
    message_id: String,
    text: String,
    warnings: Vec<String>,
    target_token: String,
    registry: String,
    grant: Option<ManagerRole>,
    grant_id: Option<String>,
    actor_name: Option<String>,
}

impl DelegatePlan {
    fn document(&self, dry_run: bool, moved: &[String], message: Option<Value>) -> Value {
        json!({
            "dry_run": dry_run,
            "to": self.to,
            "source": self.source,
            "reports": self.reports,
            "moving": self.moving,
            "moved": moved,
            "already": self.already,
            "counts": {
                "source": match (&self.source, self.source_counts) {
                    (Some(name), Some((before, after))) =>
                        json!({"name": name, "before": before, "after": after}),
                    _ => Value::Null,
                },
                "target": {
                    "name": self.to,
                    "before": self.target_counts.0,
                    "after": self.target_counts.1,
                },
            },
            "direct_report_cap": self.cap.unwrap_or(0),
            "roster": self.roster.iter().map(|row| json!({
                "name": row.name,
                "purpose": row.purpose,
                "lifecycle": row.lifecycle,
                "slot": row.slot,
                "directory": row.directory,
            })).collect::<Vec<_>>(),
            "manager_grant": {"created": self.grant.is_some(), "grant_id": self.grant_id},
            "message_id": self.message_id,
            "message": message,
            "warnings": self.warnings,
        })
    }
}

/// The roster message id: a versioned, length-prefixed hash of the
/// target, the sorted report names, and the raw brief only — never
/// rendered facts or the sender, which can change between a failed
/// attempt and its retry. An intentional later repeat of the same
/// brief is therefore also suppressed.
fn delegate_message_id(to: &str, names: &[String], brief: &str, grant_id: Option<&str>) -> String {
    let mut hash = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    };
    field(b"agentctl-delegate/v2");
    // Charter identity comes from the grant: a repeat after a send
    // failure finishes under the same ID, while a fresh grant after
    // a decline is a new message rather than a suppressed copy.
    field(grant_id.unwrap_or("").as_bytes());
    field(to.as_bytes());
    field(&(names.len() as u64).to_be_bytes());
    for name in names {
        field(name.as_bytes());
    }
    field(brief.as_bytes());
    format!("delegate-{:x}", hash.finalize())
}

/// The one message to the sub-coordinator: the caller's brief (or, at
/// start, an intro in its place, because the start brief was already
/// delivered or queued), the generated roster, and what it owns,
/// opened with the mandatory sender header.
fn delegate_message_text(
    call: &DelegateCall,
    to: &str,
    roster: &[RosterRow],
    charter: Option<&str>,
) -> String {
    let opening = if call.takes_intro {
        format!(
            "The reports named at your start now answer to you, {to}. Your start brief was \
             already delivered or queued and is not repeated here; the roster below is \
             generated from the registry records."
        )
    } else {
        call.brief.trim_end().to_owned()
    };
    let mut text = format!("{opening}\n\nReports now answering to {to}:\n");
    for row in roster {
        text.push_str(&format!("- {}", row.name));
        if let Some(purpose) = &row.purpose {
            text.push_str(&format!(" — {purpose}"));
        }
        text.push_str(&format!("; lifecycle: {}", row.lifecycle));
        match &row.slot {
            Some(slot) => text.push_str(&format!("; slot: {slot}\n")),
            None => text.push_str(&format!("; directory: {}\n", row.directory)),
        }
    }
    text.push_str(
        "\nThe moved lanes were sent no prompt; their next watcher notice and \
         `agentctl send --to-manager` resolve to you.",
    );
    if let Some(charter) = charter {
        text.push_str(charter);
    }
    crate::sender_header::stamp(&text, &call.sender, crate::sender_header::ROUTE)
}
