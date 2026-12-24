//! `agentctl org` (#3135 org-move-team-speaker): moving the control
//! tree without losing who reports to whom, and the root-granted
//! team speaker.
//!
//! The tree it moves is the role-effective one. A root move takes
//! its desired parents from the simulated state, with the previous
//! coordinator's preservation grant already in it, so parked and
//! unowned lanes follow the designation, free lanes display under
//! the new root without being claimed, and only an authorized
//! recorded edge keeps a lane in the old span. Pins are honest by
//! construction: never a parked lane, never an edge the tree
//! already uses, and never an assigned pin to a parent who holds a
//! lane only by creation.
//!
//! A team speaker is an explicit grant on the speaker's own record,
//! never an ancestry trick. The grant names the root generation
//! that made it, so a new root makes it stale rather than quietly
//! inheriting somebody else's lieutenant.

use super::control::{
    control_nodes_at, current_grant, designated_record_from, effective_tree, resolve, ControlNode,
    Designation, EffectiveTree, CONDITIONAL_RETIREMENT_REMEDY, CREATED_BY, MANAGED_BY,
};
use super::coordination::{
    Departures, ManagerRole, NodeChange, Simulation, TreeContext, TreeState,
};
use super::direct_reports::{assigned_edge, increased_over_cap, live_reports, names_text};
use super::*;

/// Record key holding a team-speaker grant (#3135).
pub(super) const TEAM_SPEAKER: &str = "team_speaker";
/// Schema of the [`TEAM_SPEAKER`] record field.
const TEAM_SPEAKER_SCHEMA: &str = "agentctl-team-speaker/v1";
/// Schema of `org speaker list`, the resolved view agent-teams shells.
const TEAM_SPEAKERS_SCHEMA: &str = "agentctl-team-speakers/v1";
/// Schema of `org move --json`.
const ORG_MOVE_SCHEMA: &str = "agentctl-org-move/v1";

/// The root generation a team-speaker grant was made under: the
/// coordinator's name at grant time, this registry, and its token
/// then. Rename and revive keep the generation (the token, or a
/// former one), while a different coordinator does not.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct SpeakerRoot {
    name: String,
    pub(super) registry: String,
    token: String,
    /// Keys a newer agentctl added, kept on write-back (#809).
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

/// One team-speaker grant, stored on the speaker's own record.
/// `proof` says how the granter proved themselves, as
/// `{"kind": "designated-coordinator", "agent": NAME}` or
/// `{"kind": "owner-console", "user": USER}`; the root named here
/// is the designated coordinator either way, because the owner
/// grants for the root rather than becoming one.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct TeamSpeakerGrant {
    schema: String,
    grant_id: String,
    root: SpeakerRoot,
    granted_at: u64,
    proof: Value,
    /// Keys a newer agentctl added, kept on write-back (#809).
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

impl AgentRecord {
    /// The well-formed team-speaker grant this record carries, from
    /// the flat record or a nested row's extensions. A malformed or
    /// newer-schema value reads as no grant here, so it grants no
    /// authority this build cannot judge; [`Self::succeed`] still
    /// carries the raw field, so a revive does not drop it either.
    pub(super) fn team_speaker_grant(&self) -> Option<TeamSpeakerGrant> {
        let value = self.field(TEAM_SPEAKER)?;
        let grant: TeamSpeakerGrant = serde_json::from_value(value.clone()).ok()?;
        let proof_kind = grant.proof.get("kind").and_then(Value::as_str);
        (grant.schema == TEAM_SPEAKER_SCHEMA
            && journal_id_pattern(&grant.grant_id)
            && name(&grant.root.name).is_ok()
            && !grant.root.token.is_empty()
            && Path::new(&grant.root.registry).is_absolute()
            && matches!(proof_kind, Some("designated-coordinator" | "owner-console")))
        .then_some(grant)
    }

    /// Store or remove this record's team-speaker grant.
    fn set_team_speaker_grant(&mut self, grant: Option<&TeamSpeakerGrant>) {
        self.set_field(
            TEAM_SPEAKER,
            grant.map(|grant| serde_json::to_value(grant).expect("team speaker grant")),
        );
    }
}

/// Why a grant is not current, or `None` when it is: the granting
/// root generation is still the designated coordinator, and the
/// speaker is not that coordinator. Eligibility is not rejudged
/// here, because a grant must not flicker as reports move.
fn speaker_stale_reason(
    record: &AgentRecord,
    grant: &TeamSpeakerGrant,
    records: &[AgentRecord],
    designated: Option<&AgentRecord>,
    designation_present: bool,
    registry: &str,
) -> Option<&'static str> {
    let Some(designated) = designated else {
        return Some(if designation_present {
            "the designated coordinator does not resolve to a registered agent"
        } else {
            "no coordinator is designated"
        });
    };
    if record.name == designated.name {
        return Some("the speaker is the designated coordinator");
    }
    if Path::new(&grant.root.registry) != Path::new(registry) {
        return Some("the grant names another registry");
    }
    if records
        .iter()
        .filter(|other| other.answers_to(&grant.root.token))
        .count()
        > 1
    {
        return Some("more than one registered agent answers to the granting root's token");
    }
    if !designated.answers_to(&grant.root.token) {
        return Some("the root generation changed since the grant");
    }
    None
}

/// One speaker as the resolved view shows it, with no raw token
/// anywhere: the current name, the grant, and why it is not
/// current when it is not. `tree` embeds the same row, so the
/// marker there cannot imply authority the list would refuse.
pub(super) fn team_speaker_row(
    record: &AgentRecord,
    records: &[AgentRecord],
    designated: Option<&AgentRecord>,
    designation_present: bool,
    registry: &str,
) -> Option<Value> {
    let grant = record.team_speaker_grant()?;
    let reason = speaker_stale_reason(
        record,
        &grant,
        records,
        designated,
        designation_present,
        registry,
    );
    Some(json!({
        "name": record.name,
        "grant_id": grant.grant_id,
        "granted_by": grant.root.name,
        "granted_at": grant.granted_at,
        "current": reason.is_none(),
        "reason": reason,
    }))
}

/// What `org move` was asked to change, by the names the operator
/// typed. Canonicalisation happens inside the command, under the
/// locks on a real run, so an alias cannot reorder anything.
#[derive(Clone, Debug)]
pub enum OrgMoveRequest {
    /// Insert this agent above the current coordinator.
    Root(String),
    /// Move one agent, with its whole subtree, to a new parent.
    Under {
        /// The agent that moves.
        agent: String,
        /// Its new parent.
        parent: String,
    },
}

/// The request with its names canonical: the registered agents the
/// typed names and kept aliases name now.
#[derive(Clone, Debug)]
enum CanonicalMove {
    Root(String),
    Under { agent: String, parent: String },
}

/// One complete registry snapshot an org decision reads: every
/// record, the designation as written, and the coordinator it
/// resolves to. Incomplete is a refusal, never a smaller tree.
pub(super) struct OrgSnapshot {
    pub(super) records: Vec<AgentRecord>,
    pub(super) designation: Option<Designation>,
    pub(super) designated: Option<String>,
    pub(super) registry: String,
    pub(super) departures: Departures,
    pub(super) now: f64,
}

impl OrgSnapshot {
    pub(super) fn record(&self, name: &str) -> Option<&AgentRecord> {
        self.records.iter().find(|record| record.name == name)
    }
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
}

/// What a record's `managed_by` field actually is, before the tree
/// papers over it. The tree's notes collapse most of these, but a
/// plan that pins over one has to name which it was.
enum EdgeClass {
    Unmanaged,
    Malformed,
    Foreign,
    SelfEdge,
    Stale,
    Resolved,
}

fn edge_class(record: &AgentRecord, nodes: &[ControlNode], registry: &str) -> EdgeClass {
    if record.field(MANAGED_BY).is_none() {
        return EdgeClass::Unmanaged;
    }
    let Some(edge) = record.edge(MANAGED_BY) else {
        return EdgeClass::Malformed;
    };
    if Path::new(&edge.registry) != Path::new(registry) {
        return EdgeClass::Foreign;
    }
    match resolve(nodes, Path::new(registry), &edge) {
        Some(parent) if parent.name == record.name => EdgeClass::SelfEdge,
        Some(_) => EdgeClass::Resolved,
        None => EdgeClass::Stale,
    }
}

/// One record write a plan makes: a preservation pin, or one of the
/// edges the operator asked for.
#[derive(Clone)]
struct OrgWrite {
    agent: String,
    kind: &'static str,
    parent: Option<String>,
    reason: &'static str,
    detail: String,
}

/// A validated org move, ready to print or to write. The after
/// records carry the proposed edges, so the after tree, the cap
/// counts, and the saves all read the same generations.
struct OrgPlan {
    operation: &'static str,
    root: Option<String>,
    agent: Option<String>,
    parent: Option<String>,
    previous_coordinator: Option<String>,
    designated_after: Option<String>,
    designation_before: Option<Designation>,
    designation_after: Option<Designation>,
    designation_write: bool,
    records_before: Vec<AgentRecord>,
    records_after: Vec<AgentRecord>,
    before: EffectiveTree,
    after: EffectiveTree,
    desired: BTreeMap<String, Option<String>>,
    /// Requested and written agents, whose raw chains the read-back
    /// proves reach no cycle. A disconnected cycle is not in here.
    touched: BTreeSet<String>,
    writes: Vec<OrgWrite>,
    warnings: Vec<String>,
    cap: Option<usize>,
    registry: String,
    grant: Option<(String, ManagerRole)>,
    /// The snapshot's departures and time, so the document's trees
    /// judge parking and departure at the instant the plan did.
    departures: Departures,
    now: f64,
}

