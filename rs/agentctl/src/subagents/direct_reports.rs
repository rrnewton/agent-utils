//! The direct-report cap and delegation (#3015
//! agentctl-direct-report-cap).
//!
//! Counted reports are `running` or `starting` records with a resolved
//! in-registry edge whose effective parent is the manager (#3103
//! direct-report-unowned): unowned and other-registry lanes the tree
//! merely hangs at the root count for nobody, cycle cuts count, a
//! stopped parent keeps its live children, and a
//! corrupt record counts for nobody and is named. Every change is
//! judged by simulating the whole graph, because moving one lane can
//! move a cycle cut and other lanes with it.
//!
//! `.direct_reports.lock` is a leaf lock: taken only after lifecycle
//! lock(s), identity where identity is already held, and the
//! designation lock where org move or a speaker grant or revoke
//! holds it (the one global order, #3129 and #3135: chat-binding,
//! designation, every lifecycle lock sorted, identity where a path
//! takes it, then this leaf), with no lifecycle,
//! identity, queue, pane, or designation lock taken inside it, and
//! dropped after the first record save (start), before the brief
//! send (delegate), or after org move's read-back. A real delegate first takes the
//! chat-binding lock a rename holds and re-canonicalises its target
//! and lanes under it, so alias resolution cannot reorder the sorted
//! lifecycle locks that follow; it drops every lock before the send,
//! and a dry run takes none. No path holds it under a queue delivery,
//! binding, or pane lock, and nothing inside it waits for or tries
//! another lock, so a drain's delivery yield and pane retake, a
//! countermand's second pane, per-item claim tries, and layout
//! migration's tries inside an agent directory add no edge to or from
//! it (the queue crate's lock order carries the proof). The cap lock
//! serialises cap participants
//! only; stop, rename (outside that delegate and org window), a bare
//! designation change, adopt, and restore can still move the tree, and adopt and
//! restore may exceed the cap by design.

use super::control::{
    cleaned_purpose, control_nodes, designated_record_from, effective_tree, resolve,
    start_edge_warning, ControlNode, Edge, EffectiveTree, CREATED_BY, DESIGNATION_FILE, MANAGED_BY,
    PROOF_ASSIGNED,
};
use super::*;
use crate::sender_header::Sender;

/// The leaf registry lock serialising cap checks with record creation.
const DIRECT_REPORTS_LOCK: &str = ".direct_reports.lock";

/// Edges one start prepared once: the cap checks and the record use
/// the same explicit and ancestry edges, never a reread tree.
#[derive(Clone, Debug)]
pub(super) struct PreparedCreation {
    explicit: Option<Edge>,
    ancestry: Option<Edge>,
    record_edges: bool,
}