impl OrgPlan {
    fn repeat_arguments(&self) -> Vec<String> {
        match (&self.root, &self.agent, &self.parent) {
            (Some(root), _, _) => vec!["org".into(), "move".into(), "--root".into(), root.clone()],
            (_, Some(agent), Some(parent)) => vec![
                "org".into(),
                "move".into(),
                agent.clone(),
                "--under".into(),
                parent.clone(),
            ],
            _ => vec!["org".into(), "move".into()],
        }
    }

    fn write_rows(&self) -> Vec<Value> {
        let mut rows: Vec<Value> = self
            .writes
            .iter()
            .map(|write| {
                json!({
                    "agent": write.agent,
                    "kind": write.kind,
                    "action": if write.parent.is_some() { "set-managed-by" } else { "clear-managed-by" },
                    "parent": write.parent,
                    "previous_parent": self.before.parents.get(&write.agent).cloned().flatten(),
                    "reason": write.reason,
                    "detail": write.detail,
                })
            })
            .collect();
        if let Some((agent, grant)) = &self.grant {
            rows.push(json!({
                "agent": agent, "kind": "manager-grant", "action": "grant-manager-role",
                "parent": Value::Null, "previous_parent": Value::Null,
                "reason": "previous-coordinator",
                "grant_id": grant.grant_id,
                "detail": format!("grant {agent:?} the manager role its designation already proved, so its span survives the new root"),
            }));
        }
        if self.designation_write {
            rows.push(json!({
                "agent": self.root,
                "kind": "designation",
                "action": "set-coordinator",
                "parent": Value::Null,
                "previous_parent": self.root.as_ref().and_then(|root| self.before.parents.get(root).cloned().flatten()),
                "reason": "requested-root",
                "detail": format!(
                    "designate {:?} as coordinator, after every edge, with the team-declaration \
                     fixes and host index `coordinator set` makes",
                    self.root.as_deref().unwrap_or_default()
                ),
            }));
        }
        rows
    }
}

/// Every lock a real org write holds, in the one global order:
/// chat-binding, designation, every record's lifecycle lock sorted,
/// identity, then the leaf direct-report lock. A coordinator
/// replacement and a report repair (#3129) take binding and
/// designation in that same order before their lifecycle set, and
/// flocks here do not time out, so no other order is safe. Nothing
/// inside this set waits for another lock.
pub(super) struct OrgLocks {
    _binding: agent_queue::fsio::HeldLock,
    _designation: File,
    _lifecycle: Vec<LifecycleLock>,
    _identity: agent_queue::fsio::HeldLock,
    _direct: agent_queue::fsio::HeldLock,
}

/// Members of every raw cycle a seed's recorded-manager chain
/// reaches. Reach matters, not just membership: a lane attached
/// under a cycle sits on no cycle itself, but the strict checks in
/// `manage`, `delegate`, and `--takes-reports` walk that chain and
/// refuse it all the same.
fn raw_cycle_members(
    raw: &BTreeMap<String, Option<String>>,
    seeds: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut members = BTreeSet::new();
    for seed in seeds {
        let mut path: Vec<String> = Vec::new();
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        let mut current = Some(seed.clone());
        while let Some(name) = current {
            if let Some(start) = seen.get(&name) {
                members.extend(path[*start..].iter().cloned());
                break;
            }
            seen.insert(name.clone(), path.len());
            path.push(name.clone());
            current = raw.get(&name).cloned().flatten();
        }
    }
    members
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The one complete snapshot an org decision reads, refusing by
    /// name rather than planning around a hole: a pending rename,
    /// revive, or restart journal, a record that cannot be read, a designation
    /// that cannot be read, or two records answering to any token a
    /// same-registry edge, a team-speaker grant, or the designation
    /// names. A duplicated token nothing names decides nothing, as
    /// the raw-slash snapshot has it.
    pub(super) fn org_snapshot(&self, what: &str) -> Result<OrgSnapshot> {
        let refuse = |text: String| refused(format!("{what} refused: {text}; nothing was changed"));
        let renames = self.rename_journals().map_err(|e| refuse(e.to_string()))?;
        if let Some(journal) = renames.first() {
            return Err(refuse(format!(
                "rename of {:?} to {:?} is incomplete, so names are still moving; rerun \
                 `agentctl rename {} {}` first",
                journal.old, journal.new, journal.old, journal.new
            )));
        }
        let revives = revive::journals(&self.registry).map_err(|e| refuse(e.to_string()))?;
        if let Some(journal) = revives.first() {
            return Err(refuse(format!(
                "revive of {:?} is incomplete, so its generation is still moving; finish it first",
                journal.name
            )));
        }
        // The shared journal set catches the restart journals the
        // two named reads above don't. An org decision reads the
        // whole registry, so any journal at all refuses it, not
        // just one on a lane the plan happens to write: a restart
        // that crashed after the harness exited still reserves its
        // name for the operation it owes and the span it meant to keep.
        // The refusal carries the conditional retirement remedy as
        // well, because the first name in a registry-wide set may
        // be only a replace's `new_name`, or a loser no rerun of
        // that operation can finish.
        let journals = self
            .pending_journal_names()
            .map_err(|e| refuse(e.to_string()))?;
        if let Some(name) = journals.first() {
            return Err(refuse(format!(
                "restart of {name:?} is incomplete, so its record is still pinned by its \
                 journal; finish it first; {CONDITIONAL_RETIREMENT_REMEDY}"
            )));
        }
        let departures = self.clean_departures().map_err(|e| refuse(e.to_string()))?;
        let now = unix_seconds();
        let records = every_record_at(&self.registry).map_err(|e| refuse(e.to_string()))?;
        let designation =
            designated_record_from(&self.registry, &records).map_err(|e| refuse(e.to_string()))?;
        let registry = self.registry_text();
        let mut named: Vec<(String, String)> = Vec::new();
        for record in &records {
            for key in [MANAGED_BY, CREATED_BY] {
                if let Some(edge) = record
                    .edge(key)
                    .filter(|edge| Path::new(&edge.registry) == Path::new(&registry))
                {
                    named.push((edge.token, format!("{key} of {:?}", record.name)));
                }
            }
            if let Some(edge) = record
                .parked()
                .and_then(|p| p.previous_managed_by)
                .filter(|edge| Path::new(&edge.registry) == Path::new(&registry))
            {
                named.push((
                    edge.token,
                    format!("the remembered edge of {:?}", record.name),
                ));
            }
            if let Some(root) = record
                .manager_role()
                .and_then(|r| r.root)
                .filter(|root| Path::new(&root.registry) == Path::new(&registry))
            {
                named.push((
                    root.token,
                    format!("the manager grant of {:?}", record.name),
                ));
            }
            if let Some(grant) = record
                .team_speaker_grant()
                .filter(|grant| Path::new(&grant.root.registry) == Path::new(&registry))
            {
                named.push((
                    grant.root.token,
                    format!("the team-speaker grant of {:?}", record.name),
                ));
            }
        }
        if let Some((designation, _)) = &designation {
            named.push((designation.token.clone(), "the designation".to_owned()));
        }
        let mut checked = BTreeSet::new();
        for (token, source) in named {
            if !checked.insert(token.clone()) {
                continue;
            }
            let answering: Vec<String> = records
                .iter()
                .filter(|record| record.answers_to(&token))
                .map(|record| record.name.clone())
                .collect();
            if answering.len() > 1 {
                return Err(refuse(format!(
                    "more than one registered agent answers to a token {source} names ({}), \
                     so the tree is ambiguous",
                    answering.join(", ")
                )));
            }
        }
        let designated = designation
            .as_ref()
            .and_then(|(_, record)| record.as_ref().map(|record| record.name.clone()));
        Ok(OrgSnapshot {
            records,
            designation: designation.map(|(designation, _)| designation),
            designated,
            registry,
            departures,
            now,
        })
    }

    /// One typed name as the registered agent it names now. A name
    /// that is both a live alias and a live record refuses by name,
    /// because alias resolution alone would silently pick the alias;
    /// a dry run also refuses an expired alias without pruning it.
    pub(super) fn canonical_org_name(
        &self,
        requested: &str,
        what: &str,
        dry_run: bool,
    ) -> Result<String> {
        if dry_run {
            self.refuse_expired_alias_readonly(requested, what)
                .map_err(|e| refused(e.to_string()))?;
        }
        if name(requested).is_ok() {
            let registered = registered_names_at(&self.registry)
                .map_err(|e| refused(format!("{what} refused: {e}; nothing was changed")))?;
            if registered.iter().any(|held| held == requested) {
                let alias = self
                    .read_alias(requested)
                    .map_err(|e| refused(format!("{what} refused: {e}; nothing was changed")))?;
                if let Some(alias) = alias.filter(|alias| !alias.expired(unix_seconds())) {
                    return Err(refused(format!(
                        "{what} refused: {requested:?} is both a live alias of {:?} and a \
                         registered agent, so it names two agents; name the one meant, or \
                         remove the alias with `agentctl alias rm {requested}`; nothing was changed",
                        alias.new
                    )));
                }
            }
        }
        self.load(requested)
            .map(|record| record.name)
            .map_err(|e| refused(format!("{what} refused: {e}; nothing was changed")))
    }

    fn canonical_org_move(&self, request: &OrgMoveRequest, dry_run: bool) -> Result<CanonicalMove> {
        Ok(match request {
            OrgMoveRequest::Root(root) => {
                CanonicalMove::Root(self.canonical_org_name(root, "org move", dry_run)?)
            }
            OrgMoveRequest::Under { agent, parent } => CanonicalMove::Under {
                agent: self.canonical_org_name(agent, "org move", dry_run)?,
                parent: self.canonical_org_name(parent, "org move", dry_run)?,
            },
        })
    }

    /// Every lock a real org write takes, in the one global order:
    /// chat-binding, designation, every record's lifecycle lock
    /// sorted by exact name, identity, then the leaf direct-report
    /// lock. `canonicalise` runs under binding and designation,
    /// before any lifecycle lock, so an alias check cannot reorder
    /// the sorted set; each caller canonicalises again once the
    /// whole set stands. A name set that changed while this waited
    /// refuses with a repeat, because writing against the old set
    /// would leave the new record outside every lock plan made.
    pub(super) fn org_locks(
        &self,
        what: &str,
        canonicalise: impl FnOnce() -> Result<()>,
    ) -> Result<OrgLocks> {
        let binding = chat_binding_lock(&self.registry)?;
        let designation = self.designation_lock()?;
        canonicalise()?;
        let names = registered_names_at(&self.registry)?;
        let mut lifecycle = Vec::with_capacity(names.len());
        for name in &names {
            lifecycle.push(self.lock_exact(name)?);
        }
        let identity = self.identity_lock()?;
        let direct = self.direct_reports_lock()?;
        let now = registered_names_at(&self.registry)?;
        if now != names {
            let added: Vec<String> = now.iter().filter(|n| !names.contains(n)).cloned().collect();
            let removed: Vec<String> = names.iter().filter(|n| !now.contains(n)).cloned().collect();
            return Err(fail(format!(
                "{what}: the registered agents changed while the locks were taken (added {}; \
                 removed {}), so nothing was written against a stale set; repeat the command",
                names_text(&added),
                names_text(&removed)
            )));
        }
        Ok(OrgLocks {
            _binding: binding,
            _designation: designation,
            _lifecycle: lifecycle,
            _identity: identity,
            _direct: direct,
        })
    }

    /// Plan one org move from `snapshot`: the desired parents change
    /// only what was asked, then simulation derives the pins. Each
    /// round simulates the whole graph under the desired designation
    /// and pins one divergent node to its desired parent, which
    /// handles implicit reports and the quieter cycle case where
    /// moving one member would let the cut node follow it. An
    /// effective match is not enough to stop, though: the tree hides
    /// a raw cycle through the coordinator's ignored manager, and
    /// it can hide one a reshaped or newly attached chain reaches
    /// while every parent already looks right. The loop therefore
    /// also pins the cycle member whose edge is not its desired
    /// parent — one always exists, because the desired tree is
    /// acyclic — until no requested or written chain reaches a
    /// cycle. A disconnected cycle stays as it is, since preserving
    /// it is what the move was asked to do.
    fn plan_org_move(&self, request: &CanonicalMove, snapshot: OrgSnapshot) -> Result<OrgPlan> {
        let refuse =
            |text: String| refused(format!("org move refused: {text}; nothing was changed"));
        let nodes = snapshot.nodes();
        let before = effective_tree(
            &nodes,
            Path::new(&snapshot.registry),
            snapshot.designated.as_deref(),
        );
        let in_snapshot = |name: &str| -> Result<&AgentRecord> {
            snapshot.record(name).ok_or_else(|| {
                refuse(format!(
                    "agent {name:?} is not in the registry snapshot this plan read; repeat the command"
                ))
            })
        };
        let unresolved = || {
            let named = snapshot
                .designation
                .as_ref()
                .map(|designation| designation.name.clone())
                .unwrap_or_default();
            refuse(format!(
                "the designation names {named:?}, but no registered agent answers to it, so \
                 the root is unresolved; designate a coordinator with `agentctl coordinator \
                 set NAME`, or clear it, first"
            ))
        };
        let mut desired = before.parents.clone();
        let mut preservation: Option<(String, ManagerRole)> = None;
        let mut early_warnings: Vec<String> = Vec::new();
        // The edges the operator asked for, in write order, as
        // (agent, desired parent, reason).
        let mut mandatory: Vec<(String, Option<String>, &'static str)> = Vec::new();
        let (operation, root, agent, parent, designated_after, designation_write) = match request {
            CanonicalMove::Root(root) => {
                let record = in_snapshot(root)?;
                if snapshot.designation.is_some() && snapshot.designated.is_none() {
                    return Err(unresolved());
                }
                let Some(old) = snapshot.designated.clone() else {
                    return Err(refuse(
                        "--root needs a designated coordinator to insert above, and this \
                         registry designates none; `agentctl coordinator set NAME` makes the \
                         first one"
                            .to_owned(),
                    ));
                };
                if matches!(
                    record.lifecycle.as_str(),
                    "launch_failed" | "stopped" | "stopping"
                ) {
                    return Err(refuse(format!(
                        "new root {root:?} is not alive (lifecycle {}); start or revive it first",
                        record.lifecycle
                    )));
                }
                if let Some(node) = nodes.iter().find(|n| &n.name == root) {
                    self.refuse_unavailable("org move", node, snapshot.designated.as_deref())
                        .map_err(|e| {
                            let t = e.to_string();
                            refuse(
                                t.strip_prefix("org move refused: ")
                                    .unwrap_or(&t)
                                    .to_owned(),
                            )
                        })?;
                }
                if *root == old {
                    // Already the root: a repeat after a partial
                    // failure past the designation must land here
                    // without moving it, never as a refusal to
                    // recover. The pin loop still judges the root's
                    // raw chain, so a standing cycle through it is
                    // normalized rather than blessed as a no-op.
                    ("root", Some(root.clone()), None, None, Some(old), false)
                } else {
                    mandatory.push((root.clone(), None, "requested-root"));
                    mandatory.push((old.clone(), Some(root.clone()), "previous-coordinator"));
                    // The one preservation grant in the design, and
                    // the named exception to the standing rule: the
                    // designation already proved this span. A declined
                    // or revoked previous coordinator stays that way.
                    let old_node = nodes.iter().find(|n| n.name == old).cloned();
                    if let Some(old_node) = &old_node {
                        let state = old_node.manager_role.as_ref().map(|r| r.state.as_str());
                        if matches!(state, Some("declined" | "revoked")) {
                            early_warnings.push(format!(
                                "direct reports: the previous coordinator {old:?} {} its manager \
                                 role, so no preservation grant was made and its reports roll up \
                                 to the new root",
                                state.unwrap_or("lost")
                            ));
                        } else if old_node.parked.is_some()
                            || old_node.departing
                            || old_node.terminal()
                            || old_node.finished.is_some()
                        {
                            early_warnings.push(format!(
                                "direct reports: the previous coordinator {old:?} can't hold reports \
                                 now, so its reports roll up to the new root"));
                        } else if current_grant(&nodes, Path::new(&snapshot.registry), old_node)
                            .is_none()
                        {
                            let grant_id = new_journal_id()?;
                            preservation = Some((
                                old.clone(),
                                ManagerRole {
                                    schema: super::coordination::MANAGER_ROLE_SCHEMA.to_owned(),
                                    state: "granted".to_owned(),
                                    charter_message_id: Some(format!(
                                        "manager-charter-{grant_id}-1"
                                    )),
                                    charter_attempt: Some(1),
                                    grant_id: Some(grant_id),
                                    root: Some(super::coordination::RoleRoot {
                                        name: root.clone(),
                                        registry: snapshot.registry.clone(),
                                        token: record.token.clone(),
                                        unknown: Default::default(),
                                    }),
                                    changed_at: snapshot.now,
                                    proof: json!({"kind": "previous-coordinator", "agent": old,
                                    "token": old_node.token}),
                                    brief_sha256: None,
                                    unknown: Default::default(),
                                },
                            ));
                        }
                    }
                    // Desired parents come from the simulated state,
                    // not the old picture. Parked and unowned lanes
                    // follow the designation and need no pin, free
                    // lanes display under the new root without being
                    // claimed, and only an authorized recorded edge
                    // keeps a lane in the previous coordinator's span.
                    let mut changes = BTreeMap::new();
                    changes.insert(
                        root.clone(),
                        NodeChange {
                            managed_by: Some(None),
                            unowned: Some(None),
                            ..Default::default()
                        },
                    );
                    let mut old_change = NodeChange::edge(Some(assigned_edge(
                        &snapshot.registry,
                        root,
                        &record.token,
                    )));
                    old_change.unowned = Some(None);
                    if let Some((_, grant)) = &preservation {
                        old_change.manager_role = Some(Some(grant.clone()));
                    }
                    changes.insert(old.clone(), old_change);
                    desired = snapshot
                        .state()
                        .simulate(&Simulation {
                            changes,
                            designated: Some(Some(root.clone())),
                            ..Default::default()
                        })
                        .tree()
                        .parents;
                    (
                        "root",
                        Some(root.clone()),
                        None,
                        None,
                        Some(root.clone()),
                        true,
                    )
                }
            }
            CanonicalMove::Under { agent, parent } => {
                in_snapshot(agent)?;
                in_snapshot(parent)?;
                if snapshot.designation.is_some() && snapshot.designated.is_none() {
                    return Err(unresolved());
                }
                if agent == parent {
                    return Err(refuse(format!("agent {agent:?} cannot report to itself")));
                }
                if snapshot.designated.as_deref() == Some(agent.as_str()) {
                    return Err(refuse(format!(
                        "{agent:?} is the designated coordinator, the root, and a root has no \
                         parent to move; insert a new root above it with `agentctl org move \
                         --root {parent}` instead"
                    )));
                }
                if let Some(node) = nodes.iter().find(|n| &n.name == agent) {
                    self.refuse_parked_subject("org move", node).map_err(|e| {
                        let t = e.to_string();
                        refuse(
                            t.strip_prefix("org move refused: ")
                                .unwrap_or(&t)
                                .to_owned(),
                        )
                    })?;
                }
                if let Some(node) = nodes.iter().find(|n| &n.name == parent).cloned() {
                    self.require_real_manager(
                        "org move",
                        &nodes,
                        &snapshot.registry,
                        snapshot.designated.as_deref(),
                        &node,
                    )
                    .map_err(|e| {
                        let t = e.to_string();
                        refuse(
                            t.strip_prefix("org move refused: ")
                                .unwrap_or(&t)
                                .to_owned(),
                        )
                    })?;
                }
                // A descendant at any depth in the effective tree,
                // cycle-cut chains included: the cut node's raw
                // manager is its deepest effective descendant.
                let mut current = Some(parent.clone());
                let mut seen = BTreeSet::new();
                let mut descendant = false;
                while let Some(name) = current {
                    if name == *agent {
                        descendant = true;
                        break;
                    }
                    if !seen.insert(name.clone()) {
                        break;
                    }
                    current = before.parents.get(&name).cloned().flatten();
                }
                if descendant {
                    return Err(refuse(format!(
                        "moving {agent:?} under {parent:?} would make a cycle, because \
                         {parent:?} already reports to {agent:?} at some depth"
                    )));
                }
                desired.insert(agent.clone(), Some(parent.clone()));
                mandatory.push((agent.clone(), Some(parent.clone()), "requested-move"));
                (
                    "under",
                    None,
                    Some(agent.clone()),
                    Some(parent.clone()),
                    snapshot.designated.clone(),
                    false,
                )
            }
        };
        // The agents this move answers for, before any pin joins
        // them. The requested names count even when their edge
        // already says the right thing, because a no-op repeat can
        // still stand on a hidden cycle.
        let mut touched: BTreeSet<String> =
            mandatory.iter().map(|(name, _, _)| name.clone()).collect();
        touched.extend(root.iter().cloned());
        touched.extend(agent.iter().cloned());
        // A write is needed only when the record does not already
        // say it: a resolved edge to the desired parent stands,
        // former token included, and clearing needs a field to clear.
        let needs_write = |name: &str, wanted: &Option<String>| -> bool {
            match wanted {
                Some(parent) => {
                    before.raw.get(name).cloned().flatten().as_deref() != Some(parent)
                        || snapshot.record(name).is_some_and(|r| r.unowned().is_some())
                }
                None => snapshot.record(name).is_some_and(|record| {
                    record.field(MANAGED_BY).is_some() || record.unowned().is_some()
                }),
            }
        };
        let detail_for = |name: &str,
                          kind: &str,
                          wanted: &Option<String>,
                          reason: &str|
         -> String {
            let record = snapshot.record(name).expect("snapshot record");
            let hung = before
                .parents
                .get(name)
                .cloned()
                .flatten()
                .unwrap_or_else(|| "no one".to_owned());
            let under = wanted.as_deref().unwrap_or("no one");
            match (kind, reason) {
                    (_, "requested-root") => format!("detach {name:?} so it can be the root"),
                    (_, "previous-coordinator") => {
                        format!("put the previous coordinator {name:?} under {under:?}")
                    }
                    (_, "requested-move") => {
                        format!("move {name:?}, with its subtree, under {under:?}")
                    }
                    (_, "unmanaged") => format!(
                        "pin {name:?} under {under:?}: no manager was recorded, so the tree only \
                     hung it under {hung:?}"
                    ),
                    (_, "unclassified") => format!(
                        "pin {name:?} under {under:?}: its recorded edge was unclassified, so the \
                         role-effective tree rolled it up and the move would have moved that roll-up"),
                    (_, "malformed-edge") => format!(
                    "pin {name:?} under {under:?}: its managed_by is malformed and reads as absent"
                ),
                    (_, "stale-token") => {
                        format!(
                    "pin {name:?} under {under:?}: its recorded manager {:?} answers to no \
                     registered agent here",
                    record.edge(MANAGED_BY).map(|edge| edge.agent).unwrap_or_default()
                )
                    }
                    (_, "self-edge") => {
                        format!("pin {name:?} under {under:?}: it recorded itself as its manager")
                    }
                    (_, "cycle-cut") => format!(
                        "pin {name:?} under {under:?}: its managed_by forms a cycle the tree cut \
                     here, and the move would let it follow the cycle"
                    ),
                    (_, "coordinator-edge") => format!(
                        "clear the manager {name:?} recorded: the tree ignores a coordinator's \
                     manager, and the move would leave a raw cycle through it"
                    ),
                    (_, "raw-cycle") if wanted.is_some() => format!(
                        "pin {name:?} under {under:?}: its managed_by forms a raw cycle the \
                     effective tree hides, and the strict split checks would refuse this \
                     team later"
                    ),
                    (_, "raw-cycle") => format!(
                        "clear the manager {name:?} recorded: its managed_by forms a raw \
                     cycle the effective tree hides, and the strict split checks would \
                     refuse this team later"
                    ),
                    _ => format!("pin {name:?} under {under:?}"),
                }
        };
        let mut writes: BTreeMap<String, OrgWrite> = BTreeMap::new();
        let mut subject_order: Vec<String> = Vec::new();
        for (name, wanted, reason) in &mandatory {
            if needs_write(name, wanted) {
                subject_order.push(name.clone());
                writes.insert(
                    name.clone(),
                    OrgWrite {
                        agent: name.clone(),
                        kind: "subject",
                        parent: wanted.clone(),
                        reason,
                        detail: detail_for(name, "subject", wanted, reason),
                    },
                );
            }
        }
        let simulate = |writes: &BTreeMap<String, OrgWrite>| -> (Vec<ControlNode>, EffectiveTree) {
            let mut changes: BTreeMap<String, NodeChange> = writes
                .iter()
                .map(|(name, write)| {
                    let mut change = NodeChange::edge(write.parent.as_ref().map(|parent| {
                        let token = snapshot
                            .record(parent)
                            .map(|r| r.token.clone())
                            .unwrap_or_default();
                        assigned_edge(&snapshot.registry, parent, &token)
                    }));
                    change.unowned = Some(None);
                    (name.clone(), change)
                })
                .collect();
            if let Some((agent, grant)) = &preservation {
                changes.entry(agent.clone()).or_default().manager_role = Some(Some(grant.clone()));
            }
            snapshot.state().simulated_tree(&Simulation {
                changes,
                designated: Some(designated_after.clone()),
                ..Default::default()
            })
        };
        let pin_reason = |name: &str, cycle_other: bool| -> &'static str {
            let record = snapshot.record(name).expect("snapshot record");
            if cycle_other {
                return if designated_after.as_deref() == Some(name) {
                    "coordinator-edge"
                } else {
                    "raw-cycle"
                };
            }
            if before.notes.get(name).copied() == Some("cycle") {
                return "cycle-cut";
            }
            if before.notes.get(name).copied() == Some("unclassified") {
                return "unclassified";
            }
            match edge_class(record, &nodes, &snapshot.registry) {
                EdgeClass::Unmanaged => "unmanaged",
                EdgeClass::Malformed => "malformed-edge",
                EdgeClass::Foreign => "foreign-registry",
                EdgeClass::SelfEdge => "self-edge",
                EdgeClass::Stale => "stale-token",
                // A resolved edge the tree did not use is a cycle
                // the walk cut elsewhere or the root's own edge.
                EdgeClass::Resolved => "cycle-cut",
            }
        };
        let mut after_nodes;
        let mut after;
        let mut rounds = 0;
        loop {
            (after_nodes, after) = simulate(&writes);
            let divergent: Vec<String> = desired
                .iter()
                .filter(|(name, wanted)| after.parents.get(*name) != Some(wanted))
                .map(|(name, _)| name.clone())
                .collect();
            // The effective picture can match while a raw cycle
            // stands underneath it, so both have to be clean. Only
            // chains this move answers for count here.
            let seeds: BTreeSet<String> = touched
                .iter()
                .cloned()
                .chain(writes.keys().cloned())
                .collect();
            let cycle = raw_cycle_members(&after.raw, &seeds);
            if divergent.is_empty() && cycle.is_empty() {
                break;
            }
            rounds += 1;
            if rounds > snapshot.records.len() * 2 + 4 {
                return Err(fail(
                    "org move: the pin simulation did not settle, so nothing was written; \
                     this is a bug, and the dry run shows the tree it read",
                ));
            }
            // A pin never manufactures the lie again: no parked
            // lane, no lane whose authorized edge the tree already
            // uses, and no assigned pin to a parent who holds the
            // lane only by creation.
            let pinnable = |name: &str| -> bool {
                let Some(node) = after_nodes.iter().find(|n| n.name == name) else {
                    return false;
                };
                node.parked.is_none()
                    && !(after.authorized.get(name).copied().unwrap_or(false)
                        && after.raw.get(name) == after.parents.get(name))
            };
            for name in &divergent {
                if !pinnable(name) || after.raw.get(name) == desired.get(name) {
                    continue;
                }
                if let Some(parent) = desired.get(name).cloned().flatten() {
                    let parent_node = after_nodes.iter().find(|n| n.name == parent);
                    let real = Some(parent.as_str()) == designated_after.as_deref()
                        || parent_node.is_some_and(|n| {
                            current_grant(&after_nodes, Path::new(&snapshot.registry), n).is_some()
                                && n.holds_nothing(designated_after.as_deref()).is_none()
                        });
                    if !real {
                        return Err(refuse(format!(
                            "preserving {name:?} under {parent:?} would need an assigned pin, \
                             but {parent:?} holds it only by creation or not at all, and that pin \
                             would destroy the very proof that authorized the edge; {} '{}'",
                            // Judged over the tree before the move,
                            // since that's when the grant would run.
                            self.grant_verb(
                                TreeContext::new(
                                    &nodes,
                                    &snapshot.registry,
                                    snapshot.designated.as_deref(),
                                ),
                                &before,
                                &parent,
                                "grant the role first with",
                            ),
                            self.grant_command(&parent)
                        )));
                    }
                }
            }
            let cycle_pin = |members: &BTreeSet<String>| {
                members
                    .iter()
                    .find(|name| pinnable(name) && after.raw.get(*name) != desired.get(*name))
                    .cloned()
            };
            let candidate = divergent
                .iter()
                .find(|name| pinnable(name) && after.raw.get(*name) != desired.get(*name))
                .map(|name| (name.clone(), false))
                .or_else(|| {
                    // Every divergent node records its desired
                    // parent, or none diverges at all, so a cycle is
                    // what remains. Pin its member whose edge is not
                    // the desired parent, in name order; the desired
                    // tree is acyclic, so that member always exists
                    // and was never written, since a write records
                    // exactly the desired parent.
                    let divergent_set: BTreeSet<String> = divergent.iter().cloned().collect();
                    cycle_pin(&raw_cycle_members(&after.raw, &divergent_set))
                        .or_else(|| cycle_pin(&cycle))
                        .map(|name| (name, true))
                });
            let Some((name, cycle_other)) = candidate else {
                let stuck: Vec<String> = if divergent.is_empty() {
                    cycle.into_iter().collect()
                } else {
                    divergent
                };
                return Err(refused(format!(
                    "org move refused: no honest pin can make {} report as planned, because a \
                     pin never touches a parked lane or an edge the tree already uses; nothing was changed",
                    names_text(&stuck)
                )));
            };
            let wanted = desired.get(&name).cloned().flatten();
            let reason = pin_reason(&name, cycle_other);
            writes.insert(
                name.clone(),
                OrgWrite {
                    detail: detail_for(&name, "pin", &wanted, reason),
                    agent: name,
                    kind: "pin",
                    parent: wanted,
                    reason,
                },
            );
        }
        touched.extend(writes.keys().cloned());
        // A departing lane the plan would write refuses the whole
        // move, dry run included. The requested names already
        // refused by name above, but a preservation pin, a cycle
        // pin, and the previous coordinator's own edge under a new
        // root can all reach one, and a pin isn't optional: skipping
        // it would leave a tree the plan didn't promise, while
        // writing it takes the record from the stop route that owns it.
        // Journals need no check here, because the snapshot refused
        // every one before planning began.
        let departing_writes: Vec<String> = writes
            .keys()
            .filter(|name| {
                nodes
                    .iter()
                    .find(|node| &node.name == *name)
                    .is_some_and(|node| node.departing)
            })
            .cloned()
            .collect();
        if !departing_writes.is_empty() {
            return Err(refuse(format!(
                "the plan would have to rewrite {}, which {} departing and pinned by a stop \
                 route; let the departure settle, then repeat the move",
                names_text(&departing_writes),
                if departing_writes.len() == 1 {
                    "is"
                } else {
                    "are"
                }
            )));
        }
        // A foreign edge is a real manager elsewhere. The operator
        // may move that agent itself, deliberately, but a plan must
        // not pin over the edge to preserve a picture.
        let foreign: Vec<String> = writes
            .values()
            .filter(|write| write.kind == "pin" && write.reason == "foreign-registry")
            .map(|write| {
                let record = snapshot.record(&write.agent).expect("snapshot record");
                let edge = record.edge(MANAGED_BY).expect("foreign edge");
                format!(
                    "{:?} (managed by {:?} in {})",
                    write.agent, edge.agent, edge.registry
                )
            })
            .collect();
        if !foreign.is_empty() {
            return Err(refuse(format!(
                "the plan would have to pin over a manager in another registry for {}, and \
                 that agent has a real manager elsewhere; clear it with `agentctl manage \
                 NAME --clear`, or move it deliberately with `agentctl org move NAME --under \
                 PARENT`, first",
                foreign.join(", ")
            )));
        }
        // The cap. `--under` follows manage: a manager the asked
        // move would increase past the cap refuses before any write,
        // judged over the whole simulated tree rather than the
        // destination alone, since breaking a cycle can make an
        // edge elsewhere real. Pins are subtracted first, per
        // manager, because a pinned report was already an effective
        // report there and only becomes counted; pins and `--root`
        // warn, as adopt and restore do, since the old coordinator's
        // effective team did not grow even though its counted span
        // jumps.
        let (cap, setting) = crate::profiles::direct_report_cap(&self.registry);
        let mut warnings: Vec<String> = setting.into_iter().chain(early_warnings).collect();
        if let (Some(cap_value), Some(agent_name), Some(destination)) = (cap, &agent, &parent) {
            let mut forgiven: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for write in writes.values().filter(|write| write.kind == "pin") {
                let Some(manager) = &write.parent else {
                    continue;
                };
                if live_reports(&after_nodes, &after, manager).contains(&write.agent)
                    && !live_reports(&nodes, &before, manager).contains(&write.agent)
                {
                    forgiven
                        .entry(manager.clone())
                        .or_default()
                        .insert(write.agent.clone());
                }
            }
            if let Some((grown, before_reports, asked)) = increased_over_cap(
                (&nodes, &before),
                (&after_nodes, &after),
                cap_value,
                Some(destination),
                &forgiven,
            ) {
                let mut text = self
                    .cap_refusal(
                        TreeContext::new(
                            &after_nodes,
                            &snapshot.registry,
                            designated_after.as_deref(),
                        ),
                        &format!("org move of {agent_name:?}"),
                        "this org move",
                        &grown,
                        &before_reports,
                        asked.len(),
                        &asked,
                        cap_value,
                        &warnings,
                    )
                    .to_string();
                text.push_str("; nothing was changed");
                return Err(refused(text));
            }
        }
        let mut affected: BTreeSet<String> = BTreeSet::new();
        for name in [
            &root,
            &agent,
            &parent,
            &snapshot.designated,
            &designated_after,
        ]
        .into_iter()
        .flatten()
        {
            affected.insert(name.clone());
        }
        for write in writes.values() {
            if let Some(parent) = &write.parent {
                affected.insert(parent.clone());
            }
        }
        // A manager no write named can still gain or lose counted
        // reports when the move makes an edge elsewhere real, and
        // its warning belongs in this document too.
        for node in &after_nodes {
            if live_reports(&nodes, &before, &node.name)
                != live_reports(&after_nodes, &after, &node.name)
            {
                affected.insert(node.name.clone());
            }
        }
        let after_view = TreeContext::new(
            &after_nodes,
            &snapshot.registry,
            designated_after.as_deref(),
        );
        for manager in &affected {
            let reports = live_reports(&after_nodes, &after, manager);
            match cap {
                Some(cap_value) if reports.len() > cap_value => warnings.push(format!(
                    "direct reports: manager {manager:?} has {} counted effective direct \
                     reports ({}), over direct_report_cap {cap_value}; org move warns rather \
                     than refusing a span it was not asked to grow, so split the span now: {}",
                    reports.len(),
                    names_text(&reports),
                    self.split_guidance(after_view, manager, &reports, &reports, cap_value, 1)
                )),
                _ => warnings.extend(self.span_warning(
                    after_view,
                    manager,
                    &reports,
                    reports.len(),
                    cap,
                )),
            }
            // The wider-tree warning every other success carries
            // (#3129), judged on the tree this move leaves: pins
            // make most implicit reports counted, but an `--under`
            // move leaves the root's unowned and stranded lanes
            // exactly where they were, and only this warning names
            // them. `designated_after` is the root that tree
            // designates, so the repair commands never point at a
            // coordinator the move replaced.
            warnings.extend(self.tree_span_warning_for(
                designated_after.as_deref(),
                &snapshot.registry,
                &after_nodes,
                &after,
                manager,
                &reports,
                cap,
                None,
            ));
        }
        let pins: Vec<&OrgWrite> = writes
            .values()
            .filter(|write| write.kind == "pin")
            .collect();
        if !pins.is_empty() {
            warnings.push(format!(
                "pins: {} explicit edge(s) preserve reports the tree only hung where they \
                 looked; the direct-report cap and direct children count explicit edges, so \
                 counted spans and `--to-children` now include them",
                pins.len()
            ));
        }
        if operation == "root" && !designation_write {
            warnings.push(if writes.is_empty() {
                format!(
                    "{:?} is already the designated coordinator, so this move writes nothing",
                    root.as_deref().unwrap_or_default()
                )
            } else {
                format!(
                    "{:?} is already the designated coordinator, so the designation does \
                     not move; the pins only normalize a raw cycle the tree was hiding",
                    root.as_deref().unwrap_or_default()
                )
            });
        }
        // The after records, with every planned edge.
        let mut records_after = snapshot.records.clone();
        for record in &mut records_after {
            if let Some(write) = writes.get(&record.name) {
                let edge = write.parent.as_ref().map(|parent| {
                    let token = snapshot
                        .record(parent)
                        .map(|record| record.token.clone())
                        .unwrap_or_default();
                    assigned_edge(&snapshot.registry, parent, &token)
                });
                record.set_edge(MANAGED_BY, edge.as_ref());
                record.set_unowned(None);
            }
        }
        if let Some((agent, grant)) = &preservation {
            if let Some(record) = records_after.iter_mut().find(|r| &r.name == agent) {
                record.set_manager_role(Some(grant));
            }
            warnings.push(format!(
                "direct reports: {agent:?} gets a previous-coordinator manager grant in this \
                 same transaction, so the span its designation proved survives; its charter \
                 queues after the locks drop"
            ));
        }
        let designation_after = if designation_write {
            root.as_ref()
                .and_then(|root| snapshot.record(root))
                .map(|record| self.planned_designation(record))
        } else {
            snapshot.designation.clone()
        };
        if designation_write {
            warnings.extend(self.restore_warnings(
                root.as_deref().unwrap_or_default(),
                snapshot.designated.as_deref().unwrap_or_default(),
            ));
            // A new root makes every speaker grant stale. Say so by
            // name, because the grant staying on the record could
            // otherwise read as speaking rights that moved along.
            let before_root = snapshot
                .designated
                .as_deref()
                .and_then(|name| snapshot.record(name));
            for record in &snapshot.records {
                let was = team_speaker_row(
                    record,
                    &snapshot.records,
                    before_root,
                    snapshot.designation.is_some(),
                    &snapshot.registry,
                );
                if was.is_some_and(|row| row["current"] == true) {
                    warnings.push(format!(
                        "team speaker: the grant for {:?} stops being current when the root \
                         changes; the new root may grant it again with `agentctl org speaker \
                         grant {}`",
                        record.name, record.name
                    ));
                }
            }
            warnings.push(
                "org move does not change chat bridges, watcher units, or restore.json; a \
                 real run fixes the team declarations and the host index, as `coordinator \
                 set` does"
                    .to_owned(),
            );
        }
        // Pins first in name order, then the asked edges in their
        // own order. The designation is not a record write and is
        // always last, in the writer below.
        let mut ordered: Vec<OrgWrite> = writes
            .values()
            .filter(|write| write.kind == "pin")
            .cloned()
            .collect();
        ordered.sort_by(|left, right| left.agent.cmp(&right.agent));
        for name in &subject_order {
            if let Some(write) = writes.get(name) {
                ordered.push(write.clone());
            }
        }
        Ok(OrgPlan {
            operation,
            root,
            agent,
            parent,
            previous_coordinator: snapshot.designated.clone(),
            designated_after,
            designation_before: snapshot.designation,
            designation_after,
            designation_write,
            records_before: snapshot.records,
            records_after,
            before,
            after,
            desired,
            touched,
            writes: ordered,
            warnings,
            cap,
            registry: snapshot.registry,
            grant: preservation,
            departures: snapshot.departures,
            now: snapshot.now,
        })
    }

    /// What `restore.json` will now get wrong, as warnings and never
    /// an edit: org move does not own restore's configuration, and a
    /// silent fix there would hide a desired state somebody chose.
    fn restore_warnings(&self, new_root: &str, old: &str) -> Vec<String> {
        let config = match crate::restore::RestoreConfig::load_quiet(&self.registry) {
            Ok(config) => config,
            Err(error) => {
                return vec![format!(
                    "restore.json could not be checked ({error}); org move did not change it"
                )]
            }
        };
        let mut warnings = Vec::new();
        if let Some(named) = config
            .coordinator
            .as_deref()
            .filter(|named| *named != new_root)
        {
            warnings.push(format!(
                "restore.json names coordinator {named:?}, not the new root {new_root:?}, and \
                 restore.json wins there; make them agree or drop its coordinator key"
            ));
        }
        if config.exclude.iter().any(|name| name == new_root) {
            warnings.push(format!(
                "restore.json excludes the new root {new_root:?}, so restore would leave \
                 the coordinator it follows alone"
            ));
        }
        if config
            .agents
            .as_ref()
            .is_some_and(|agents| !agents.iter().any(|name| name == old))
        {
            warnings.push(format!(
                "restore.json holds an agents list without {old:?}: as coordinator it was \
                 restored anyway, and now that list would leave it out"
            ));
        }
        warnings
    }

    fn org_move_document(
        &self,
        plan: &OrgPlan,
        dry_run: bool,
        read_back: Value,
        designation_report: Option<&Value>,
    ) -> Value {
        let designation_row = |designation: &Option<Designation>, designated: &Option<String>| {
            designation.as_ref().map(|designation| {
                json!({
                    "name": designation.name,
                    "token": designation.token,
                    "resolved": designated.is_some(),
                })
            })
        };
        json!({
            "schema": ORG_MOVE_SCHEMA,
            "registry": plan.registry,
            "dry_run": dry_run,
            "operation": plan.operation,
            "root": plan.root,
            "agent": plan.agent,
            "parent": plan.parent,
            "previous_coordinator": plan.previous_coordinator,
            "coordinator": plan.designated_after,
            "direct_report_cap": plan.cap.unwrap_or(0),
            "before": {
                "tree": self.tree_document_at(
                    &plan.records_before,
                    plan.designation_before.as_ref(),
                    plan.previous_coordinator.as_deref(),
                    &plan.departures,
                    plan.now,
                ),
                "parents": plan.before.parents,
                "notes": plan.before.notes,
            },
            "after": {
                "tree": self.tree_document_at(
                    &plan.records_after,
                    plan.designation_after.as_ref(),
                    plan.designated_after.as_deref(),
                    &plan.departures,
                    plan.now,
                ),
                "parents": plan.desired,
                "notes": plan.after.notes,
            },
            "writes": plan.write_rows(),
            "warnings": plan.warnings,
            "designation": {
                "before": designation_row(&plan.designation_before, &plan.previous_coordinator),
                "after": designation_row(&plan.designation_after, &plan.designated_after),
            },
            "team_declarations": designation_report.map(|report| report["team_declarations"].clone()),
            "host_index": designation_report.map(|report| report["host_index"].clone()),
            "read_back": read_back,
        })
    }

    /// `agentctl org move`: insert a new root above the current
    /// coordinator, or move one agent to a new parent, keeping every
    /// other effective report where it was.
    pub fn org_move(&self, request: &OrgMoveRequest, dry_run: bool) -> Result<Value> {
        self.org_move_in(request, dry_run, &agent_teams_state_dir())
    }

    /// [`Self::org_move`], fixing team declarations under
    /// `teams_state`, as `coordinator_set_in` is split for fixtures.
    pub(crate) fn org_move_in(
        &self,
        request: &OrgMoveRequest,
        dry_run: bool,
        teams_state: &Path,
    ) -> Result<Value> {
        self.org_move_with_hook(request, dry_run, teams_state, &|| {})
    }

    /// The move itself. `after_writes` runs between the writes and
    /// the read-back; production passes nothing, and a test passes a
    /// writer that ignored every lock, which is the one way a
    /// read-back can legitimately mismatch.
    pub(super) fn org_move_with_hook(
        &self,
        request: &OrgMoveRequest,
        dry_run: bool,
        teams_state: &Path,
        after_writes: &dyn Fn(),
    ) -> Result<Value> {
        if dry_run {
            // No locks at all, as delegate's dry run has it: no lock
            // file, no alias prune, no index, no declaration, no tab.
            // The CLI also skips auto-migration for a dry run.
            let canonical = self.canonical_org_move(request, true)?;
            let plan = self.plan_org_move(&canonical, self.org_snapshot("org move")?)?;
            return Ok(self.org_move_document(
                &plan,
                true,
                json!({"checked": false, "ok": Value::Null, "detail": "dry run; nothing was written, so there is nothing to read back"}),
                None,
            ));
        }
        let _locks = self.org_locks("org move", || {
            self.canonical_org_move(request, false).map(|_| ())
        })?;
        // Re-canonicalise and re-plan in full under the locks. The
        // plan before the wait, if any, decides nothing here.
        let canonical = self.canonical_org_move(request, false)?;
        let plan = self.plan_org_move(&canonical, self.org_snapshot("org move")?)?;
        let arguments = plan.repeat_arguments();
        let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let repeat = self.agentctl_command(&words);
        let mut moved: Vec<String> = Vec::new();
        if let Some((agent, grant)) = &plan.grant {
            let mut record = plan
                .records_before
                .iter()
                .find(|r| &r.name == agent)
                .expect("planned record")
                .clone();
            record.set_manager_role(Some(grant));
            self.save(&record).map_err(|e| fail(format!(
                "org move stopped at the preservation grant for {agent:?} ({e}); repeat '{repeat}'")))?;
        }
        for write in &plan.writes {
            let record = plan
                .records_after
                .iter()
                .find(|record| record.name == write.agent)
                .expect("planned record");
            if let Err(error) = self.save(record) {
                let not_moved: Vec<String> = plan
                    .writes
                    .iter()
                    .map(|write| write.agent.clone())
                    .filter(|name| !moved.contains(name))
                    .collect();
                return Err(fail(format!(
                    "org move stopped at the first write failure ({error}): moved {}; not \
                     moved {}; the designation was not written; repeat '{repeat}' to finish, \
                     as edges already right are accepted",
                    names_text(&moved),
                    names_text(&not_moved)
                )));
            }
            moved.push(write.agent.clone());
        }
        let mut designation_report = None;
        if plan.designation_write {
            let root = plan.root.as_deref().expect("root move");
            let record = plan
                .records_after
                .iter()
                .find(|record| record.name == root)
                .expect("root record")
                .clone();
            let old_identity = plan.previous_coordinator.as_deref().and_then(|old| {
                plan.records_before
                    .iter()
                    .find(|record| record.name == old)
                    .and_then(|record| record.acting_process().cloned())
            });
            match self.designate_locked(
                &record,
                plan.previous_coordinator.as_deref(),
                old_identity,
                teams_state,
            ) {
                Ok(report) => designation_report = Some(report),
                Err(error) => {
                    return Err(fail(format!(
                        "org move wrote every edge ({}) but the designation did not confirm \
                         ({error}): {root:?} may not be coordinator yet; repeat '{repeat}'",
                        names_text(&moved)
                    )));
                }
            }
        }
        after_writes();
        let mismatches = self.org_read_back(&plan);
        if !mismatches.is_empty() {
            return Err(fail(format!(
                "org move wrote {} edge(s){}, but reading the registry back does not match \
                 the plan: {}; repeat '{repeat}' once the cause is understood",
                moved.len(),
                if plan.designation_write {
                    " and the designation"
                } else {
                    ""
                },
                mismatches.join("; ")
            )));
        }
        let mut document = self.org_move_document(
            &plan, false,
            json!({"checked": true, "ok": true,
                "detail": "the complete snapshot read back under the locks matches the plan: designation name and token, every record token, every parent, every recorded manager, and every note, with no raw cycle through a requested or written chain"}),
            designation_report.as_ref());
        drop(_locks);
        if let Some((agent, grant)) = &plan.grant {
            let sender = crate::sender_header::resolve_current(
                self.caller_edge().map(|e| e.agent),
                std::env::var("AGENTCTL_AGENT").ok(),
            );
            let text = crate::sender_header::stamp(
                &format!(
                    "A new coordinator now sits above you, {agent}, and the span your \
                          designation proved is yours under a manager grant.{}",
                    self.manager_charter(agent)
                ),
                &sender,
                crate::sender_header::ROUTE,
            );
            let id = grant.charter_message_id.clone().unwrap_or_default();
            let token = plan
                .records_after
                .iter()
                .find(|r| &r.name == agent)
                .map(|r| r.token.clone())
                .unwrap_or_default();
            document["charter"] = match self.queue_coordination_message(agent, &token, &text, &id) {
                Ok(message) => json!({"agent": agent, "message_id": id, "message": message}),
                Err(error) => json!({"agent": agent, "message_id": id,
                    "error": format!("{error}; the role stands, and {} '{}' to queue the charter",
                        self.grant_verb(
                            TreeContext::new(
                                &control_nodes_at(&plan.records_after, &plan.departures, plan.now),
                                &plan.registry,
                                plan.designated_after.as_deref(),
                            ),
                            &plan.after,
                            agent,
                            "run",
                        ),
                        self.grant_command(agent))}),
            };
        }
        Ok(document)
    }

    /// Compare a fresh complete snapshot with the plan, naming every
    /// mismatch. Called before the locks drop, so a mismatch means a
    /// writer ignored them or this code is wrong, and either way it
    /// must not read as success.
    fn org_read_back(&self, plan: &OrgPlan) -> Vec<String> {
        let snapshot = match self.org_snapshot("org move read-back") {
            Ok(snapshot) => snapshot,
            Err(error) => return vec![error.to_string()],
        };
        let mut mismatches = Vec::new();
        let designation = |held: &Option<Designation>| {
            held.as_ref()
                .map(|designation| (designation.name.clone(), designation.token.clone()))
        };
        if designation(&snapshot.designation) != designation(&plan.designation_after) {
            mismatches.push(format!(
                "designation is {:?}, planned {:?}",
                designation(&snapshot.designation).map(|(name, _)| name),
                designation(&plan.designation_after).map(|(name, _)| name)
            ));
        }
        if snapshot.designated != plan.designated_after {
            mismatches.push(format!(
                "coordinator resolves to {:?}, planned {:?}",
                snapshot.designated, plan.designated_after
            ));
        }
        let tokens = |records: &[AgentRecord]| -> BTreeMap<String, String> {
            records
                .iter()
                .map(|record| (record.name.clone(), record.token.clone()))
                .collect()
        };
        if tokens(&snapshot.records) != tokens(&plan.records_before) {
            let planned = tokens(&plan.records_before);
            let found = tokens(&snapshot.records);
            let names: BTreeSet<&String> = planned.keys().chain(found.keys()).collect();
            for name in names {
                if planned.get(name) != found.get(name) {
                    mismatches.push(format!("{name:?} is not the generation the plan read"));
                }
            }
        }
        let nodes = snapshot.nodes();
        let tree = effective_tree(
            &nodes,
            Path::new(&snapshot.registry),
            snapshot.designated.as_deref(),
        );
        let names: BTreeSet<&String> = plan.desired.keys().chain(tree.parents.keys()).collect();
        for name in names {
            if tree.parents.get(name) != plan.desired.get(name) {
                mismatches.push(format!(
                    "{name:?} reports to {:?}, planned {:?}",
                    tree.parents.get(name).cloned().flatten(),
                    plan.desired.get(name).cloned().flatten()
                ));
            }
            if tree.notes.get(name) != plan.after.notes.get(name) {
                mismatches.push(format!(
                    "{name:?} reads as {:?}, planned {:?}",
                    tree.notes.get(name),
                    plan.after.notes.get(name)
                ));
            }
            // Raw managers as well as effective parents: the tree
            // ignores a coordinator's manager and cuts a cycle, so
            // the picture alone can't prove the edges underneath.
            if tree.raw.get(name) != plan.after.raw.get(name) {
                mismatches.push(format!(
                    "{name:?} records a manager of {:?}, planned {:?}",
                    tree.raw.get(name).cloned().flatten(),
                    plan.after.raw.get(name).cloned().flatten()
                ));
            }
        }
        // The invariant itself, not just agreement with the plan, so
        // a planner bug can't pass by planning the cycle it wrote.
        let cycle = raw_cycle_members(&tree.raw, &plan.touched);
        if !cycle.is_empty() {
            mismatches.push(format!(
                "a raw cycle still stands through {}",
                names_text(&cycle.into_iter().collect::<Vec<_>>())
            ));
        }
        mismatches
    }

    /// Who may grant or revoke, judged over one snapshot: the proved
    /// designated coordinator, or the owner console when no
    /// registered caller can be proved at all. A proved caller
    /// without the standing refuses here, with no fallthrough to the
    /// owner, as the raw-slash decision has it. Returns how the
    /// granter proved themselves, for the grant to record.
    fn authorize_team_speaker(
        &self,
        what: &str,
        snapshot: &OrgSnapshot,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<Value> {
        let refuse = |text: String| refused(format!("{what} refused: {text}; nothing was changed"));
        let caller = self.registered_caller(&snapshot.records).map_err(refuse)?;
        let Some((name, token)) = caller else {
            return match owner_console {
                Ok((user, _tty)) => Ok(json!({"kind": "owner-console", "user": user})),
                Err(reason) => Err(refuse(format!(
                    "it needs the proved designated coordinator (by process ancestry or the \
                     host relay) or the owner console, and this process is neither ({reason})"
                ))),
            };
        };
        self.revalidate_registered_caller(&snapshot.records, &name, &token)
            .map_err(refuse)?;
        let designated = snapshot
            .designated
            .as_deref()
            .and_then(|held| snapshot.record(held));
        if !designated.is_some_and(|root| root.name == name && root.token == token) {
            return Err(refuse(format!(
                "the proved caller {name:?} is not the designated coordinator, and only the \
                 root or the owner console may decide who speaks for the team"
            )));
        }
        Ok(json!({"kind": "designated-coordinator", "agent": name}))
    }

    /// `agentctl org speaker grant NAME`: name a lieutenant who may
    /// speak for the team, explicitly and revocably.
    pub fn org_speaker_grant(
        &self,
        requested: &str,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<Value> {
        let what = "org speaker grant";
        let refuse = |text: String| refused(format!("{what} refused: {text}; nothing was changed"));
        let _locks = self.org_locks(what, || {
            self.canonical_org_name(requested, what, false).map(|_| ())
        })?;
        let name = self.canonical_org_name(requested, what, false)?;
        let snapshot = self.org_snapshot(what)?;
        let Some(root_name) = snapshot.designated.clone() else {
            return Err(refuse(if snapshot.designation.is_some() {
                "the designation does not resolve to a registered agent, so there is no root \
                 to grant for"
                    .to_owned()
            } else {
                "this registry designates no coordinator, so there is no root to grant for"
                    .to_owned()
            }));
        };
        let proof = self.authorize_team_speaker(what, &snapshot, owner_console)?;
        let record = snapshot
            .record(&name)
            .ok_or_else(|| {
                refuse(format!(
                    "agent {name:?} is not in the snapshot this decision read"
                ))
            })?
            .clone();
        let root = snapshot
            .record(&root_name)
            .expect("designated record")
            .clone();
        // A grant that is already current stands as it is, grant id
        // included: re-granting must not break mail a speaker has in
        // flight, and eligibility was judged when it was made.
        if let Some(row) = team_speaker_row(
            &record,
            &snapshot.records,
            Some(&root),
            true,
            &snapshot.registry,
        )
        .filter(|row| row["current"] == true)
        {
            return Ok(json!({
                "schema": TEAM_SPEAKERS_SCHEMA,
                "registry": snapshot.registry,
                "coordinator": {"name": root_name},
                "granted": false,
                "speaker": row,
                "previous": row,
            }));
        }
        if name == root_name {
            return Err(refuse(format!(
                "{name:?} is the designated coordinator and already speaks for the team"
            )));
        }
        // A current grant returned above without writing. A fresh
        // one rewrites this record, and the snapshot already refused
        // every journal, so a departure is the pin left to name.
        if snapshot.departures.names_current_token(&record.token) {
            return Err(refuse(format!(
                "{name:?} is departing, so its record is the one a stop route pinned; let \
                 the departure settle first"
            )));
        }
        if record.lifecycle == "launch_failed" {
            return Err(refuse(format!(
                "{name:?} is not alive (lifecycle launch_failed); start or revive it first"
            )));
        }
        let nodes = snapshot.nodes();
        let tree = effective_tree(&nodes, Path::new(&snapshot.registry), Some(&root_name));
        let reports: Vec<String> = tree
            .parents
            .iter()
            .filter(|(_, parent)| parent.as_deref() == Some(name.as_str()))
            .filter(|(child, _)| {
                snapshot
                    .record(child)
                    .is_some_and(|child| matches!(child.lifecycle.as_str(), "running" | "starting"))
            })
            .map(|(child, _)| child.clone())
            .collect();
        if reports.is_empty() {
            return Err(refuse(format!(
                "{name:?} has no live effective direct reports, so it is not a lieutenant to \
                 speak for a team; delegate reports to it first"
            )));
        }
        let previous = team_speaker_row(
            &record,
            &snapshot.records,
            Some(&root),
            true,
            &snapshot.registry,
        );
        let grant = TeamSpeakerGrant {
            schema: TEAM_SPEAKER_SCHEMA.to_owned(),
            grant_id: new_journal_id()?,
            root: SpeakerRoot {
                name: root.name.clone(),
                registry: snapshot.registry.clone(),
                token: root.token.clone(),
                unknown: Default::default(),
            },
            granted_at: unix_seconds().max(0.0) as u64,
            proof,
            unknown: Default::default(),
        };
        let mut updated = record.clone();
        updated.set_team_speaker_grant(Some(&grant));
        self.save(&updated)?;
        Ok(json!({
            "schema": TEAM_SPEAKERS_SCHEMA,
            "registry": snapshot.registry,
            "coordinator": {"name": root_name},
            "granted": true,
            "speaker": team_speaker_row(&updated, &snapshot.records, Some(&root), true, &snapshot.registry),
            "previous": previous,
        }))
    }

    /// `agentctl org speaker revoke NAME`: take the grant away. New
    /// sends and speaker delivery of new arrivals stop; mail already
    /// in an outbox is not recalled, and the guide says so.
    pub fn org_speaker_revoke(
        &self,
        requested: &str,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<Value> {
        let what = "org speaker revoke";
        let _locks = self.org_locks(what, || {
            self.canonical_org_name(requested, what, false).map(|_| ())
        })?;
        let name = self.canonical_org_name(requested, what, false)?;
        let snapshot = self.org_snapshot(what)?;
        // No root needs to resolve here: the owner must still be able
        // to take away a grant whose root is gone.
        self.authorize_team_speaker(what, &snapshot, owner_console)?;
        let record = snapshot
            .record(&name)
            .ok_or_else(|| {
                refused(format!(
                    "{what} refused: agent {name:?} is not in the snapshot this decision \
                     read; nothing was changed"
                ))
            })?
            .clone();
        let root = snapshot
            .designated
            .as_deref()
            .and_then(|held| snapshot.record(held));
        let previous = team_speaker_row(
            &record,
            &snapshot.records,
            root,
            snapshot.designation.is_some(),
            &snapshot.registry,
        );
        let held = record.field(TEAM_SPEAKER).is_some();
        if held {
            if snapshot.departures.names_current_token(&record.token) {
                return Err(refused(format!(
                    "{what} refused: {name:?} is departing, so its record is the one a \
                     stop route pinned; let the departure settle first; nothing was changed"
                )));
            }
            let mut updated = record.clone();
            updated.set_team_speaker_grant(None);
            self.save(&updated)?;
        }
        Ok(json!({
            "schema": TEAM_SPEAKERS_SCHEMA,
            "registry": snapshot.registry,
            "coordinator": snapshot.designated.as_ref().map(|name| json!({"name": name})),
            "revoked": held,
            "speaker": Value::Null,
            "previous": previous,
        }))
    }

    /// `agentctl org speaker list`: the resolved view agent-teams
    /// shells, with no raw token in it. No locks, because it writes
    /// nothing; an incomplete registry refuses rather than answering
    /// for the records it happened to read, while no designation
    /// simply makes every grant not current.
    pub fn org_speaker_list(&self) -> Result<Value> {
        let snapshot = self.org_snapshot("org speaker list")?;
        let root = snapshot
            .designated
            .as_deref()
            .and_then(|held| snapshot.record(held));
        let speakers: Vec<Value> = snapshot
            .records
            .iter()
            .filter_map(|record| {
                team_speaker_row(
                    record,
                    &snapshot.records,
                    root,
                    snapshot.designation.is_some(),
                    &snapshot.registry,
                )
            })
            .collect();
        Ok(json!({
            "schema": TEAM_SPEAKERS_SCHEMA,
            "registry": snapshot.registry,
            "coordinator": snapshot.designated.as_ref().map(|name| json!({"name": name})),
            "speakers": speakers,
        }))
    }
}

/// Render an `org move` document as text: the summary, both trees,
/// every write with its reason, the warnings, and the read-back.
pub fn render_org_move(document: &Value) -> String {
    let dry = document["dry_run"] == true;
    let mut out = String::new();
    if document["operation"] == "root" {
        let root = document["root"].as_str().unwrap_or("?");
        let old = document["previous_coordinator"].as_str().unwrap_or("?");
        if root == old
            && document["writes"]
                .as_array()
                .is_some_and(|writes| !writes.is_empty())
        {
            out.push_str(&format!(
                "{} {root} is already the designated coordinator; the pins below only normalize a raw cycle the tree was hiding.{}\n",
                if dry { "Dry run:" } else { "Kept the root:" },
                if dry { " Nothing was written." } else { "" }
            ));
        } else if root == old {
            out.push_str(&format!(
                "{root} is already the designated coordinator; nothing changes.\n"
            ));
        } else if dry {
            out.push_str(&format!(
                "Dry run: would insert {root} above {old}, keeping the span {old}'s authorized edges prove. Nothing was written.\n"
            ));
        } else {
            out.push_str(&format!(
                "Inserted {root} above {old}, keeping the span {old}'s authorized edges prove.\n"
            ));
        }
    } else {
        let agent = document["agent"].as_str().unwrap_or("?");
        let parent = document["parent"].as_str().unwrap_or("?");
        if dry {
            out.push_str(&format!(
                "Dry run: would move {agent}, with its subtree, under {parent}. Nothing was written.\n"
            ));
        } else {
            out.push_str(&format!(
                "Moved {agent}, with its subtree, under {parent}.\n"
            ));
        }
    }
    out.push_str("\nBefore\n");
    out.push_str(&super::control::render_tree(&document["before"]["tree"]));
    out.push_str("\nAfter\n");
    out.push_str(&super::control::render_tree(&document["after"]["tree"]));
    out.push_str(&format!(
        "\n{}\n",
        if dry {
            "Writes it would make"
        } else {
            "Writes"
        }
    ));
    let writes = document["writes"].as_array().cloned().unwrap_or_default();
    if writes.is_empty() {
        out.push_str("  (none; the tree already says this)\n");
    }
    for write in &writes {
        out.push_str(&format!(
            "  - {} {}: {}\n",
            write["kind"].as_str().unwrap_or("write"),
            write["agent"].as_str().unwrap_or("?"),
            write["detail"].as_str().unwrap_or("")
        ));
    }
    let warnings = document["warnings"].as_array().cloned().unwrap_or_default();
    if !warnings.is_empty() {
        out.push_str("\nWarnings\n");
        for warning in &warnings {
            if let Some(warning) = warning.as_str() {
                out.push_str(&format!("  - {warning}\n"));
            }
        }
    }
    out.push_str(&format!(
        "\nRead-back: {}\n",
        document["read_back"]["detail"].as_str().unwrap_or("")
    ));
    out
}