impl PreparedCreation {
    /// The `managed_by` edge the record will carry: explicit first,
    /// else ancestry when edges are recorded.
    fn managed(&self) -> Option<Edge> {
        self.explicit
            .clone()
            .or_else(|| self.record_edges.then(|| self.ancestry.clone()).flatten())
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
struct Snapshot {
    records: Vec<AgentRecord>,
    unreadable: Vec<String>,
    designated: Option<String>,
    designation_unresolved: bool,
    registry: String,
}

impl Snapshot {
    fn nodes(&self) -> Vec<ControlNode> {
        control_nodes(&self.records)
    }

    fn tree(&self, nodes: &[ControlNode]) -> EffectiveTree {
        effective_tree(nodes, Path::new(&self.registry), self.designated.as_deref())
    }

    fn record(&self, name: &str) -> Option<&AgentRecord> {
        self.records.iter().find(|record| record.name == name)
    }

    /// The whole graph with `changes` applied to `managed_by` edges
    /// and `added` joined, nodes restored to name order.
    fn simulate(
        &self,
        changes: &BTreeMap<String, Option<Edge>>,
        added: Option<ControlNode>,
    ) -> (Vec<ControlNode>, EffectiveTree) {
        let mut nodes = self.nodes();
        for node in &mut nodes {
            if let Some(edge) = changes.get(&node.name) {
                node.managed_by = edge.clone();
            }
        }
        if let Some(added) = added {
            nodes.push(added);
        }
        nodes.sort_by(|left, right| left.name.cmp(&right.name));
        let tree = self.tree(&nodes);
        (nodes, tree)
    }
}

/// Live owned direct reports of `manager`, in name order (#3103):
/// unmanaged and manager-not-here records count for nobody.
pub(super) fn live_reports(
    nodes: &[ControlNode],
    tree: &EffectiveTree,
    manager: &str,
) -> Vec<String> {
    let mut reports: Vec<String> = nodes
        .iter()
        .filter(|node| node.reachable && node.name != manager)
        .filter(|node| {
            !matches!(
                tree.notes.get(&node.name).copied(),
                Some("unmanaged" | "manager-not-here")
            )
        })
        .filter(|node| tree.parents.get(&node.name).cloned().flatten().as_deref() == Some(manager))
        .map(|node| node.name.clone())
        .collect();
    reports.sort();
    reports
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
fn raw_cycle(tree: &EffectiveTree, agent: &str) -> bool {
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

/// The subset a split command names, and whether one sub-coordinator
/// start can take it (#3128). A `--takes-reports` start adds the
/// sub-coordinator to the manager it relieves, so taking `k` of `n`
/// counted reports leaves `n - k + 1` and `k`, with `k` at least two;
/// the count wanted here also leaves `room` slots when one start can,
/// because guidance that only returns a full manager to exactly the
/// cap sends the refused start back to the same refusal. When no `k`
/// fits — the manager and a sub-coordinator together exceed two caps,
/// or the cap cannot hold two — the subset is what an existing live
/// sub-coordinator with room could take first, from `counted` where
/// the manager has any and from `fallback` (a delegate's incoming
/// lanes) where it has none.
fn split_subset(
    counted: &[String],
    fallback: &[String],
    cap: usize,
    room: usize,
) -> (Vec<String>, bool) {
    let before = counted.len();
    let least = 2.max((before + 1).saturating_sub(cap));
    let most = cap.min(before);
    if least <= most {
        let wanted = 2.max((before + 1 + room).saturating_sub(cap));
        return (counted[..wanted.min(most)].to_vec(), true);
    }
    let names = if before > 0 { counted } else { fallback };
    (names[..cap.min(names.len())].to_vec(), false)
}

/// The attempted `--takes-reports` subset corrected to the nearest
/// count that fits both managers (#3128), keeping the caller's own
/// names first, or `None` where no subset fits.
fn fitted_takes(names: &[String], counted: &[String], cap: usize) -> Option<Vec<String>> {
    let before = counted.len();
    let least = 2.max((before + 1).saturating_sub(cap));
    let most = cap.min(before);
    (least <= most).then(|| {
        let mut subset = names.to_vec();
        subset.extend(counted.iter().filter(|name| !names.contains(name)).cloned());
        subset.truncate(names.len().clamp(least, most));
        subset.sort();
        subset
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
    fn direct_snapshot(&self) -> Result<Snapshot> {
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
        })
    }

    /// The cap and the warnings every verdict carries: an unusable
    /// setting, unreadable records, and an unresolved designation.
    fn cap_and_warnings(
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

    /// The split a warning or refusal prints (#3128): the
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
    pub(super) fn split_guidance(
        &self,
        manager: &str,
        counted: &[String],
        fallback: &[String],
        cap: usize,
        room: usize,
    ) -> String {
        let (subset, fits) = split_subset(counted, fallback, cap, room);
        if subset.is_empty() {
            return "record a manager for the live lanes first, because no counted \
                    report can move yet"
                .to_owned();
        }
        let delegate = self.delegate_command("SUB", &subset, Path::new("BRIEF_FILE"));
        let split = if fits {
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
        } else {
            format!(
                "no single sub-coordinator start can leave both managers inside \
                 direct_report_cap {cap}, so delegate a subset to an existing live \
                 sub-coordinator with room ('{delegate}') first"
            )
        };
        format!(
            "{split}; or widen an existing lane (LANE) where its context matches, rather \
             than adding load to this span, with ('{}') for a Muse or Codex lane (Claude Code \
             has no agentctl ultra or ultracode switch yet, and the change is recorded, not \
             forced mid-turn), then ('{}') bundling the related work and telling it to use \
             its own internal subagents or dynamic workflows and report one summary",
            self.agentctl_command(&["set-effort", "LANE", "ultra"]),
            self.agentctl_command(&["send", "LANE", "--file", "LANE_BRIEF_FILE"]),
        )
    }

    /// The warning at six or more (#3015), carrying the same fitted
    /// split the refusal prints (#3128), so the split can be arranged
    /// before the cap forces one. `counted` excludes a subject that
    /// counted only for its own check, because an unowned lane cannot
    /// be taken.
    pub(super) fn span_warning(
        &self,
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
                self.split_guidance(manager, counted, counted, cap, 1)
            )
        })
    }

    /// A cap refusal naming manager, counts, cap, setting, reports,
    /// and the split and retire commands with names filled in. It
    /// claims no lane is finished or idle: a record alone does not
    /// prove that.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn cap_refusal(
        &self,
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
        let guidance = self.split_guidance(manager, before, after, cap, room);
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
        let explicit = self
            .start_edges
            .lock()
            .expect("start edges lock poisoned")
            .explicit
            .clone();
        let ancestry = (record_edges || explicit.is_some())
            .then(|| self.caller_edge())
            .flatten();
        {
            let mut start = self.start_edges.lock().expect("start edges lock poisoned");
            start.prepared = Some(PreparedCreation {
                explicit,
                ancestry,
                record_edges,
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
            return;
        }
        record.set_edge(CREATED_BY, prepared.ancestry.as_ref());
        record.set_edge(MANAGED_BY, prepared.managed().as_ref());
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
    fn canonical_reports(&self, names: &[String], what: &str) -> Result<Vec<String>> {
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
        let (prepared, takes) = {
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
            warnings.extend(self.span_warning(&manager, &counted, after.len(), cap));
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
            let parent = plain_tree.parents.get(name).cloned().flatten();
            if !matches!(record.lifecycle.as_str(), "running" | "starting")
                || parent.as_deref() != Some(source.as_str())
                || matches!(
                    plain_tree.notes.get(name).copied(),
                    Some("unmanaged" | "manager-not-here")
                )
            {
                return Err(refused(format!(
                    "{what} refused: {name:?} is not a counted live effective direct report \
                     of {source:?} (lifecycle {:?}, effective parent {}); nothing was started",
                    record.lifecycle,
                    parent.as_deref().unwrap_or("none")
                )));
            }
        }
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
                // that fits (#3128); where none fits, the source's
                // reports plus the new agent exceed two caps and a
                // different subset cannot help.
                let fitted = fitted_takes(&names, &source_before, cap);
                let subset = fitted
                    .clone()
                    .unwrap_or_else(|| split_subset(&source_before, &source_before, cap, 1).0);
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
        warnings.extend(self.span_warning(&source, &source_counted, source_after.len(), cap));
        warnings.extend(self.span_warning(agent_name, &target_after, target_after.len(), cap));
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
        if let Some(manager) = tree.parents.get(&record.name).cloned().flatten() {
            let counted = live_reports(&nodes, &tree, &manager);
            let after = with_subject(counted.clone(), &record.name).len();
            match cap {
                Some(cap) if after > cap => warnings.push(format!(
                    "direct reports: adopt leaves manager {manager:?} with {after} effective \
                     direct reports, over direct_report_cap {cap}; split the span now: {}",
                    self.split_guidance(&manager, &counted, &counted, cap, 1)
                )),
                _ => warnings.extend(self.span_warning(&manager, &counted, after, cap)),
            }
        }
        warnings
    }

    /// The warnings for a root just designated (#3015), recomputed
    /// after `--as-coordinator` because the designation is what hangs
    /// every free-floating agent under it: its own span, over the cap
    /// included even below the span warning.
    pub(crate) fn designated_direct_report_warnings(&self, agent_name: &str) -> Vec<String> {
        let Ok(snapshot) = self.direct_snapshot() else {
            return Vec::new();
        };
        let (cap, mut warnings) = self.cap_and_warnings(&snapshot, false);
        let nodes = snapshot.nodes();
        let tree = snapshot.tree(&nodes);
        let counted = live_reports(&nodes, &tree, agent_name);
        let after = counted.len();
        match cap {
            Some(cap) if after > cap => warnings.push(format!(
                "direct reports: manager {agent_name:?} now has {after} effective direct \
                 reports, over direct_report_cap {cap}; split the span now: {}",
                self.split_guidance(agent_name, &counted, &counted, cap, 1)
            )),
            _ => warnings.extend(self.span_warning(agent_name, &counted, after, cap)),
        }
        warnings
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
    ) -> Result<Vec<String>> {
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
        let changes = BTreeMap::from([(record.name.clone(), edge.cloned())]);
        let (after_nodes, after_tree) = snapshot.simulate(&changes, None);
        if let Some(edge) = edge {
            if raw_cycle(&after_tree, &record.name) {
                return Err(fail(format!(
                    "making {:?} the manager of {agent_name:?} would make a cycle",
                    edge.agent
                )));
            }
        }
        let Some(destination) = after_tree.parents.get(&record.name).cloned().flatten() else {
            return Ok(warnings);
        };
        let before = live_reports(&nodes, &current, &destination);
        let after = live_reports(&after_nodes, &after_tree, &destination);
        if let Some(cap) = cap {
            if after.len() > cap && after.len() > before.len() {
                return Err(self.cap_refusal(
                    &format!("manage of {agent_name:?}"),
                    "this manage",
                    &destination,
                    &before,
                    after.len(),
                    &after,
                    cap,
                    &warnings,
                ));
            }
        }
        warnings.extend(self.span_warning(&destination, &after, after.len(), cap));
        Ok(warnings)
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
        // the requested target and lanes under it means `lock`'s own
        // alias resolution cannot change the sorted lifecycle order
        // part way. Then sorted lifecycle locks (target and lanes),
        // then the leaf cap lock, all dropped before the send below.
        let binding_lock = chat_binding_lock(&self.registry)?;
        let (to, names) = self.canonical_delegate(call)?;
        // Validate once before the lifecycle locks, then in full
        // under them and the leaf cap lock.
        self.plan_delegate(call, &to, &names)?;
        let mut lock_names = names.clone();
        lock_names.push(to.clone());
        lock_names.sort();
        lock_names.dedup();
        let mut locks = Vec::new();
        for name in &lock_names {
            locks.push(self.lock(name)?);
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
        let repeat = self.delegate_command(&to, &names, &call.brief_file);
        let mut moved: Vec<String> = Vec::new();
        for name in &plan.moving {
            let write = (|| -> Result<()> {
                let mut record = self.load(name)?;
                record.set_edge(
                    MANAGED_BY,
                    Some(&assigned_edge(&plan.registry, &to, &plan.target_token)),
                );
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
        // Already means the raw resolved parent is the target, never
        // mere root fallback to a root target.
        let (already, moving): (Vec<String>, Vec<String>) = names
            .iter()
            .cloned()
            .partition(|name| current.raw.get(name).cloned().flatten().as_deref() == Some(to));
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
        let changes: BTreeMap<String, Option<Edge>> = moving
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    Some(assigned_edge(&snapshot.registry, to, &target.token)),
                )
            })
            .collect();
        let (after_nodes, after_tree) = snapshot.simulate(&changes, None);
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
            if target_after.len() > cap_value && target_after.len() > target_before.len() {
                return Err(self.cap_refusal(
                    &format!("delegate to {to:?}"),
                    "this delegate",
                    to,
                    &target_before,
                    target_after.len(),
                    &target_after,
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
        let message_id = delegate_message_id(to, names, &call.brief);
        let text = delegate_message_text(call, to, &roster);
        self.delegate_sendable(&target, &text)?;
        if let (Some(source), Some(counted)) = (&source, &source_after) {
            warnings.extend(self.span_warning(source, counted, counted.len(), cap));
        }
        warnings.extend(self.span_warning(to, &target_after, target_after.len(), cap));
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
        })
    }

    /// The target is live and sendable, judged before any write so a
    /// move never strands lanes under an agent no brief can reach.
    /// Size is the transformed text each mode's send would hold —
    /// send-time field resolved, control characters shown — never
    /// the raw brief, whose escapes can grow it past a limit.
    fn delegate_sendable(&self, target: &AgentRecord, text: &str) -> Result<()> {
        let refused_target = |why: String| {
            refused(format!(
                "delegate refused: target {:?} {why}; nothing was moved",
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
fn delegate_message_id(to: &str, names: &[String], brief: &str) -> String {
    let mut hash = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    };
    field(b"agentctl-delegate/v1");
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
fn delegate_message_text(call: &DelegateCall, to: &str, roster: &[RosterRow]) -> String {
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
        "\nYou own these reports: read their notice digests, answer their questions, act on \
         or retire each finished lane, and send a summary to your manager instead of lane \
         traffic. The moved lanes were sent no prompt; their next watcher notice and \
         `agentctl send --to-manager` resolve to you.",
    );
    crate::sender_header::stamp(&text, &call.sender, crate::sender_header::ROUTE)
}
